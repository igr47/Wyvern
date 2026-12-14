//! PREDICT USING m ON t ...

use super::{finish, MlOutput, MlRuntime};
use crate::error::*;
use crate::frame::Frame;
use crate::host::MlHost;
use crate::output::{assemble, OutReq};
use crate::store::ModelStore;
use wyvern_parse::ml::Predict;

pub fn predict(rt: &mut MlRuntime, host: &mut dyn MlHost, p: &Predict<'_>) -> Result<MlOutput> {
    let model = rt.store.get(&ModelStore::key(&host.current_db(), &p.model))?;
    let mut frame = host.fetch(&p.source)?;
    if let Some(n) = p.limit {
        frame = frame.head(n as usize); // cut before encoding: no work on discarded rows
    }

    // `FEATURES (a, b)` maps the model's features, by position, onto other columns
    let input = match &p.features {
        None => frame.clone(),
        Some(over) => {
            if over.len() != model.features.cols.len() {
                return invalid(format!("model expects {} features, FEATURES lists {}", model.features.cols.len(), over.len()));
            }
            let cols = over.iter().map(|n| frame.col(n).cloned()).collect::<Result<Vec<_>>>()?;
            Frame::new(model.features.cols.iter().map(|c| c.name.clone()).collect(), cols)
        }
    };

    let mut x = model.features.encode(&input)?;
    model.pipeline.apply(&mut x)?;
    let pred = model.learner.predict(&x)?;

    let target = model.target.as_deref().filter(|t| frame.index_of(t).is_some());
    let out = assemble(
        &frame,
        pred,
        &model.view(),
        &OutReq { output: p.output, keep: &p.keep, emit: &p.emit, anomaly: &p.anomaly, interval: p.interval, target },
    )?;
    finish(host, &p.into, out)
}

