//! CREATE MODEL: supervised (LightGBM) and unsupervised (linfa / in-crate) training.

use super::{collect_steps, done, MlOutput, MlRuntime};
use crate::backend::{self, anomaly, lgbm};
use crate::error::*;
use crate::frame::{floats, texts, Frame};
use crate::host::MlHost;
use crate::learner::{Learner, Pred};
use crate::mat::{resolve_features, FeatureSpace};
use crate::metrics;
use crate::model::{StoredModel, TaskKind};
use crate::output::{assemble, OutReq};
use crate::params::{OwnedStep, Params};
use crate::prep::Pipeline;
use crate::split::{self, SplitInput};
use crate::store::ModelStore;
use crate::target::{TargetData, Truth};
use crate::util::{hash_str, now_unix, quantile};
use wyvern_parse::ml::*;
use wyvern_storage::Column;

struct Trained {
    model: StoredModel,
    report: Vec<(String, f64)>,
    /// rows + predictions to write for `INTO`
    into_rows: Option<(Frame, Pred)>,
}

pub fn create_model(rt: &mut MlRuntime, host: &mut dyn MlHost, m: &CreateModel<'_>) -> Result<MlOutput> {
    let db = host.current_db();
    let key = ModelStore::key(&db, &m.name);
    if rt.store.contains(&key) {
        if m.if_not_exists {
            return done(format!("model `{}` already exists", m.name.name));
        }
        if !m.or_replace {
            return invalid(format!("model `{}` already exists (use CREATE OR REPLACE MODEL)", m.name.name));
        }
    }
    if m.tune.is_some() { return unsupported("TUNE"); }
    if m.cv_folds.is_some() { return unsupported("CROSS VALIDATE"); }
    if m.early_stopping.is_some() { return unsupported("EARLY STOPPING"); }
    if m.weight.is_some() { return unsupported("WEIGHT"); }
    if m.timeseries.is_some() { return unsupported("time-series feature engineering (TIME / LAGS / ...)"); }

    let frame = host.fetch(&m.source)?;
    if frame.rows == 0 {
        return invalid("training source returned no rows");
    }
    let steps = collect_steps(&rt.store, &db, &m.preprocess)?;
    let t = if m.algorithm.family().is_supervised() { supervised(&frame, m, &steps)? } else { unsupervised(&frame, m, &steps)? };
    let Trained { mut model, report, into_rows } = t;
    model.name = m.name.name.to_string();
    model.comment = m.comment.as_ref().map(|c| c.to_string());

    if let (Some(into), Some((rows, pred))) = (&m.into, into_rows) {
        let out = assemble(
            &rows,
            pred,
            &model.view(),
            &OutReq { output: None, keep: &Keep::All, emit: &[], anomaly: &AnomalySpec::default(), interval: None, target: None },
        )?;
        host.store(into, out)?;
    }
    if m.save {
        rt.store.put(key, model)?;
    }
    let names: Vec<String> = report.iter().map(|(n, _)| n.clone()).collect();
    let values: Vec<f64> = report.iter().map(|(_, v)| *v).collect();
    Ok(MlOutput::Rows(Frame::new(
        vec!["metric".into(), "value".into()],
        vec![texts(names).into(), floats(values).into()],
    )))
}

fn group_hashes(col: &Column) -> Vec<u64> {
    (0..col.len()).map(|i| hash_str(&col.get(i).to_string())).collect()
}

fn supervised(frame: &Frame, m: &CreateModel<'_>, steps: &[OwnedStep]) -> Result<Trained> {
    let target = m.target.ok_or_else(|| MlError::Invalid("TARGET is required".into()))?;
    let tcol = frame.col(target)?;
    let keep: Vec<usize> = (0..frame.rows).filter(|&i| !tcol.is_null(i)).collect();
    let base = if keep.len() == frame.rows { frame.clone() } else { frame.take(&keep) };
    if base.rows < 10 {
        return invalid("need at least 10 rows with a non-NULL target");
    }
    let td = TargetData::from_column(base.col(target)?, m.task)?;
    let names = resolve_features(&base, &m.features, &[target])?;
    if names.is_empty() {
        return invalid("no feature columns left after excluding the target");
    }
    let space = FeatureSpace::infer(&base, &names)?;
    let mat = space.encode(&base)?;
    let params = Params::from_props(&m.params);
    let seed = m.seed.or(m.split.seed).unwrap_or(42);

    // ---- split (preprocessing is fitted on the train part only)
    let strat = match &td.truth {
        Truth::Cls(y) => Some(y.as_slice()),
        _ => None,
    };
    if m.split.strategy == SplitStrategy::Stratified && strat.is_none() {
        return invalid("stratified split needs a classification target");
    }
    let groups = m.split.group_by.map(|g| base.col(g).map(|c| group_hashes(c))).transpose()?;
    let idx = split::make(&m.split, &SplitInput { n: base.rows, strat, group: groups.as_deref(), order: None }, seed)?;

    let mut xtr = mat.take_rows(&idx.train);
    let pipeline = Pipeline::fit_apply(steps, &mut xtr, &space)?;
    let ytr = td.lgbm_labels(&idx.train);

    // ---- train
    let (objective, classes) = match td.task {
        TaskKind::Regression => (if m.task == Some(Task::Quantile) { "quantile" } else { "regression" }, 0),
        TaskKind::Binary => ("binary", 2),
        TaskKind::Multiclass => ("multiclass", td.classes.len()),
    };
    let cfg = lgbm::TrainCfg {
        objective,
        num_class: classes,
        rounds: m.rounds.map(|r| r as usize),
        params: &params,
        seed: Some(seed),
        threads: m.runtime.threads,
        gpu: m.runtime.device == Device::Gpu,
        deterministic: m.runtime.deterministic.unwrap_or(false),
    };
    let fit = lgbm::train(&xtr, &ytr, &cfg)?;
    let learner = Learner::Lgbm { booster: fit.booster, classes };

    // ---- evaluate on the held-out part (test, else validation, else fall back to train)
    let holdout = !idx.test.is_empty() || !idx.valid.is_empty();
    let eval_idx = if !idx.test.is_empty() { &idx.test } else if !idx.valid.is_empty() { &idx.valid } else { &idx.train };
    let mut xe = mat.take_rows(eval_idx);
    pipeline.apply(&mut xe)?;
    let pred = learner.predict(&xe)?;
    let truth = td.truth.take(eval_idx);
    let list = m.metric.map(|x| vec![x]).unwrap_or_else(|| metrics::defaults(td.task));
    let prefix = if holdout { "" } else { "train_" };
    let mut report: Vec<(String, f64)> = metrics::evaluate_supervised(&pred, &truth, &list)?
        .into_iter()
        .map(|(n, v)| (format!("{prefix}{n}"), v))
        .collect();
    report.push(("rows_train".into(), idx.train.len() as f64));
    report.push(("rows_eval".into(), eval_idx.len() as f64));

    // split-conformal calibration table for INTERVAL
    let calibration = match (&pred, &truth) {
        (Pred::Values(p), Truth::Reg(y)) if holdout => {
            let mut r: Vec<f64> = p.iter().zip(y).map(|(a, b)| (a - b).abs()).collect();
            r.sort_by(f64::total_cmp);
            (0..=200).map(|i| quantile(&r, i as f64 / 200.0)).collect()
        }
        _ => vec![],
    };

    let zip = |v: &[f64]| xtr.names.iter().cloned().zip(v.iter().copied()).collect::<Vec<_>>();
    let model = StoredModel {
        name: String::new(),
        algorithm: m.algorithm.name().to_string(),
        task: Some(td.task),
        target: Some(target.to_string()),
        classes: td.classes.clone(),
        label_is_int: td.label_is_int,
        features: space,
        pipeline,
        learner,
        params,
        metrics: report.clone(),
        importance_gain: zip(&fit.gain),
        importance_split: zip(&fit.split),
        anomaly: None,
        calibration,
        rows_trained: idx.train.len(),
        comment: None,
        created_unix: now_unix(),
    };
    let into_rows = m.into.is_some().then(|| (base.take(eval_idx), pred));
    Ok(Trained { model, report, into_rows })
}

fn unsupervised(frame: &Frame, m: &CreateModel<'_>, steps: &[OwnedStep]) -> Result<Trained> {
    let names = resolve_features(frame, &m.features, &[])?;
    if names.is_empty() {
        return invalid("no feature columns");
    }
    let space = FeatureSpace::infer(frame, &names)?;
    let mut x = space.encode(frame)?;
    let pipeline = Pipeline::fit_apply(steps, &mut x, &space)?;
    let params = Params::from_props(&m.params);
    let seed = m.seed.unwrap_or(42);

    let learner = backend::fit_unsupervised(m.algorithm, &x, &params, seed)?;
    let pred = learner.predict(&x)?;

    let mut report = vec![("rows_train".to_string(), x.rows as f64)];
    let mut anomaly_cfg = None;
    match &pred {
        Pred::Labels { labels, .. } => {
            let k = labels.iter().filter(|&&l| l >= 0).collect::<std::collections::BTreeSet<_>>().len();
            report.push(("n_clusters".into(), k as f64));
            for metric in [Metric::Silhouette, Metric::Inertia, Metric::DaviesBouldin] {
                if let Ok(v) = metrics::cluster(metric, &x, labels) {
                    report.push((metric.as_str().to_string(), v));
                }
            }
        }
        Pred::Scores(s) => {
            let cfg = anomaly::make_cfg(m.algorithm, s, &m.anomaly, &params)?;
            let flagged = s.iter().filter(|&&v| v >= cfg.cutoff).count();
            report.push(("cutoff".into(), cfg.cutoff));
            report.push(("anomaly_rate".into(), flagged as f64 / s.len().max(1) as f64));
            anomaly_cfg = Some(cfg);
        }
        Pred::Projection(p) => report.push(("n_components".into(), p.cols() as f64)),
        _ => {}
    }
    let model = StoredModel {
        name: String::new(),
        algorithm: m.algorithm.name().to_string(),
        task: None,
        target: None,
        classes: vec![],
        label_is_int: false,
        features: space,
        pipeline,
        learner,
        params,
        metrics: report.clone(),
        importance_gain: vec![],
        importance_split: vec![],
        anomaly: anomaly_cfg,
        calibration: vec![],
        rows_trained: x.rows,
        comment: None,
        created_unix: now_unix(),
    };
    let into_rows = m.into.is_some().then(|| (frame.clone(), pred));
    Ok(Trained { model, report, into_rows })
}

