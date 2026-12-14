//! EXPLAIN MODEL m [ON t] [METHOD gain|split|permutation]
//! gain / split come from training; permutation is computed on the given data.
//! Per-row SHAP is not implemented yet.

use super::evaluate::labelled;
use super::{finish, MlOutput, MlRuntime};
use crate::error::*;
use crate::frame::{floats, texts, Frame};
use crate::host::MlHost;
use crate::metrics::evaluate_supervised;
use crate::model::{StoredModel, TaskKind};
use crate::store::ModelStore;
use crate::util::rng;
use rand::seq::SliceRandom;
use wyvern_parse::ml::{Explain, ExplainMethod, Metric};

pub fn explain(rt: &mut MlRuntime, host: &mut dyn MlHost, e: &Explain<'_>) -> Result<MlOutput> {
    let model = rt.store.get(&ModelStore::key(&host.current_db(), &e.model))?;
    if !model.family().is_supervised() {
        return unsupported("EXPLAIN for unsupervised models");
    }
    let mut rows: Vec<(String, f64)> = match (e.method, &e.source) {
        (ExplainMethod::Gain, _) => model.importance_gain.clone(),
        (ExplainMethod::Split, _) => model.importance_split.clone(),
        (ExplainMethod::Shap, Some(_)) => return unsupported("per-row SHAP contributions"),
        (ExplainMethod::Shap | ExplainMethod::Permutation, None) => {
            return invalid("this METHOD needs `ON <table>`")
        }
        (ExplainMethod::Permutation, Some(src)) => {
            let mut frame = host.fetch(src)?;
            if let Some(n) = e.limit {
                frame = frame.head(n as usize);
            }
            permutation(&model, &frame)?
        }
    };
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    if let Some(top) = e.top {
        rows.truncate(top as usize);
    }
    let out = Frame::new(
        vec!["feature".into(), "importance".into()],
        vec![
            texts(rows.iter().map(|r| r.0.clone()).collect()).into(),
            floats(rows.iter().map(|r| r.1).collect()).into(),
        ],
    );
    finish(host, &e.into, out)
}

/// Loss increase (RMSE / log-loss) when one feature column is shuffled.
fn permutation(model: &StoredModel, frame: &Frame) -> Result<Vec<(String, f64)>> {
    let (sub, truth) = labelled(model, frame)?;
    let mut x = model.features.encode(&sub)?;
    model.pipeline.apply(&mut x)?;
    let metric = if model.task == Some(TaskKind::Regression) { Metric::Rmse } else { Metric::LogLoss };
    let eval = |x: &crate::mat::Mat| -> Result<f64> {
        Ok(evaluate_supervised(&model.learner.predict(x)?, &truth, &[metric])?[0].1)
    };
    let base = eval(&x)?;
    let mut r = rng(42);
    let mut out = Vec::with_capacity(x.cols());
    for j in 0..x.cols() {
        let orig = x.col(j).to_vec();
        x.col_mut(j).shuffle(&mut r);
        let loss = eval(&x)?;
        x.col_mut(j).copy_from_slice(&orig);
        out.push((x.names[j].clone(), loss - base));
    }
    Ok(out)
}

