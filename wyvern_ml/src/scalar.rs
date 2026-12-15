//! predict() as a scalar: score a frame with a stored model and return ONE column.
use crate::error::*;
use crate::frame::Frame;
use crate::learner::Pred;
use crate::output::{assemble, OutReq};
use crate::store::ModelStore;
use crate::MlRuntime;
use std::sync::Arc;
use wyvern_parse::ast::ObjectName;
use wyvern_parse::ml::{AnomalySpec, Emit, EmitKind, Keep};
use wyvern_storage::Column;

pub const SCALAR_FN: &str = "predict";

impl MlRuntime {
    /// Source-column names the model needs (so the engine's scan doesn't prune them).
    pub fn model_features(&self, db: &str, name: &ObjectName<'_>) -> Result<Vec<String>> {
        let m = self.store.get(&ModelStore::key(db, name))?;
        Ok(m.features.cols.iter().map(|c| c.name.clone()).collect())
    }

    pub fn predict_column(&self, db: &str, name: &ObjectName<'_>, frame: &Frame, what: &str) -> Result<Arc<Column>> {
        let model = self.store.get(&ModelStore::key(db, name))?;
        let mut x = model.features.encode(frame)?;
        model.pipeline.apply(&mut x)?;
        let pred = model.learner.predict(&x)?;
        if matches!(pred, Pred::Projection(_)) {
            return invalid("predict() returns one column; use PREDICT or REDUCE for projections");
        }

        let w = what.to_ascii_lowercase();
        let one = |kind| vec![Emit { kind, alias: Some("__o") }];
        let (emit, pick): (Vec<Emit>, String) = match w.as_str() {
            "" | "value" | "class" | "label" | "score" | "cluster" => (vec![], "__v".into()),
            "confidence" => (one(EmitKind::Confidence), "__o".into()),
            "distance" => (one(EmitKind::Distances), "__o".into()),
            "tag" => (one(EmitKind::Tags), "__o".into()),
            "severity" => (one(EmitKind::Alerts), "__o".into()),
            _ if w.starts_with("proba:") => (
                vec![Emit { kind: EmitKind::Probabilities, alias: Some("__p") }],
                format!("__p_{}", &what[6..]), // keep the class's original case
            ),
            _ => return invalid(format!(
                "unknown predict() output `{what}` (value, confidence, proba:<class>, distance, tag, severity)")),
        };

        let (keep, anomaly) = (Keep::All, AnomalySpec::default());
        let out = assemble(
            frame, pred, &model.view(),
            &OutReq { output: Some("__v"), keep: &keep, emit: &emit, anomaly: &anomaly, interval: None, target: None },
        )?;
        out.col(&pick).cloned()
    }
}

