//! Statement dispatch. One file per statement family.

mod adhoc;
mod catalog;
mod create;
mod evaluate;
mod explain;
mod predict;

use crate::error::*;
use crate::frame::Frame;
use crate::host::MlHost;
use crate::params::OwnedStep;
use crate::store::ModelStore;
use std::path::PathBuf;
use wyvern_parse::ast::ObjectName;
use wyvern_parse::ml::{MlStatement, Preprocess};

pub enum MlOutput {
    Rows(Frame),
    Done { message: String, affected: usize },
}

#[derive(Default)]
pub struct MlRuntime {
    pub(crate) store: ModelStore,
}

impl MlRuntime {
    /// `None` = in-memory catalog; `Some(dir)` = models persisted under `dir`.
    pub fn with_dir(dir: Option<PathBuf>) -> Result<Self> {
        Ok(MlRuntime { store: match dir { Some(d) => ModelStore::open(d)?, None => ModelStore::default() } })
    }

    pub fn execute(&mut self, host: &mut dyn MlHost, st: &MlStatement<'_>) -> Result<MlOutput> {
        match st {
            MlStatement::CreateModel(m) => create::create_model(self, host, m),
            MlStatement::CreatePipeline(p) => catalog::create_pipeline(self, host, p),
            MlStatement::Drop { kind, name, if_exists } => catalog::drop(self, host, *kind, name, *if_exists),
            MlStatement::Show(s) => catalog::show(self, host, s),
            MlStatement::Describe(d) => catalog::describe(self, host, d),
            MlStatement::Export(f) => catalog::export(self, host, f),
            MlStatement::Import(f) => catalog::import(self, host, f),
            MlStatement::Predict(p) => predict::predict(self, host, p),
            MlStatement::Explain(e) => explain::explain(self, host, e),
            MlStatement::Evaluate(e) => evaluate::evaluate(self, host, e),
            MlStatement::Run(a) => adhoc::run(self, host, a),
            MlStatement::Forecast(_) | MlStatement::DetectSeasonality(_) | MlStatement::Simulate(_) => {
                unsupported("FORECAST / DETECT SEASONALITY / SIMULATE")
            }
            MlStatement::Prepare(_) | MlStatement::Analyze(_) => unsupported("PREPARE / ANALYZE"),
        }
    }
}

/// Named pipeline (if any) followed by the inline steps.
pub(crate) fn collect_steps(store: &ModelStore, db: &str, p: &Preprocess<'_>) -> Result<Vec<OwnedStep>> {
    let mut v = match &p.pipeline {
        Some(n) => store.pipeline(&ModelStore::key(db, n))?.to_vec(),
        None => vec![],
    };
    v.extend(p.steps.iter().map(OwnedStep::from_ast));
    Ok(v)
}

/// `INTO t` writes the frame to a table, otherwise it is the statement's result.
pub(crate) fn finish(host: &mut dyn MlHost, into: &Option<ObjectName<'_>>, frame: Frame) -> Result<MlOutput> {
    match into {
        Some(n) => {
            let rows = frame.rows;
            host.store(n, frame)?;
            Ok(MlOutput::Done { message: format!("wrote {rows} rows to `{}`", n.name), affected: rows })
        }
        None => Ok(MlOutput::Rows(frame)),
    }
}

pub(crate) fn done(message: impl Into<String>) -> Result<MlOutput> {
    Ok(MlOutput::Done { message: message.into(), affected: 0 })
}

