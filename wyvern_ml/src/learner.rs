//! The fitted-model enum and the common prediction type.

use crate::backend::{anomaly, cluster, lgbm, reduce};
use crate::error::*;
use crate::mat::Mat;
use linfa::prelude::*;
use linfa_clustering::GaussianMixtureModel;
use ndarray::Array1;
use serde::{Deserialize, Serialize};

/// Raw output of a learner; `output.rs` turns it into result columns.
pub enum Pred {
    /// regression
    Values(Vec<f64>),
    /// classification: row-major `n x k` class probabilities
    Proba { k: usize, p: Vec<f64> },
    /// clustering (`-1` = noise) and the distance to the assigned centre when known
    Labels { labels: Vec<i64>, dist: Option<Vec<f64>> },
    /// anomaly score in [0, 1], higher = more anomalous
    Scores(Vec<f64>),
    /// dimensionality reduction
    Projection(Mat),
}

#[derive(Serialize, Deserialize)]
pub enum Learner {
    /// `classes`: 0 = regression, otherwise the number of classes
    Lgbm { booster: String, classes: usize },
    KMeans(cluster::KMeansModel),
    Gmm(GaussianMixtureModel<f64>),
    IForest(anomaly::Forest),
    ZScore(anomaly::ZScore),
    Pca(reduce::PcaModel),
    Rp(reduce::RpModel),
}

impl Learner {
    pub fn predict(&self, x: &Mat) -> Result<Pred> {
        Ok(match self {
            Learner::Lgbm { booster, classes } => lgbm::predict(booster, x, *classes)?,
            Learner::KMeans(m) => {
                x.ensure_finite()?;
                let (labels, d) = m.assign(x);
                Pred::Labels { labels, dist: Some(d) }
            }
            Learner::Gmm(g) => {
                x.ensure_finite()?;
                let l: Array1<usize> = g.predict(&x.view());
                Pred::Labels { labels: l.iter().map(|&v| v as i64).collect(), dist: None }
            }
            Learner::IForest(f) => {
                x.ensure_finite()?;
                Pred::Scores(f.score(x))
            }
            Learner::ZScore(z) => Pred::Scores(z.score(x)),
            Learner::Pca(p) => {
                x.ensure_finite()?;
                Pred::Projection(p.transform(x))
            }
            Learner::Rp(r) => {
                x.ensure_finite()?;
                Pred::Projection(r.transform(x))
            }
        })
    }
}


