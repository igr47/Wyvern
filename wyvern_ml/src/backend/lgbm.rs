//! LightGBM adapter (crate `lightgbm3`, the maintained fork of lightgbm-rs).
//!
//! This is the ONLY file that touches the LightGBM API.
//! Notes:
//! * data goes in as one flat column-major `f32` slice (no `Vec<Vec<f64>>` copy)
//! * the booster is persisted as LightGBM's own text model (`save_string`)
//! * text features arrive as ordinal codes and are treated as numeric by the dataset;
//!   use `ENCODE onehot` when a feature is truly nominal.

use crate::error::*;
use crate::learner::Pred;
use crate::mat::Mat;
use crate::params::Params;
use lightgbm3::{Booster, Dataset, ImportanceType};
use serde_json::{json, Map, Value};

pub struct TrainCfg<'a> {
    pub objective: &'a str,
    /// 0 = regression, 2 = binary, >2 = multiclass
    pub num_class: usize,
    pub rounds: Option<usize>,
    pub params: &'a Params,
    pub seed: Option<u64>,
    pub threads: Option<u32>,
    pub gpu: bool,
    pub deterministic: bool,
}

pub struct Trained {
    pub booster: String,
    pub gain: Vec<f64>,
    pub split: Vec<f64>,
}

pub fn train(x: &Mat, y: &[f32], cfg: &TrainCfg<'_>) -> Result<Trained> {
    if x.rows == 0 || x.rows != y.len() {
        return invalid("training data is empty or labels do not match the rows");
    }
    let mut p = Map::new();
    p.insert("objective".into(), json!(cfg.objective));
    if cfg.num_class > 2 {
        p.insert("num_class".into(), json!(cfg.num_class));
    }
    p.insert("verbosity".into(), json!(-1));
    p.insert("num_iterations".into(), json!(cfg.rounds.unwrap_or(100)));
    if let Some(s) = cfg.seed {
        p.insert("seed".into(), json!(s));
    }
    if let Some(t) = cfg.threads {
        p.insert("num_threads".into(), json!(t));
    }
    if cfg.gpu {
        p.insert("device_type".into(), json!("gpu"));
    }
    if cfg.deterministic {
        p.insert("deterministic".into(), json!(true));
    }
    // user `WITH (...)` wins over the defaults above (already validated by the parser)
    for (k, v) in &cfg.params.0 {
        p.insert(k.to_ascii_lowercase(), v.to_json());
    }

    let data = x.to_f32();
    let ds = Dataset::from_slice(&data, y, x.cols() as i32, false).backend()?;
    let booster = Booster::train(ds, &Value::Object(p)).backend()?;
    Ok(Trained {
        booster: booster.save_string().backend()?,
        gain: booster.feature_importance(ImportanceType::Gain).backend()?,
        split: booster.feature_importance(ImportanceType::Split).backend()?,
    })
}

pub fn predict(booster: &str, x: &Mat, classes: usize) -> Result<Pred> {
    let b = Booster::from_string(booster).backend()?;
    let data = x.to_f32();
    let raw = b.predict(&data, x.cols() as i32, false).backend()?;
    let expected = x.rows * if classes > 2 { classes } else { 1 };
    if raw.len() != expected {
        return Err(MlError::Backend(format!("unexpected prediction size {} (expected {expected})", raw.len())));
    }
    Ok(match classes {
        0 => Pred::Values(raw),
        2 => Pred::Proba { k: 2, p: raw.iter().flat_map(|&p| [1.0 - p, p]).collect() },
        k => Pred::Proba { k, p: raw },
    })
}


