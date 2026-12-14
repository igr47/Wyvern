//! One module per library. Adding an algorithm = a fit function here + a `Learner` variant.

pub mod anomaly;
pub mod cluster;
pub mod lgbm;
pub mod reduce;

use crate::error::*;
use crate::learner::{Learner, Pred};
use crate::mat::Mat;
use crate::params::Params;
use wyvern_parse::ml::Algorithm;

/// Fits an unsupervised algorithm that can be stored (CREATE MODEL).
pub fn fit_unsupervised(algo: Algorithm, x: &Mat, p: &Params, seed: u64) -> Result<Learner> {
    Ok(match algo {
        Algorithm::KMeans => Learner::KMeans(cluster::kmeans(x, p, seed)?),
        Algorithm::GaussianMixture => Learner::Gmm(cluster::gmm(x, p, seed)?),
        Algorithm::IsolationForest => Learner::IForest(anomaly::fit_forest(x, p, seed)?),
        Algorithm::ZScore => Learner::ZScore(anomaly::fit_zscore(x, p)?),
        Algorithm::Pca => Learner::Pca(reduce::pca(x, p)?),
        Algorithm::RandomProjection => Learner::Rp(reduce::random_projection(x, p, seed)?),
        Algorithm::Dbscan | Algorithm::FastIca => {
            return unsupported(format!("{} cannot be stored as a model (no out-of-sample predict); use CLUSTER / REDUCE", algo.name()))
        }
        Algorithm::Optics | Algorithm::Hierarchical | Algorithm::LocalOutlierFactor | Algorithm::OneClassSvm => {
            return unsupported(format!("algorithm `{}`", algo.name()))
        }
        Algorithm::LightGbm => return invalid("lightgbm is a supervised algorithm: add TARGET"),
    })
}

/// Fit + predict on the same data (CLUSTER / DETECT ANOMALIES / REDUCE). Returns the
/// learner when it is storable (not used today, but keeps the door open for `INTO MODEL`).
pub fn fit_predict(algo: Algorithm, x: &Mat, p: &Params, seed: u64) -> Result<(Option<Learner>, Pred)> {
    match algo {
        Algorithm::Dbscan => Ok((None, cluster::dbscan(x, p)?)),
        Algorithm::FastIca => Ok((None, reduce::ica(x, p)?)),
        _ => {
            let l = fit_unsupervised(algo, x, p, seed)?;
            let pred = l.predict(x)?;
            Ok((Some(l), pred))
        }
    }
}


