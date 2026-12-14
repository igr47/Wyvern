//! Dimensionality reduction. PCA is fitted by linfa and stored as plain matrices
//! (mean + components [+ whitening scale]); random projection is in-crate; FastICA is
//! ad-hoc only (REDUCE USING fastica).

use crate::error::*;
use crate::learner::Pred;
use crate::mat::Mat;
use crate::params::Params;
use crate::util::rng;
use linfa::prelude::*;
use linfa_ica::fast_ica::FastIca;
use linfa_reduction::Pca;
use ndarray::{s, Array1, Array2};
use rand_distr::{Distribution, StandardNormal};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub struct PcaModel {
    mean: Array1<f64>,
    /// k x d
    components: Array2<f64>,
    scale: Option<Array1<f64>>,
}

impl PcaModel {
    pub fn transform(&self, x: &Mat) -> Mat {
        let centered = &x.view() - &self.mean;
        let mut out = centered.dot(&self.components.t());
        if let Some(sc) = &self.scale {
            out = out / sc;
        }
        Mat::from_array(out, "pc")
    }
}

pub fn pca(x: &Mat, p: &Params) -> Result<PcaModel> {
    x.ensure_finite()?;
    let cap = x.cols().min(x.rows);
    let variance = p.opt_f64(&["variance"])?;
    let whiten = p.bool(&["whiten"], false)?;
    let want = p.usize(&["components", "n_components"], cap.min(2))?;
    // with a variance target, fit every component and cut afterwards
    let n_fit = if variance.is_some() { cap } else { want.min(cap) };
    let model = Pca::params(n_fit).fit(&DatasetBase::from(x.view())).backend()?;
    let ev = model.explained_variance();
    let k = match variance {
        Some(v) => {
            if !(v > 0.0 && v <= 1.0) {
                return invalid("`variance` must be in (0, 1]");
            }
            let total: f64 = ev.sum();
            let mut acc = 0.0;
            ev.iter().position(|e| { acc += e / total; acc >= v }).map_or(n_fit, |i| i + 1)
        }
        None => n_fit,
    };
    Ok(PcaModel {
        mean: model.mean().to_owned(),
        components: model.components().slice(s![..k, ..]).to_owned(),
        scale: whiten.then(|| ev.slice(s![..k]).mapv(|v| v.max(1e-12).sqrt())),
    })
}

#[derive(Serialize, Deserialize)]
pub struct RpModel {
    /// d x k
    proj: Array2<f64>,
}

impl RpModel {
    pub fn transform(&self, x: &Mat) -> Mat {
        Mat::from_array(x.view().dot(&self.proj), "rp")
    }
}

pub fn random_projection(x: &Mat, p: &Params, seed: u64) -> Result<RpModel> {
    let d = x.cols();
    let k = p.usize(&["components", "n_components"], ((d as f64).sqrt().ceil() as usize).max(2))?;
    let mut r = rng(seed);
    let s = 1.0 / (k as f64).sqrt();
    Ok(RpModel { proj: Array2::from_shape_fn((d, k), |_| { let z: f64 = StandardNormal.sample(&mut r); z * s }) })
}

pub fn ica(x: &Mat, p: &Params) -> Result<Pred> {
    x.ensure_finite()?;
    let n = p.usize(&["components", "n_components"], x.cols())?.min(x.cols());
    let model = FastIca::<f64>::params()
        .ncomponents(n)
        .max_iter(p.usize(&["max_iterations"], 200)?)
        .tol(p.f64(&["tolerance"], 1e-4)?)
        .fit(&DatasetBase::from(x.view()))
        .backend()?;
    let out: Array2<f64> = model.predict(&x.view().to_owned());
    Ok(Pred::Projection(Mat::from_array(out, "ic")))
}

