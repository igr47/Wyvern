//! Clustering via linfa. KMeans is stored as plain centroids (own, vectorised assignment);
//! GMM stores linfa's serde model; DBSCAN has no out-of-sample predict, so it is ad-hoc only.

use crate::error::*;
use crate::learner::Pred;
use crate::mat::Mat;
use crate::metrics;
use crate::params::Params;
use crate::util::rng;
use linfa::prelude::*;
use linfa_clustering::{Dbscan, GaussianMixtureModel, KMeans, KMeansInit};
use ndarray::Array2;
use serde::{Deserialize, Serialize};
use wyvern_parse::ml::Metric;

#[derive(Serialize, Deserialize)]
pub struct KMeansModel {
    pub centroids: Array2<f64>,
}

impl KMeansModel {
    /// Nearest centroid + distance. Loops are column-wise over contiguous slices, so the
    /// inner loop auto-vectorises; cost O(n * k * d).
    pub fn assign(&self, x: &Mat) -> (Vec<i64>, Vec<f64>) {
        let n = x.rows;
        let mut best = vec![f64::INFINITY; n];
        let mut label = vec![0i64; n];
        let mut d = vec![0.0; n];
        for c in 0..self.centroids.nrows() {
            d.iter_mut().for_each(|v| *v = 0.0);
            for j in 0..x.cols() {
                let m = self.centroids[[c, j]];
                for (acc, &v) in d.iter_mut().zip(x.col(j)) {
                    let t = v - m;
                    *acc += t * t;
                }
            }
            for i in 0..n {
                if d[i] < best[i] {
                    best[i] = d[i];
                    label[i] = c as i64;
                }
            }
        }
        (label, best.into_iter().map(f64::sqrt).collect())
    }
}

pub fn kmeans(x: &Mat, p: &Params, seed: u64) -> Result<KMeansModel> {
    x.ensure_finite()?;
    let iters = p.usize(&["max_iterations"], 300)? as u64;
    let tol = p.f64(&["tolerance"], 1e-4)?;
    let runs = p.usize(&["n_runs"], 10)?;
    let init = p.text(&["init"]).map(str::to_ascii_lowercase);

    let fit = |k: usize| -> Result<KMeansModel> {
        if k < 1 || k > x.rows {
            return invalid(format!("k = {k} is out of range for {} rows", x.rows));
        }
        let ds = DatasetBase::from(x.view());
        let params = KMeans::params_with_rng(k, rng(seed)).max_n_iterations(iters).tolerance(tol).n_runs(runs);
        let params = match init.as_deref() {
            None | Some("kmeans++") => params.init_method(KMeansInit::KMeansPlusPlus),
            Some("random") => params.init_method(KMeansInit::Random),
            Some("kmeans||") => params.init_method(KMeansInit::KMeansPara),
            Some(o) => return invalid(format!("unknown init `{o}` (kmeans++, random, kmeans||)")),
        };
        let m = params.fit(&ds).backend()?;
        Ok(KMeansModel { centroids: m.centroids().to_owned() })
    };

    if p.bool(&["auto_k"], false)? {
        // pick k in 2..=max_k by silhouette
        let max_k = p.usize(&["max_k"], 10)?.min(x.rows.saturating_sub(1)).max(2);
        let mut best: Option<(f64, KMeansModel)> = None;
        for k in 2..=max_k {
            let m = fit(k)?;
            let (labels, _) = m.assign(x);
            if let Ok(s) = metrics::cluster(Metric::Silhouette, x, &labels) {
                if best.as_ref().map_or(true, |(b, _)| s > *b) {
                    best = Some((s, m));
                }
            }
        }
        return best.map(|(_, m)| m).ok_or_else(|| MlError::Invalid("auto_k could not find a valid clustering".into()));
    }
    fit(p.usize(&["k", "n_clusters", "num_clusters"], 8)?)
}

pub fn gmm(x: &Mat, p: &Params, seed: u64) -> Result<GaussianMixtureModel<f64>> {
    x.ensure_finite()?;
    let k = p.usize(&["k", "n_clusters", "num_clusters"], 3)?;
    if let Some(c) = p.text(&["covariance"]) {
        if !c.eq_ignore_ascii_case("full") {
            return unsupported("GMM covariance types other than `full`");
        }
    }
    let ds = DatasetBase::from(x.view());
    GaussianMixtureModel::params(k)
        .n_runs(p.usize(&["n_runs"], 1)? as u64)
        .tolerance(p.f64(&["tolerance"], 1e-3)?)
        .max_n_iterations(p.usize(&["max_iterations"], 100)? as u64)
        .reg_covariance(p.f64(&["reg_covariance"], 1e-6)?)
        .with_rng(rng(seed))
        .fit(&ds)
        .backend()
}

pub fn dbscan(x: &Mat, p: &Params) -> Result<Pred> {
    x.ensure_finite()?;
    let eps = p.f64(&["eps", "tolerance"], 0.5)?;
    let min_points = p.usize(&["min_points", "min_samples"], 5)?;
    let labels = Dbscan::params(min_points).tolerance(eps).check().backend()?.transform(&x.view());
    Ok(Pred::Labels { labels: labels.iter().map(|l| l.map_or(-1, |v| v as i64)).collect(), dist: None })
}


