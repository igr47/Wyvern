//! ML statements. Everything borrows from the source text (like the rest of the AST).
//! Big variants are boxed so `Statement` stays small.

use super::algo::{Algorithm, Family};
use super::types::*;
use crate::ast::{ObjectName, Prop, Relation};
use std::borrow::Cow;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq)]
pub enum MlStatement<'a> {
    // lifecycle
    CreateModel(Box<CreateModel<'a>>),
    CreatePipeline(Box<CreatePipeline<'a>>),
    Drop { kind: ObjectKind, name: ObjectName<'a>, if_exists: bool },
    Show(ShowCatalog<'a>),
    Describe(DescribeModel<'a>),
    Export(ModelFile<'a>),
    Import(ModelFile<'a>),
    // using models
    Predict(Box<Predict<'a>>),
    Explain(Box<Explain<'a>>),
    Evaluate(Box<Evaluate<'a>>),
    /// `CLUSTER ..` / `DETECT ANOMALIES ..` / `REDUCE ..` : fit + apply in one go, nothing stored
    Run(Box<AdHoc<'a>>),
    // time series
    Forecast(Box<Forecast<'a>>),
    DetectSeasonality(DetectSeasonality<'a>),
    Simulate(Box<Simulate<'a>>),
    // data prep & analysis
    Prepare(Box<Prepare<'a>>),
    Analyze(Box<Analyze<'a>>),
}

// ------------------------------------------------------------------ CREATE MODEL
/// One statement for every learner. `family()` tells supervised from unsupervised;
/// the parser has already checked that `target` is present iff the family needs it.
#[derive(Debug, Clone, PartialEq)]
pub struct CreateModel<'a> {
    pub name: ObjectName<'a>,
    pub or_replace: bool,
    pub if_not_exists: bool,
    pub algorithm: Algorithm,
    pub task: Option<Task>,
    pub target: Option<&'a str>,
    pub features: Features<'a>,
    pub source: Source<'a>,
    /// sample-weight column
    pub weight: Option<&'a str>,
    /// `WITH (..)`: already validated against the algorithm's parameter list
    pub params: Vec<Prop<'a>>,
    pub split: Split<'a>,
    /// `CROSS VALIDATE n`
    pub cv_folds: Option<u32>,
    /// `EARLY STOPPING n`
    pub early_stopping: Option<u32>,
    /// boosting rounds (`ROUNDS n`)
    pub rounds: Option<u32>,
    pub tune: Option<Box<Tune<'a>>>,
    pub preprocess: Preprocess<'a>,
    pub timeseries: Option<TimeSeries<'a>>,
    pub anomaly: AnomalySpec<'a>,
    pub runtime: Runtime,
    pub metric: Option<Metric>,
    pub seed: Option<u64>,
    pub comment: Option<Cow<'a, str>>,
    /// persist the model (default); `NO SAVE` = train & report only
    pub save: bool,
    /// write held-out predictions / cluster labels here
    pub into: Option<ObjectName<'a>>,
}

impl CreateModel<'_> {
    pub fn family(&self) -> Family { self.algorithm.family() }
}

/// `CREATE PIPELINE p AS (SCALE standard, IMPUTE median ON (age))`
#[derive(Debug, Clone, PartialEq)]
pub struct CreatePipeline<'a> {
    pub name: ObjectName<'a>,
    pub or_replace: bool,
    pub if_not_exists: bool,
    pub steps: Vec<Step<'a>>,
    pub comment: Option<Cow<'a, str>>,
}

// -------------------------------------------------------------------- catalog
#[derive(Debug, Clone, PartialEq)]
pub struct ShowCatalog<'a> {
    pub what: CatalogKind,
    pub family: Option<Family>,
    pub pattern: Option<Cow<'a, str>>,
    pub detailed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DescribeModel<'a> {
    pub name: ObjectName<'a>,
    pub extended: bool,
    /// empty = default sections
    pub sections: Vec<Section>,
}

/// `EXPORT MODEL m TO 'f.json' [FORMAT json]` / `IMPORT MODEL m FROM 'f' [FORMAT ..]`
#[derive(Debug, Clone, PartialEq)]
pub struct ModelFile<'a> {
    pub name: ObjectName<'a>,
    pub path: Cow<'a, str>,
    pub format: Option<&'a str>,
    /// IMPORT only: `OR REPLACE`
    pub or_replace: bool,
}

// ------------------------------------------------------------------ using models
/// `PREDICT USING m ON t [WHERE ..] [AS yhat] [KEEP (id)] [WITH PROBABILITIES] [INTERVAL 0.9] [INTO out] [LIMIT n]`
/// Works for every family: class/value, cluster id, anomaly score, projection.
#[derive(Debug, Clone, PartialEq)]
pub struct Predict<'a> {
    pub model: ObjectName<'a>,
    pub source: Source<'a>,
    /// name of the main output column
    pub output: Option<&'a str>,
    /// override the model's feature names: `FEATURES (a, b)`
    pub features: Option<Vec<&'a str>>,
    pub keep: Keep<'a>,
    pub emit: Vec<Emit<'a>>,
    pub interval: Option<Interval>,
    pub anomaly: AnomalySpec<'a>,
    pub into: Option<ObjectName<'a>>,
    pub limit: Option<u64>,
}

/// `EXPLAIN MODEL m` (global importance)  |  `EXPLAIN MODEL m ON t [LIMIT n] METHOD shap` (per row)
#[derive(Debug, Clone, PartialEq)]
pub struct Explain<'a> {
    pub model: ObjectName<'a>,
    pub source: Option<Source<'a>>,
    pub method: ExplainMethod,
    pub top: Option<u32>,
    pub limit: Option<u64>,
    pub into: Option<ObjectName<'a>>,
}

/// `EVALUATE MODEL m [ON t] [METRICS (auc, f1)] [BY (segment)] [INTO t]`
#[derive(Debug, Clone, PartialEq)]
pub struct Evaluate<'a> {
    pub model: ObjectName<'a>,
    /// `None` = the model's own held-out split
    pub source: Option<Source<'a>>,
    pub metrics: Vec<Metric>,
    pub by: Vec<&'a str>,
    pub into: Option<ObjectName<'a>>,
}

/// Fit-and-apply without storing a model: `CLUSTER`, `DETECT ANOMALIES`, `REDUCE`.
#[derive(Debug, Clone, PartialEq)]
pub struct AdHoc<'a> {
    pub algorithm: Algorithm,
    pub source: Source<'a>,
    pub features: Features<'a>,
    pub params: Vec<Prop<'a>>,
    pub preprocess: Preprocess<'a>,
    pub anomaly: AnomalySpec<'a>,
    pub keep: Keep<'a>,
    pub emit: Vec<Emit<'a>>,
    pub seed: Option<u64>,
    pub into: Option<ObjectName<'a>>,
}

// ------------------------------------------------------------------- time series
#[derive(Debug, Clone, PartialEq)]
pub struct Forecast<'a> {
    pub model: ObjectName<'a>,
    /// `None` = continue from the model's training data
    pub source: Option<Source<'a>>,
    pub time: Option<&'a str>,
    /// empty = the model's targets
    pub values: Vec<&'a str>,
    pub horizon: u32,
    pub method: Option<ForecastMethod>,
    pub interval: Option<Interval>,
    pub scenarios: Option<(u32, ScenarioKind)>,
    pub seasonality: Option<Seasonality>,
    pub dampen_trend: bool,
    pub backtest_splits: Option<u32>,
    /// future values of exogenous features
    pub future: Option<Relation<'a>>,
    pub into: Option<ObjectName<'a>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetectSeasonality<'a> {
    pub source: Source<'a>,
    pub time: &'a str,
    pub value: &'a str,
    pub max_lag: Option<u32>,
    pub into: Option<ObjectName<'a>>,
}

name_enum! {
    pub enum ScenarioPreset {
        Base => "base",
        Bull => "bull",
        Bear => "bear",
        Custom => "custom",
    }
}

/// Monte-Carlo path simulation. Model knobs (`noise`, `mean_reversion`, `spread`, ...)
/// are an option list checked by `parser::ml::build::SIM_PARAMS`.
/// Plotting is *not* part of the statement: run `PLOT` on the `INTO` table.
#[derive(Debug, Clone, PartialEq)]
pub struct Simulate<'a> {
    pub model: ObjectName<'a>,
    pub source: Option<Source<'a>>,
    pub time: Option<&'a str>,
    pub values: Vec<&'a str>,
    pub features: Vec<&'a str>,
    pub steps: u32,
    pub paths: u32,
    pub every: Option<Duration>,
    pub scenario: ScenarioPreset,
    pub scenario_params: Vec<Prop<'a>>,
    pub params: Vec<Prop<'a>>,
    pub indicators: Vec<&'a str>,
    pub ohlc: Option<Duration>,
    /// initial conditions
    pub start: Option<Relation<'a>>,
    pub seed: Option<u64>,
    pub into: Option<ObjectName<'a>>,
}

// --------------------------------------------------------------- prepare / analyze
/// Materialise a feature table: time-series features + preprocessing (+ split flag).
#[derive(Debug, Clone, PartialEq)]
pub struct Prepare<'a> {
    pub source: Source<'a>,
    pub target: Option<&'a str>,
    pub features: Features<'a>,
    pub timeseries: Option<TimeSeries<'a>>,
    pub preprocess: Preprocess<'a>,
    /// adds a `_split` column ('train' | 'valid' | 'test') to the output
    pub split: Option<Split<'a>>,
    pub into: ObjectName<'a>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Analyze<'a> {
    pub source: Source<'a>,
    pub kind: AnalyzeKind,
    pub target: Option<&'a str>,
    pub features: Features<'a>,
    pub params: Vec<Prop<'a>>,
    pub into: Option<ObjectName<'a>>,
}

