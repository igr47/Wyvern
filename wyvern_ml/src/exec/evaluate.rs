//! EVALUATE MODEL m [ON t] [METRICS (..)] [BY (..)] [INTO t]

use super::{finish, MlOutput, MlRuntime};
use crate::error::*;
use crate::frame::{floats, ints, texts, Frame};
use crate::host::MlHost;
use crate::mat::column_to_f64;
use crate::learner::Pred;
use crate::metrics;
use crate::model::{StoredModel, TaskKind};
use crate::store::ModelStore;
use crate::target::{encode_with_classes, Truth};
use std::collections::BTreeMap;
use wyvern_parse::ml::{Evaluate, Family, Metric};

pub fn evaluate(rt: &mut MlRuntime, host: &mut dyn MlHost, e: &Evaluate<'_>) -> Result<MlOutput> {
    let model = rt.store.get(&ModelStore::key(&host.current_db(), &e.model))?;

    let out = match &e.source {
        // no ON: report what was measured on the model's own held-out split
        None => {
            let rows: Vec<&(String, f64)> = model
                .metrics
                .iter()
                .filter(|(n, _)| e.metrics.is_empty() || e.metrics.iter().any(|m| n.trim_start_matches("train_") == m.as_str()))
                .collect();
            Frame::new(
                rows.iter().map(|(n, _)| n.clone()).collect(),
                rows.iter().map(|(_, v)| floats(vec![*v]).into()).collect(),
            )
        }
        Some(src) => {
            let frame = host.fetch(src)?;
            // group rows by the BY columns (one group with all rows when BY is empty)
            let mut groups: BTreeMap<Vec<String>, Vec<usize>> = BTreeMap::new();
            let by: Vec<_> = e.by.iter().map(|b| frame.col(b).cloned()).collect::<Result<_>>()?;
            for i in 0..frame.rows {
                groups.entry(by.iter().map(|c| c.get(i).to_string()).collect()).or_default().push(i);
            }
            let mut key_cols: Vec<Vec<String>> = vec![vec![]; e.by.len()];
            let mut counts = vec![];
            let mut metric_cols: Vec<(String, Vec<f64>)> = vec![];
            for (key, idx) in &groups {
                let sub = if e.by.is_empty() { frame.clone() } else { frame.take(idx) };
                let scores = score_frame(&model, &sub, &e.metrics)?;
                for (c, k) in key_cols.iter_mut().zip(key) {
                    c.push(k.clone());
                }
                counts.push(sub.rows as i64);
                for (name, v) in scores {
                    match metric_cols.iter_mut().find(|(n, _)| *n == name) {
                        Some((_, col)) => col.push(v),
                        None => metric_cols.push((name, vec![v])),
                    }
                }
            }
            let mut names: Vec<String> = e.by.iter().map(|b| b.to_string()).collect();
            let mut cols: Vec<_> = key_cols.into_iter().map(|c| texts(c).into()).collect();
            names.push("rows".into());
            cols.push(ints(counts).into());
            for (n, v) in metric_cols {
                names.push(n);
                cols.push(floats(v).into());
            }
            Frame::new(names, cols)
        }
    };
    finish(host, &e.into, out)
}

/// Keeps the rows that have a usable target and returns them with the ground truth.
pub(crate) fn labelled(model: &StoredModel, frame: &Frame) -> Result<(Frame, Truth)> {
    let target = model.target.as_deref().ok_or_else(|| MlError::Invalid("model has no target".into()))?;
    let col = frame.col(target)?;
    let (keep, truth): (Vec<usize>, Truth) = match model.task {
        Some(TaskKind::Regression) => {
            let v = column_to_f64(col)?;
            let keep: Vec<usize> = (0..v.len()).filter(|&i| v[i].is_finite()).collect();
            let t = keep.iter().map(|&i| v[i]).collect();
            (keep, Truth::Reg(t))
        }
        _ => {
            let idx = encode_with_classes(col, &model.classes);
            let keep: Vec<usize> = (0..idx.len()).filter(|&i| idx[i].is_some()).collect();
            let t = keep.iter().filter_map(|&i| idx[i]).collect();
            (keep, Truth::Cls(t))
        }
    };
    if keep.is_empty() {
        return invalid("no rows with a known target value");
    }
    let sub = if keep.len() == frame.rows { frame.clone() } else { frame.take(&keep) };
    Ok((sub, truth))
}

pub(crate) fn score_frame(model: &StoredModel, frame: &Frame, list: &[Metric]) -> Result<Vec<(String, f64)>> {
    match model.family() {
        Family::Supervised => {
            let (sub, truth) = labelled(model, frame)?;
            let mut x = model.features.encode(&sub)?;
            model.pipeline.apply(&mut x)?;
            let pred = model.learner.predict(&x)?;
            let list = if list.is_empty() { metrics::defaults(model.task.unwrap_or(TaskKind::Regression)) } else { list.to_vec() };
            metrics::evaluate_supervised(&pred, &truth, &list)
        }
        Family::Clustering => {
            let mut x = model.features.encode(frame)?;
            model.pipeline.apply(&mut x)?;
            let Pred::Labels { labels, .. } = model.learner.predict(&x)? else {
                return invalid("clustering model returned no labels");
            };
            let list = if list.is_empty() { vec![Metric::Silhouette, Metric::Inertia] } else { list.to_vec() };
            list.iter().map(|&m| Ok((m.as_str().to_string(), metrics::cluster(m, &x, &labels)?))).collect()
        }
        _ => unsupported("EVALUATE for anomaly / reduction models (use PREDICT and inspect the output)"),
    }
}

