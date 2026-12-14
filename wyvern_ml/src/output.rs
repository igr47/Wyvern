 //! Turns a `Pred` into result columns. Shared by PREDICT, CLUSTER / DETECT / REDUCE,
//! and `CREATE MODEL ... INTO`.

use crate::error::*;
use crate::frame::*;
use crate::learner::Pred;
use crate::mat::column_to_f64;
use crate::model::{AnomalyCfg, TaskKind};
use crate::util::{argmax, quantile, sorted_finite};
use wyvern_parse::ml::{AnomalySpec, Emit, EmitKind, Interval, IntervalMethod, Keep};

/// The model facts output assembly needs (also built on the fly for ad-hoc statements).
pub struct ModelView<'a> {
    #[allow(dead_code)]
    pub task: Option<TaskKind>,
    pub classes: &'a [String],
    pub label_is_int: bool,
    pub anomaly: Option<&'a AnomalyCfg>,
    pub calibration: &'a [f64],
}

pub struct OutReq<'a> {
    pub output: Option<&'a str>,
    pub keep: &'a Keep<'a>,
    pub emit: &'a [Emit<'a>],
    pub anomaly: &'a AnomalySpec<'a>,
    pub interval: Option<Interval>,
    /// name of the target column, used by `WITH RESIDUALS` when present in the input
    pub target: Option<&'a str>,
}

pub fn assemble(frame: &Frame, pred: Pred, mv: &ModelView<'_>, rq: &OutReq<'_>) -> Result<Frame> {
    let mut out = match rq.keep {
        Keep::All => frame.clone(),
        Keep::Only(cols) => frame.select(cols)?,
    };
    let want = |k: EmitKind| rq.emit.iter().find(|e| e.kind == k);
    let mut handled: Vec<EmitKind> = Vec::new();

    match pred {
        Pred::Values(v) => {
            let main = rq.output.unwrap_or("prediction");
            if let Some(e) = want(EmitKind::Residuals) {
                handled.push(EmitKind::Residuals);
                let t = rq.target.ok_or_else(|| MlError::Invalid("WITH RESIDUALS needs a model with a target".into()))?;
                let actual = column_to_f64(frame.col(t)?)?;
                out.set(e.alias.unwrap_or("residual"), floats(actual.iter().zip(&v).map(|(a, p)| a - p).collect()));
            }
            if let Some(iv) = rq.interval {
                if iv.method != IntervalMethod::Conformal {
                    return unsupported("INTERVAL methods other than conformal in PREDICT");
                }
                if mv.calibration.is_empty() {
                    return invalid("this model has no calibration data; train it with a held-out TEST split to use INTERVAL");
                }
                let q = quantile(mv.calibration, iv.level);
                out.set(format!("{main}_lower"), floats(v.iter().map(|p| p - q).collect()));
                out.set(format!("{main}_upper"), floats(v.iter().map(|p| p + q).collect()));
            }
            out.set(main, floats(v));
        }
        Pred::Proba { k, p } => {
            if k != mv.classes.len() {
                return invalid("model output does not match its class list");
            }
            let n = p.len() / k;
            let best: Vec<usize> = (0..n).map(|i| argmax(&p[i * k..(i + 1) * k])).collect();
            let label = if mv.label_is_int {
                ints(best.iter().map(|&c| mv.classes[c].parse().unwrap_or(c as i64)).collect())
            } else {
                texts(best.iter().map(|&c| mv.classes[c].clone()).collect())
            };
            if let Some(e) = want(EmitKind::Probabilities) {
                handled.push(EmitKind::Probabilities);
                let prefix = e.alias.unwrap_or("proba");
                for c in 0..k {
                    out.set(format!("{prefix}_{}", mv.classes[c]), floats((0..n).map(|i| p[i * k + c]).collect()));
                }
            }
            if let Some(e) = want(EmitKind::Confidence) {
                handled.push(EmitKind::Confidence);
                out.set(e.alias.unwrap_or("confidence"), floats(best.iter().enumerate().map(|(i, &c)| p[i * k + c]).collect()));
            }
            out.set(rq.output.unwrap_or("prediction"), label);
        }
        Pred::Labels { labels, dist } => {
            if let Some(e) = want(EmitKind::Distances) {
                handled.push(EmitKind::Distances);
                let d = dist.ok_or_else(|| MlError::Invalid("this algorithm does not produce distances".into()))?;
                out.set(e.alias.unwrap_or("distance"), floats(d));
            }
            out.set(rq.output.unwrap_or("cluster"), ints(labels));
        }
        Pred::Scores(s) => {
            let cfg = mv.anomaly;
            let cutoff = match (rq.anomaly.contamination, cfg) {
                (Some(c), _) => quantile(&sorted_finite(&s), 1.0 - c),
                (None, Some(c)) => c.cutoff,
                (None, None) => return invalid("no anomaly cutoff available; give CONTAMINATION"),
            };
            let tag = rq.anomaly.tag.as_ref().map(|t| t.to_string()).or_else(|| cfg.and_then(|c| c.tag.clone())).unwrap_or_else(|| "ANOMALY".into());
            let ladder: Vec<(String, f64)> = if rq.anomaly.severity.is_empty() {
                cfg.map(|c| c.severity.clone()).unwrap_or_default()
            } else {
                rq.anomaly.severity.iter().map(|(n, t)| (n.to_string(), *t)).collect()
            };
            if let Some(e) = want(EmitKind::Tags) {
                handled.push(EmitKind::Tags);
                out.set(e.alias.unwrap_or("anomaly_tag"), opt_text(s.iter().map(|&v| (v >= cutoff).then(|| tag.clone())).collect()));
            }
            if let Some(e) = want(EmitKind::Alerts) {
                handled.push(EmitKind::Alerts);
                out.set(
                    e.alias.unwrap_or("severity"),
                    opt_text(s.iter().map(|&v| ladder.iter().rev().find(|(_, t)| v >= *t).map(|(n, _)| n.clone())).collect()),
                );
            }
            handled.push(EmitKind::Scores); // the main column already is the score
            out.set(rq.output.unwrap_or("anomaly_score"), floats(s));
        }
        Pred::Projection(m) => {
            handled.push(EmitKind::Components);
            for j in 0..m.cols() {
                let name = match rq.output {
                    Some(o) => format!("{o}_{}", j + 1),
                    None => m.names[j].clone(),
                };
                out.set(name, floats(m.col(j).to_vec()));
            }
        }
    }

    if let Some(e) = rq.emit.iter().find(|e| !handled.contains(&e.kind)) {
        return invalid(format!("`WITH {}` is not available for this model type", e.kind.as_str()));
    }
    Ok(out)
}

