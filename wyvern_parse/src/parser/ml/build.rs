//! Turns a bag of clauses into a statement, enforcing which clauses each
//! statement supports and the family rules (TARGET only for supervised, ...).

use super::clauses::{put, Bag, TsClause};
use crate::ast::*;
use crate::ml::algo::closest;
use crate::ml::*;

pub type R<T> = Result<T, String>;

pub const SIM_PARAMS: &[&str] = &[
    "noise", "trend", "seasonality", "volatility_clustering", "mean_reversion", "mean_reversion_strength",
    "volatility_scale", "microstructure", "spread", "liquidity_impact", "slippage", "slippage_factor",
];

fn lookup<E>(what: &str, w: &str, f: fn(&str) -> Option<E>, names: &[&str]) -> R<E> {
    f(w).ok_or_else(|| {
        let hint = closest(w, names).map(|c| format!(" (did you mean `{c}`?)")).unwrap_or_default();
        format!("unknown {what} `{w}`{hint}; expected one of: {}", names.join(", "))
    })
}

fn check_keys(props: &[Prop<'_>], known: &[&str], ctx: &str) -> R<()> {
    for (i, p) in props.iter().enumerate() {
        if props[..i].iter().any(|q| q.key.eq_ignore_ascii_case(p.key)) {
            return Err(format!("{ctx}: option `{}` given twice", p.key));
        }
        if !known.iter().any(|k| k.eq_ignore_ascii_case(p.key)) {
            return Err(match closest(p.key, known) {
                Some(s) => format!("unknown {ctx} option `{}` (did you mean `{s}`?)", p.key),
                None => format!("unknown {ctx} option `{}`", p.key),
            });
        }
    }
    Ok(())
}

// --------------------------------------------------------------- time-series parts
#[derive(Default)]
pub struct TsParts<'a> {
    time: Option<&'a str>,
    panel: Option<Vec<&'a str>>,
    lags: Option<Lags>,
    rolling: Option<Lags>,
    calendar: Option<bool>,
    seasonality: Option<Seasonality>,
    difference: Option<Difference>,
    horizon: Option<u32>,
}

impl<'a> TsParts<'a> {
    fn into_timeseries(self) -> R<Option<TimeSeries<'a>>> {
        let Some(time) = self.time else {
            if self.panel.is_some() || self.lags.is_some() || self.rolling.is_some() || self.calendar.is_some()
                || self.seasonality.is_some() || self.difference.is_some() || self.horizon.is_some()
            {
                return Err("time-series clauses need `TIME <column>`".into());
            }
            return Ok(None);
        };
        let mut ts = TimeSeries::new(time);
        if let Some(v) = self.panel { ts.panel = v; }
        if let Some(v) = self.lags { ts.lags = v; }
        if let Some(v) = self.rolling { ts.rolling = v; }
        if let Some(v) = self.calendar { ts.calendar = v; }
        if let Some(v) = self.seasonality { ts.seasonality = v; }
        ts.difference = self.difference;
        ts.horizon = self.horizon;
        Ok(Some(ts))
    }

    fn reject_rest(&self, stmt: &str) -> R<()> {
        if self.panel.is_some() || self.lags.is_some() || self.rolling.is_some()
            || self.calendar.is_some() || self.difference.is_some()
        {
            return Err(format!("PANEL/LAGS/ROLLING/CALENDAR/DIFFERENCE are not supported by {stmt}"));
        }
        Ok(())
    }
}

impl<'a> Bag<'a> {
    fn source(&mut self, stmt: &str) -> R<Source<'a>> {
        let relation = self.from.take().ok_or_else(|| format!("{stmt} needs `FROM <table | (query)>`"))?;
        Ok(Source { relation, filter: self.filter.take() })
    }

    fn opt_source(&mut self) -> R<Option<Source<'a>>> {
        match self.from.take() {
            Some(relation) => Ok(Some(Source { relation, filter: self.filter.take() })),
            None if self.filter.is_some() => Err("WHERE needs a FROM/ON source".into()),
            None => Ok(None),
        }
    }

    fn preprocess(&mut self) -> Preprocess<'a> {
        Preprocess { pipeline: self.pipeline.take(), steps: self.steps.take().unwrap_or_default() }
    }

    fn anomaly(&mut self) -> R<AnomalySpec<'a>> {
        let mut severity = self.severity.take().unwrap_or_default();
        if severity.iter().any(|(_, t)| !(0.0..=1.0).contains(t)) {
            return Err("SEVERITY thresholds must be within [0, 1]".into());
        }
        severity.sort_by(|a, b| a.1.total_cmp(&b.1));
        Ok(AnomalySpec { contamination: self.contamination.take(), tag: self.tag.take(), severity })
    }

    fn model_params(&mut self, algo: Algorithm) -> R<Vec<Prop<'a>>> {
        let params = std::mem::take(&mut self.params);
        for (i, p) in params.iter().enumerate() {
            if params[..i].iter().any(|q| q.key.eq_ignore_ascii_case(p.key)) {
                return Err(format!("parameter `{}` given twice", p.key));
            }
            algo.check_param(p.key)?;
        }
        Ok(params)
    }

    fn ts_parts(&mut self) -> R<TsParts<'a>> {
        let mut p = TsParts::default();
        for c in std::mem::take(&mut self.ts) {
            match c {
                TsClause::Time(v) => put(&mut p.time, v, "TIME")?,
                TsClause::Panel(v) => put(&mut p.panel, v, "PANEL BY")?,
                TsClause::Lags(v) => put(&mut p.lags, v, "LAGS")?,
                TsClause::Rolling(v) => put(&mut p.rolling, v, "ROLLING")?,
                TsClause::Calendar(v) => put(&mut p.calendar, v, "CALENDAR")?,
                TsClause::Seasonality(v) => put(&mut p.seasonality, v, "SEASONALITY")?,
                TsClause::Difference(v) => put(&mut p.difference, v, "DIFFERENCE")?,
                TsClause::Horizon(v) => put(&mut p.horizon, v, "HORIZON")?,
            }
        }
        Ok(p)
    }

    fn feature_columns(&mut self, stmt: &str) -> R<Option<Vec<&'a str>>> {
        match self.features.take() {
            None => Ok(None),
            Some(Features::Columns(c)) => Ok(Some(c)),
            Some(Features::All { .. }) => Err(format!("{stmt} needs an explicit FEATURES (a, b, ..) list")),
        }
    }
}

// ------------------------------------------------------------------ builders
pub fn create_model<'a>(
    or_replace: bool,
    if_not_exists: bool,
    name: ObjectName<'a>,
    mut b: Bag<'a>,
) -> R<MlStatement<'a>> {
    let target = b.target.take();
    let algorithm = match (b.using.take(), target.is_some()) {
        (Some(a), _) => a,
        (None, true) => Algorithm::Perpetual,
        (None, false) => {
            let un: Vec<_> = Algorithm::names_in(None)
                .filter(|n| Algorithm::from_name(n).map_or(true, |a| !a.family().is_supervised()))
                .collect();
            return Err(format!("missing `USING <algorithm>` (unsupervised: {})", un.join(", ")));
        }
    };
    let family = algorithm.family();
    if family.is_supervised() {
        if target.is_none() {
            return Err(format!("{} is supervised: add `TARGET <column>`", algorithm.name()));
        }
    } else {
        if target.is_some() {
            return Err(format!("{} is unsupervised: TARGET is not allowed", algorithm.name()));
        }
        if b.task.is_some() || b.weight.is_some() || b.early.is_some() || b.rounds.is_some() || b.split.is_some() {
            return Err(format!("TASK/WEIGHT/EARLY STOPPING/ROUNDS/SPLIT apply to supervised models, not {}", algorithm.name()));
        }
    }
    let anomaly = b.anomaly()?;
    if family != Family::Anomaly && anomaly != AnomalySpec::default() {
        return Err("CONTAMINATION/TAG/SEVERITY only apply to anomaly models".into());
    }
    let timeseries = b.ts_parts()?.into_timeseries()?;
    let m = CreateModel {
        name,
        or_replace,
        if_not_exists,
        algorithm,
        task: b.task.take(),
        target,
        features: b.features.take().unwrap_or_default(),
        source: b.source("CREATE MODEL")?,
        weight: b.weight.take(),
        params: b.model_params(algorithm)?,
        split: b.split.take().unwrap_or_default(),
        cv_folds: b.cv.take(),
        early_stopping: b.early.take(),
        rounds: b.rounds.take(),
        tune: b.tune.take().map(Box::new),
        preprocess: b.preprocess(),
        timeseries,
        anomaly,
        runtime: Runtime {
            device: b.device.take().unwrap_or_default(),
            threads: b.threads.take(),
            deterministic: b.deterministic.then_some(true),
        },
        metric: b.metric.take(),
        seed: b.seed.take(),
        comment: b.comment.take(),
        save: b.save.take().unwrap_or(true),
        into: b.into.take(),
    };
    b.deterministic = false;
    b.reject("CREATE MODEL")?;
    Ok(MlStatement::CreateModel(Box::new(m)))
}

pub fn predict<'a>(model: ObjectName<'a>, mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let source = b.source("PREDICT")?;
    let features = b.feature_columns("PREDICT")?;
    let p = Predict {
        model,
        source,
        output: b.alias.take(),
        features,
        keep: b.keep.take().unwrap_or_default(),
        emit: std::mem::take(&mut b.emit),
        interval: b.interval.take(),
        anomaly: b.anomaly()?,
        into: b.into.take(),
        limit: b.limit.take(),
    };
    b.reject("PREDICT")?;
    Ok(MlStatement::Predict(Box::new(p)))
}

pub fn explain<'a>(model: ObjectName<'a>, mut b: Bag<'a>, importance_only: bool) -> R<MlStatement<'a>> {
    let source = b.opt_source()?;
    let method = match b.method.take() {
        Some(w) => lookup("explain method", w, ExplainMethod::from_name, ExplainMethod::NAMES)?,
        None if source.is_some() && !importance_only => ExplainMethod::Shap,
        None => ExplainMethod::Gain,
    };
    let e = Explain { model, source, method, top: b.top.take(), limit: b.limit.take(), into: b.into.take() };
    b.reject("EXPLAIN")?;
    Ok(MlStatement::Explain(Box::new(e)))
}

pub fn evaluate<'a>(model: ObjectName<'a>, mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let e = Evaluate {
        model,
        source: b.opt_source()?,
        metrics: b.metrics.take().unwrap_or_default(),
        by: b.by.take().unwrap_or_default(),
        into: b.into.take(),
    };
    b.reject("EVALUATE MODEL")?;
    Ok(MlStatement::Evaluate(Box::new(e)))
}

/// `CLUSTER` / `DETECT ANOMALIES` / `REDUCE`: the head fixes the family and default algorithm.
pub fn adhoc<'a>(default: Algorithm, mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let algorithm = b.using.take().unwrap_or(default);
    if algorithm.family() != default.family() {
        return Err(format!(
            "{} is a {:?} algorithm; expected one of: {}",
            algorithm.name(),
            algorithm.family(),
            Algorithm::names_in(Some(default.family())).collect::<Vec<_>>().join(", ")
        ));
    }
    let a = AdHoc {
        algorithm,
        source: b.source("this statement")?,
        features: b.features.take().unwrap_or_default(),
        params: b.model_params(algorithm)?,
        preprocess: b.preprocess(),
        anomaly: b.anomaly()?,
        keep: b.keep.take().unwrap_or_default(),
        emit: std::mem::take(&mut b.emit),
        seed: b.seed.take(),
        into: b.into.take(),
    };
    b.reject("CLUSTER / DETECT ANOMALIES / REDUCE")?;
    Ok(MlStatement::Run(Box::new(a)))
}

pub fn forecast<'a>(model: ObjectName<'a>, mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let parts = b.ts_parts()?;
    parts.reject_rest("FORECAST")?;
    let horizon = parts.horizon.ok_or("FORECAST needs `HORIZON <n>`")?;
    let confidence = b.emit.iter().any(|e| e.kind == EmitKind::Confidence);
    b.emit.retain(|e| e.kind != EmitKind::Confidence); // `WITH CONFIDENCE` = default interval
    let interval = b
        .interval
        .take()
        .or(confidence.then_some(Interval { level: 0.95, method: IntervalMethod::Conformal }));
    let f = Forecast {
        model,
        source: b.opt_source()?,
        time: parts.time,
        values: b.values.take().unwrap_or_default(),
        horizon,
        method: b.method.take().map(|w| lookup("forecast method", w, ForecastMethod::from_name, ForecastMethod::NAMES)).transpose()?,
        interval,
        scenarios: b.scenarios.take().map(|(n, k)| (n, k.unwrap_or(ScenarioKind::MonteCarlo))),
        seasonality: parts.seasonality,
        dampen_trend: std::mem::take(&mut b.dampen),
        backtest_splits: b.backtest.take(),
        future: b.future.take(),
        into: b.into.take(),
    };
    b.reject("FORECAST")?;
    Ok(MlStatement::Forecast(Box::new(f)))
}

pub fn seasonality<'a>(mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let parts = b.ts_parts()?;
    parts.reject_rest("DETECT SEASONALITY")?;
    let time = parts.time.ok_or("DETECT SEASONALITY needs `TIME <column>`")?;
    let value = match b.values.take().as_deref() {
        Some([v]) => *v,
        _ => return Err("DETECT SEASONALITY needs `VALUE <column>`".into()),
    };
    let d = DetectSeasonality { source: b.source("DETECT SEASONALITY")?, time, value, max_lag: b.max_lag.take(), into: b.into.take() };
    b.reject("DETECT SEASONALITY")?;
    Ok(MlStatement::DetectSeasonality(d))
}

pub fn simulate<'a>(model: ObjectName<'a>, mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let parts = b.ts_parts()?;
    parts.reject_rest("SIMULATE")?;
    let params = std::mem::take(&mut b.params);
    check_keys(&params, SIM_PARAMS, "SIMULATE")?;
    let (scenario, scenario_params) = b.scenario.take().unwrap_or((ScenarioPreset::Base, Vec::new()));
    check_keys(&scenario_params, SIM_PARAMS, "SCENARIO")?;
    let s = Simulate {
        model,
        source: b.opt_source()?,
        time: parts.time,
        values: b.values.take().unwrap_or_default(),
        features: b.feature_columns("SIMULATE")?.unwrap_or_default(),
        steps: b.steps_n.take().unwrap_or(100),
        paths: b.paths.take().unwrap_or(100),
        every: b.every.take(),
        scenario,
        scenario_params,
        params,
        indicators: b.indicators.take().unwrap_or_default(),
        ohlc: b.ohlc.take().flatten(),
        start: b.start.take(),
        seed: b.seed.take(),
        into: b.into.take(),
    };
    b.reject("SIMULATE")?;
    Ok(MlStatement::Simulate(Box::new(s)))
}

pub fn prepare<'a>(mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let p = Prepare {
        source: b.source("PREPARE")?,
        target: b.target.take(),
        features: b.features.take().unwrap_or_default(),
        timeseries: b.ts_parts()?.into_timeseries()?,
        preprocess: b.preprocess(),
        split: b.split.take(),
        into: b.into.take().ok_or("PREPARE needs `INTO <table>`")?,
    };
    b.reject("PREPARE")?;
    Ok(MlStatement::Prepare(Box::new(p)))
}

pub fn analyze<'a>(kind: AnalyzeKind, mut b: Bag<'a>) -> R<MlStatement<'a>> {
    let params = std::mem::take(&mut b.params);
    let a = Analyze {
        source: b.source("ANALYZE")?,
        kind,
        target: b.target.take(),
        features: b.features.take().unwrap_or_default(),
        params,
        into: b.into.take(),
    };
    b.reject("ANALYZE")?;
    Ok(MlStatement::Analyze(Box::new(a)))
}

