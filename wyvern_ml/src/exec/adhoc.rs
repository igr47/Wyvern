//! CLUSTER / DETECT ANOMALIES / REDUCE: fit and apply in one go, nothing stored.

use super::{collect_steps, finish, MlOutput, MlRuntime};
use crate::backend::{self, anomaly};
use crate::error::*;
use crate::host::MlHost;
use crate::mat::{resolve_features, FeatureSpace};
use crate::learner::Pred;
use crate::output::{assemble, ModelView, OutReq};
use crate::params::Params;
use crate::prep::Pipeline;
use wyvern_parse::ml::{AdHoc, AnomalySpec};

pub fn run(rt: &mut MlRuntime, host: &mut dyn MlHost, a: &AdHoc<'_>) -> Result<MlOutput> {
    let frame = host.fetch(&a.source)?;
    if frame.rows == 0 {
        return invalid("source returned no rows");
    }
    let names = resolve_features(&frame, &a.features, &[])?;
    if names.is_empty() {
        return invalid("no feature columns");
    }
    let space = FeatureSpace::infer(&frame, &names)?;
    let mut x = space.encode(&frame)?;
    let steps = collect_steps(&rt.store, &host.current_db(), &a.preprocess)?;
    Pipeline::fit_apply(&steps, &mut x, &space)?;

    let params = Params::from_props(&a.params);
    let (_learner, pred) = backend::fit_predict(a.algorithm, &x, &params, a.seed.unwrap_or(42))?;

    let cfg = match &pred {
        Pred::Scores(s) => Some(anomaly::make_cfg(a.algorithm, s, &a.anomaly, &params)?),
        _ => None,
    };
    let view = ModelView { task: None, classes: &[], label_is_int: false, anomaly: cfg.as_ref(), calibration: &[] };
    let out = assemble(
        &frame,
        pred,
        &view,
        &OutReq { output: None, keep: &a.keep, emit: &a.emit, anomaly: &AnomalySpec::default(), interval: None, target: None },
    )?;
    finish(host, &a.into, out)
}

