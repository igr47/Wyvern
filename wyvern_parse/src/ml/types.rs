//! Value types shared by several ML statements.

use crate::ast::{Expr, ObjectName, Prop, PropValue, Relation};
use std::borrow::Cow;
use std::time::Duration;

name_enum! {
    /// What the model is asked to do. `None` on a statement = infer from the target.
    pub enum Task {
        Classification => "classification" | "classify" | "class",
        Binary => "binary" | "binary_classification",
        Multiclass => "multiclass" | "multi_class",
        Regression => "regression" | "regress",
        Quantile => "quantile",
        Ranking => "ranking" | "rank" | "lambdarank",
        Forecast => "forecast" | "timeseries" | "time_series",
    }
}

name_enum! {
    /// Evaluation / tuning metrics (shared by `METRIC`, `METRICS (..)`, `TUNE`).
    pub enum Metric {
        Accuracy => "accuracy" | "acc",
        Precision => "precision",
        Recall => "recall",
        F1 => "f1" | "f1_score",
        Auc => "auc" | "auc_roc" | "roc_auc",
        AucPr => "auc_pr" | "pr_auc",
        LogLoss => "logloss" | "log_loss" | "cross_entropy",
        ConfusionMatrix => "confusion_matrix",
        Mae => "mae",
        Mse => "mse",
        Rmse => "rmse",
        R2 => "r2",
        Mape => "mape",
        Smape => "smape",
        Silhouette => "silhouette",
        DaviesBouldin => "davies_bouldin",
        Inertia => "inertia",
        Ndcg => "ndcg",
    }
}

name_enum! {
    pub enum SplitStrategy {
        Random => "random" | "shuffle",
        Stratified => "stratified",
        // Chronological: the last rows (by the TIME column) become validation/test.
        Time => "time" | "chronological",
        // Whole groups stay on one side (`group = col`).
        Group => "group",
    }
}

/// `SPLIT (test = 0.2, validation = 0.1, strategy = stratified, seed = 7, group = customer)`
#[derive(Debug, Clone, PartialEq)]
pub struct Split<'a> {
    pub test: f64,
    pub validation: f64,
    pub strategy: SplitStrategy,
    pub group_by: Option<&'a str>,
    pub seed: Option<u64>,
}

impl Default for Split<'_> {
    fn default() -> Self {
        Split { test: 0.2, validation: 0.0, strategy: SplitStrategy::Random, group_by: None, seed: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Device {
    #[default]
    Cpu,
    Gpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Runtime {
    pub device: Device,
    /// `None` = all cores
    pub threads: Option<u32>,
    pub deterministic: Option<bool>,
}

// --------------------------------------------------------------------- tuning
name_enum! {
    pub enum TuneMethod {
        Grid => "grid",
        Random => "random",
        Bayesian => "bayesian" | "bayes" | "tpe",
    }
}

/// One searched hyper-parameter: `num_leaves IN [15, 31, 63]` or
/// `learning_rate IN RANGE(0.01, 0.3) LOG`.
#[derive(Debug, Clone, PartialEq)]
pub struct Dim<'a> {
    pub name: &'a str,
    pub domain: Domain<'a>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Domain<'a> {
    Choices(Vec<PropValue<'a>>),
    Range { lo: f64, hi: f64, log: bool, step: Option<f64> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tune<'a> {
    pub method: TuneMethod,
    pub trials: u32,
    pub folds: u32,
    pub metric: Option<Metric>,
    pub jobs: Option<u32>,
    pub timeout: Option<Duration>,
    pub space: Vec<Dim<'a>>,
}

// ---------------------------------------------------------------- preprocessing
name_enum! {
    pub enum StepKind {
        Impute => "impute" | "fill",
        Scale => "scale" | "normalize",
        Encode => "encode",
        Sample => "sample" | "resample",
        // Feature selection / pruning.
        Prune => "prune" | "keep_best",
        // Outlier clipping / winsorising.
        Clip => "clip" | "winsorize",
        // Numeric transforms (log, sqrt, box-cox, yeo-johnson ...).
        Transform => "transform",
        Reduce => "reduce",
    }
}

/// `SCALE standard ON (a, b) WITH (with_mean = true)`
#[derive(Debug, Clone, PartialEq)]
pub struct Step<'a> {
    pub kind: StepKind,
    /// `mean`, `standard`, `onehot`, `smote`, `mutual_info` ... (interpreted by the executor)
    pub method: Option<&'a str>,
    /// empty = every applicable column
    pub columns: Vec<&'a str>,
    pub params: Vec<Prop<'a>>,
}

/// Steps run in order at training time and are stored with the model, so
/// `PREDICT` repeats them (fitted on train, applied to new data - no leakage).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Preprocess<'a> {
    /// Named pipeline created with `CREATE PIPELINE`; runs before `steps`.
    pub pipeline: Option<ObjectName<'a>>,
    pub steps: Vec<Step<'a>>,
}

impl Preprocess<'_> {
    pub fn is_empty(&self) -> bool { self.pipeline.is_none() && self.steps.is_empty() }
}

// ------------------------------------------------------------------ time series
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Lags {
    /// Let the executor pick (ACF based).
    #[default]
    Auto,
    List(Vec<u32>),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Seasonality {
    Off,
    #[default]
    Auto,
    Period(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Difference {
    /// Difference only if a stationarity test fails.
    Auto,
    Order(u32),
}

/// Feature engineering for forecasting with tabular learners (lags, rolling stats,
/// calendar features), shared by `CREATE MODEL`, `PREPARE` and `FORECAST`.
#[derive(Debug, Clone, PartialEq)]
pub struct TimeSeries<'a> {
    pub time: &'a str,
    /// several independent series in one table (`PANEL BY (store, sku)`)
    pub panel: Vec<&'a str>,
    pub lags: Lags,
    pub rolling: Lags,
    pub calendar: bool,
    pub seasonality: Seasonality,
    pub difference: Option<Difference>,
    pub horizon: Option<u32>,
}

impl<'a> TimeSeries<'a> {
    pub fn new(time: &'a str) -> Self {
        TimeSeries {
            time, panel: vec![], lags: Lags::Auto, rolling: Lags::Auto, calendar: true,
            seasonality: Seasonality::Auto, difference: None, horizon: None,
        }
    }
}

// ----------------------------------------------------------------------- inputs
/// Rows to read: a table or sub-query, with an optional filter.
#[derive(Debug, Clone, PartialEq)]
pub struct Source<'a> {
    pub relation: Relation<'a>,
    pub filter: Option<Expr<'a>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Features<'a> {
    Columns(Vec<&'a str>),
    /// `FEATURES *` / `FEATURES * EXCLUDE (id, name)`: every column except target & excluded
    All { exclude: Vec<&'a str> },
}

impl Default for Features<'_> {
    fn default() -> Self { Features::All { exclude: Vec::new() } }
}

// --------------------------------------------------------------------- outputs
name_enum! {
    /// Extra output columns of `PREDICT`, requested with `WITH ..`.
    pub enum EmitKind {
        Probabilities => "probabilities" | "probability" | "proba" | "probs",
        Confidence => "confidence",
        Distances => "distances" | "distance",
        Centroids => "centroids" | "centroid",
        Scores => "scores" | "score",
        Tags => "tags" | "tag",
        Alerts => "alerts" | "alert",
        Silhouette => "silhouette",
        Residuals => "residuals" | "residual",
        Contributions => "contributions" | "shap",
        LeafIndex => "leaves" | "leaf",
        Components => "components",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Emit<'a> {
    pub kind: EmitKind,
    pub alias: Option<&'a str>,
}

/// Which input columns are copied to the output (wide tables: keep it small).
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Keep<'a> {
    #[default]
    All,
    Only(Vec<&'a str>),
}

name_enum! {
    pub enum IntervalMethod {
        Conformal => "conformal",
        Bootstrap => "bootstrap",
        Quantile => "quantile",
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    pub level: f64,
    pub method: IntervalMethod,
}

/// Anomaly post-processing: contamination, tag text, severity ladder.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct AnomalySpec<'a> {
    pub contamination: Option<f64>,
    pub tag: Option<Cow<'a, str>>,
    /// ascending by threshold: `[("HIGH", 0.7), ("CRITICAL", 0.9)]`
    pub severity: Vec<(Cow<'a, str>, f64)>,
}

name_enum! {
    pub enum ExplainMethod {
        Gain => "gain",
        Split => "split",
        Shap => "shap" | "contrib",
        Permutation => "permutation",
    }
}

name_enum! {
    pub enum ForecastMethod {
        Recursive => "recursive",
        Direct => "direct",
        Mimo => "mimo",
        Ensemble => "ensemble",
    }
}

name_enum! {
    pub enum ScenarioKind {
        MonteCarlo => "monte_carlo" | "montecarlo",
        Bootstrap => "bootstrap",
        Parametric => "parametric",
    }
}

name_enum! {
    pub enum AnalyzeKind {
        Correlation => "correlation" | "corr",
        Importance => "importance",
        MutualInfo => "mutual_info" | "mi",
        Vif => "vif",
        Missing => "missing",
        Outliers => "outliers",
        Drift => "drift",
        Distribution => "distribution" | "profile",
    }
}

name_enum! {
    pub enum Section {
        Params => "params" | "parameters" | "hyperparameters",
        Features => "features",
        Metrics => "metrics",
        Importance => "importance",
        Preprocessing => "preprocessing" | "pipeline",
        Training => "training",
    }
}

name_enum! {
    pub enum CatalogKind {
        Models => "models",
        Pipelines => "pipelines",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectKind {
    Model,
    Pipeline,
}

