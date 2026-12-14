//! What is persisted for a trained model.

use crate::learner::Learner;
use crate::mat::FeatureSpace;
use crate::output::ModelView;
use crate::prep::Pipeline;
use crate::params::Params;
use serde::{Deserialize, Serialize};
use wyvern_parse::ml::{Algorithm, Family};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskKind {
    Regression,
    Binary,
    Multiclass,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskKind::Regression => "regression",
            TaskKind::Binary => "binary",
            TaskKind::Multiclass => "multiclass",
        }
    }
}

pub fn family_name(f: Family) -> &'static str {
    match f {
        Family::Supervised => "supervised",
        Family::Clustering => "clustering",
        Family::Anomaly => "anomaly",
        Family::Reduction => "reduction",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnomalyCfg {
    /// scores >= cutoff are anomalies
    pub cutoff: f64,
    pub tag: Option<String>,
    /// ascending by threshold
    pub severity: Vec<(String, f64)>,
}

#[derive(Serialize, Deserialize)]
pub struct StoredModel {
    pub name: String,
    pub algorithm: String,
    pub task: Option<TaskKind>,
    pub target: Option<String>,
    pub classes: Vec<String>,
    pub label_is_int: bool,
    pub features: FeatureSpace,
    pub pipeline: Pipeline,
    pub learner: Learner,
    pub params: Params,
    /// held-out metrics (what `EVALUATE MODEL m` without `ON` returns)
    pub metrics: Vec<(String, f64)>,
    /// by feature name *after* preprocessing
    pub importance_gain: Vec<(String, f64)>,
    pub importance_split: Vec<(String, f64)>,
    pub anomaly: Option<AnomalyCfg>,
    /// 201 quantiles of |residual| on held-out data (conformal intervals); empty if none
    pub calibration: Vec<f64>,
    pub rows_trained: usize,
    pub comment: Option<String>,
    pub created_unix: u64,
}

impl StoredModel {
    pub fn family(&self) -> Family {
        Algorithm::from_name(&self.algorithm).map(|a| a.family()).unwrap_or(Family::Supervised)
    }

    pub fn view(&self) -> ModelView<'_> {
        ModelView {
            task: self.task,
            classes: &self.classes,
            label_is_int: self.label_is_int,
            anomaly: self.anomaly.as_ref(),
            calibration: &self.calibration,
        }
    }
}

