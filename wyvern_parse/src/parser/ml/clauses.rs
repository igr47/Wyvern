//! One clause vocabulary for all ML statements.
//!
//! Every statement is `HEAD clause*`; clauses can come in any order. `clause()`
//! parses one clause into a `Cl`, `Bag` collects them (rejecting duplicates), and
//! each statement's builder (`build.rs`) takes what it supports and rejects the
//! rest ("clause TARGET is not allowed in PREDICT"). Adding a clause = a `Cl`
//! variant, a `Bag` field and one parser line below.

use super::prep::{steps, tune};
use super::shared::*;
use crate::ast::*;
use crate::lexer::Token as T;
use crate::ml::*;
use crate::parser::common::*;
use crate::parser::expr::where_clause;
use crate::parser::values::*;
use chumsky::prelude::*;
use std::borrow::Cow;
use std::time::Duration;

#[derive(Clone)]
pub enum TsClause<'a> {
    Time(&'a str),
    Panel(Vec<&'a str>),
    Lags(Lags),
    Rolling(Lags),
    Calendar(bool),
    Seasonality(Seasonality),
    Difference(Difference),
    Horizon(u32),
}

#[derive(Clone)]
pub enum Cl<'a> {
    Using(Algorithm),
    Task(Task),
    Target(&'a str),
    Features(Features<'a>),
    From(Relation<'a>),
    Where(Expr<'a>),
    Weight(&'a str),
    Params(Vec<Prop<'a>>),
    Sugar(Prop<'a>),
    Emit(Vec<Emit<'a>>),
    Split(Split<'a>),
    Cv(u32),
    Early(u32),
    Rounds(u32),
    Tune(Tune<'a>),
    Pipeline(ObjectName<'a>),
    Steps(Vec<Step<'a>>),
    Ts(TsClause<'a>),
    Contamination(f64),
    Tag(Cow<'a, str>),
    Severity(Vec<(Cow<'a, str>, f64)>),
    Device(Device),
    Threads(u32),
    Deterministic,
    Metric(Metric),
    Metrics(Vec<Metric>),
    Seed(u64),
    Comment(Cow<'a, str>),
    Save(bool),
    Into(ObjectName<'a>),
    Keep(Keep<'a>),
    Alias(&'a str),
    Interval(Interval),
    Limit(u64),
    By(Vec<&'a str>),
    Top(u32),
    Method(&'a str),
    Values(Vec<&'a str>),
    Scenarios(u32, Option<ScenarioKind>),
    Scenario(ScenarioPreset, Vec<Prop<'a>>),
    Dampen,
    Backtest(u32),
    Future(Relation<'a>),
    Steps_(u32),
    Paths(u32),
    Every(Duration),
    Indicators(Vec<&'a str>),
    Ohlc(Option<Duration>),
    Start(Relation<'a>),
    MaxLag(u32),
}

fn ts_clause<'a, I: Inp<'a>>() -> impl Pr<'a, I, TsClause<'a>> {
    let lags = choice((kw("auto").to(Lags::Auto), u32_list().map(Lags::List)));
    let season = choice((
        kw("auto").to(Seasonality::Auto),
        kw("off").to(Seasonality::Off),
        pos_u32().map(Seasonality::Period),
    ));
    let diff = choice((kw("auto").to(Difference::Auto), pos_u32().map(Difference::Order)));
    choice((
        kw("time").ignore_then(kw("column").or_not()).ignore_then(ident()).map(TsClause::Time),
        kw("panel").ignore_then(just(T::By)).ignore_then(names()).map(TsClause::Panel),
        kw("lags").ignore_then(lags.clone()).map(TsClause::Lags),
        kw("rolling").ignore_then(kw("windows").or_not()).ignore_then(lags).map(TsClause::Rolling),
        kw("calendar").to(TsClause::Calendar(true)),
        kw("no").ignore_then(kw("calendar")).to(TsClause::Calendar(false)),
        kw("seasonality").ignore_then(season).map(TsClause::Seasonality),
        kw("difference").ignore_then(diff).map(TsClause::Difference),
        kw("horizon").ignore_then(pos_u32()).map(TsClause::Horizon),
    ))
}

fn emit_item<'a, I: Inp<'a>>() -> impl Pr<'a, I, Emit<'a>> {
    named("output column", EmitKind::from_name, EmitKind::NAMES)
        .then(just(T::As).ignore_then(ident()).or_not())
        .map(|(kind, alias)| Emit { kind, alias })
}

pub fn clause<'a, I: Inp<'a>>(
    expr: impl Pr<'a, I, Expr<'a>> + 'a,
    query: impl Pr<'a, I, Select<'a>> + 'a,
) -> impl Pr<'a, I, Cl<'a>> {
    let rel = relation(query);
    let metric = || named("metric", Metric::from_name, Metric::NAMES);
    let sugar = |kw_: &'static str, key: &'static str| {
        kw(kw_).ignore_then(pos_u32()).map(move |n| Cl::Sugar(Prop { key, value: PropValue::Num(n as f64) }))
    };

    let parts = vec![
        // ---- model definition
        kw("using").ignore_then(algorithm()).map(Cl::Using).boxed(),
        kw("task").ignore_then(named("task", Task::from_name, Task::NAMES)).map(Cl::Task).boxed(),
        choice((kw("target"), kw("label"))).ignore_then(ident()).map(Cl::Target).boxed(),
        kw("features").ignore_then(feature_spec()).map(Cl::Features).boxed(),
        kw("weight").ignore_then(ident()).map(Cl::Weight).boxed(),
        // `WITH (k = v)` = hyper-parameters, `WITH PROBABILITIES, DISTANCES` = extra output columns
        kw("with")
            .ignore_then(choice((
                kw("hyperparameters").or(kw("params")).or_not().ignore_then(props()).map(Cl::Params),
                comma_list(emit_item()).map(Cl::Emit),
            )))
            .boxed(),
        sugar("clusters", "k").boxed(),
        sugar("components", "components").boxed(),
        // ---- data in / out
        choice((just(T::From).ignored(), just(T::On).ignored(), kw("to")))
            .ignore_then(rel.clone())
            .map(Cl::From)
            .boxed(),
        where_clause(expr).map(Cl::Where).boxed(),
        just(T::Into).ignore_then(object_name()).map(Cl::Into).boxed(),
        just(T::As).ignore_then(ident()).map(Cl::Alias).boxed(),
        kw("keep")
            .ignore_then(choice((
                kw("all").to(Keep::All),
                kw("none").to(Keep::Only(Vec::new())),
                names().map(Keep::Only),
            )))
            .map(Cl::Keep)
            .boxed(),
        just(T::Limit).ignore_then(uint()).map(Cl::Limit).boxed(),
        // ---- training control
        kw("split")
            .ignore_then(choice((
                props().try_map(|p, span| split_from_props(p).map_err(|m| Rich::custom(span, m))),
                open_unit().map(|t| Split { test: t, ..Split::default() }),
            )))
            .map(Cl::Split)
            .boxed(),
        choice((kw("cv"), just(T::Cross).ignore_then(kw("validate"))))
            .ignore_then(pos_u32())
            .then_ignore(kw("folds").or_not())
            .map(Cl::Cv)
            .boxed(),
        kw("early")
            .ignore_then(kw("stopping"))
            .ignore_then(pos_u32())
            .then_ignore(kw("rounds").or_not())
            .map(Cl::Early)
            .boxed(),
        choice((kw("rounds"), kw("iterations"), kw("estimators"))).ignore_then(pos_u32()).map(Cl::Rounds).boxed(),
        kw("tune").ignore_then(tune()).map(Cl::Tune).boxed(),
        kw("pipeline").ignore_then(object_name()).map(Cl::Pipeline).boxed(),
        kw("preprocess").ignore_then(steps()).map(Cl::Steps).boxed(),
        ts_clause().map(Cl::Ts).boxed(),
        kw("metric").ignore_then(metric()).map(Cl::Metric).boxed(),
        kw("metrics").ignore_then(parens(comma_list(metric()))).map(Cl::Metrics).boxed(),
        kw("seed").ignore_then(uint()).map(Cl::Seed).boxed(),
        kw("comment").ignore_then(string()).map(Cl::Comment).boxed(),
        kw("save").then_ignore(kw("model").or_not()).to(Cl::Save(true)).boxed(),
        kw("no").ignore_then(kw("save")).to(Cl::Save(false)).boxed(),
        kw("device")
            .ignore_then(choice((kw("cpu").to(Device::Cpu), kw("gpu").to(Device::Gpu))))
            .map(Cl::Device)
            .boxed(),
        kw("threads").ignore_then(pos_u32()).map(Cl::Threads).boxed(),
        kw("deterministic").to(Cl::Deterministic).boxed(),
        // ---- anomaly output
        kw("contamination").ignore_then(contamination()).map(Cl::Contamination).boxed(),
        kw("tag").ignore_then(string()).map(Cl::Tag).boxed(),
        kw("severity")
            .ignore_then(parens(comma_list(string().then_ignore(just(T::Ge)).then(number()))))
            .map(Cl::Severity)
            .boxed(),
        // ---- apply / evaluate / explain
        choice((kw("interval"), kw("level")))
            .ignore_then(open_unit())
            .then(
                kw("method")
                    .ignore_then(named("interval method", IntervalMethod::from_name, IntervalMethod::NAMES))
                    .or_not(),
            )
            .map(|(level, m)| Cl::Interval(Interval { level, method: m.unwrap_or(IntervalMethod::Conformal) }))
            .boxed(),
        just(T::By).ignore_then(names()).map(Cl::By).boxed(),
        kw("top").ignore_then(pos_u32()).map(Cl::Top).boxed(),
        kw("method").ignore_then(ident()).map(Cl::Method).boxed(),
        // ---- time series / simulation
        choice((just(T::Values).ignored(), kw("value")))
            .ignore_then(choice((kw("columns"), kw("column"))).or_not())
            .ignore_then(names())
            .map(Cl::Values)
            .boxed(),
        kw("scenarios")
            .ignore_then(pos_u32())
            .then(named("scenario kind", ScenarioKind::from_name, ScenarioKind::NAMES).or_not())
            .map(|(n, k)| Cl::Scenarios(n, k))
            .boxed(),
        kw("scenario")
            .ignore_then(named("scenario", ScenarioPreset::from_name, ScenarioPreset::NAMES))
            .then(props().or_not())
            .map(|(p, props)| Cl::Scenario(p, props.unwrap_or_default()))
            .boxed(),
        kw("dampen").then_ignore(kw("trend").or_not()).to(Cl::Dampen).boxed(),
        kw("backtest").ignore_then(pos_u32()).then_ignore(kw("splits").or_not()).map(Cl::Backtest).boxed(),
        kw("future").ignore_then(rel.clone()).map(Cl::Future).boxed(),
        kw("steps").ignore_then(pos_u32()).map(Cl::Steps_).boxed(),
        kw("paths").ignore_then(pos_u32()).map(Cl::Paths).boxed(),
        kw("every").ignore_then(duration()).map(Cl::Every).boxed(),
        kw("indicators").ignore_then(names()).map(Cl::Indicators).boxed(),
        kw("ohlc").ignore_then(kw("every").ignore_then(duration()).or_not()).map(Cl::Ohlc).boxed(),
        kw("start").ignore_then(just(T::From).or_not()).ignore_then(rel).map(Cl::Start).boxed(),
        kw("max").ignore_then(kw("lag")).ignore_then(pos_u32()).map(Cl::MaxLag).boxed(),
    ];
    choice(parts)
}

// ------------------------------------------------------------------------ Bag
pub fn put<T>(slot: &mut Option<T>, v: T, what: &str) -> Result<(), String> {
    if slot.is_some() {
        Err(format!("duplicate {what} clause"))
    } else {
        *slot = Some(v);
        Ok(())
    }
}

/// All clauses of one statement, by kind. Builders `take()` what they support.
#[derive(Default)]
pub struct Bag<'a> {
    pub using: Option<Algorithm>,
    pub task: Option<Task>,
    pub target: Option<&'a str>,
    pub features: Option<Features<'a>>,
    pub from: Option<Relation<'a>>,
    pub filter: Option<Expr<'a>>,
    pub weight: Option<&'a str>,
    pub params: Vec<Prop<'a>>,
    pub emit: Vec<Emit<'a>>,
    pub split: Option<Split<'a>>,
    pub cv: Option<u32>,
    pub early: Option<u32>,
    pub rounds: Option<u32>,
    pub tune: Option<Tune<'a>>,
    pub pipeline: Option<ObjectName<'a>>,
    pub steps: Option<Vec<Step<'a>>>,
    pub ts: Vec<TsClause<'a>>,
    pub contamination: Option<f64>,
    pub tag: Option<Cow<'a, str>>,
    pub severity: Option<Vec<(Cow<'a, str>, f64)>>,
    pub device: Option<Device>,
    pub threads: Option<u32>,
    pub deterministic: bool,
    pub metric: Option<Metric>,
    pub metrics: Option<Vec<Metric>>,
    pub seed: Option<u64>,
    pub comment: Option<Cow<'a, str>>,
    pub save: Option<bool>,
    pub into: Option<ObjectName<'a>>,
    pub keep: Option<Keep<'a>>,
    pub alias: Option<&'a str>,
    pub interval: Option<Interval>,
    pub limit: Option<u64>,
    pub by: Option<Vec<&'a str>>,
    pub top: Option<u32>,
    pub method: Option<&'a str>,
    pub values: Option<Vec<&'a str>>,
    pub scenarios: Option<(u32, Option<ScenarioKind>)>,
    pub scenario: Option<(ScenarioPreset, Vec<Prop<'a>>)>,
    pub dampen: bool,
    pub backtest: Option<u32>,
    pub future: Option<Relation<'a>>,
    pub steps_n: Option<u32>,
    pub paths: Option<u32>,
    pub every: Option<Duration>,
    pub indicators: Option<Vec<&'a str>>,
    pub ohlc: Option<Option<Duration>>,
    pub start: Option<Relation<'a>>,
    pub max_lag: Option<u32>,
}

impl<'a> Bag<'a> {
    pub fn collect(clauses: Vec<Cl<'a>>) -> Result<Bag<'a>, String> {
        let mut b = Bag::default();
        for c in clauses {
            b.add(c)?;
        }
        Ok(b)
    }

    fn add(&mut self, c: Cl<'a>) -> Result<(), String> {
        match c {
            Cl::Using(v) => put(&mut self.using, v, "USING"),
            Cl::Task(v) => put(&mut self.task, v, "TASK"),
            Cl::Target(v) => put(&mut self.target, v, "TARGET"),
            Cl::Features(v) => put(&mut self.features, v, "FEATURES"),
            Cl::From(v) => put(&mut self.from, v, "FROM/ON"),
            Cl::Where(v) => put(&mut self.filter, v, "WHERE"),
            Cl::Weight(v) => put(&mut self.weight, v, "WEIGHT"),
            Cl::Params(v) => { self.params.extend(v); Ok(()) }
            Cl::Sugar(p) => { self.params.push(p); Ok(()) }
            Cl::Emit(v) => { self.emit.extend(v); Ok(()) }
            Cl::Split(v) => put(&mut self.split, v, "SPLIT"),
            Cl::Cv(v) => put(&mut self.cv, v, "CROSS VALIDATE"),
            Cl::Early(v) => put(&mut self.early, v, "EARLY STOPPING"),
            Cl::Rounds(v) => put(&mut self.rounds, v, "ROUNDS"),
            Cl::Tune(v) => put(&mut self.tune, v, "TUNE"),
            Cl::Pipeline(v) => put(&mut self.pipeline, v, "PIPELINE"),
            Cl::Steps(v) => put(&mut self.steps, v, "PREPROCESS"),
            Cl::Ts(v) => { self.ts.push(v); Ok(()) }
            Cl::Contamination(v) => put(&mut self.contamination, v, "CONTAMINATION"),
            Cl::Tag(v) => put(&mut self.tag, v, "TAG"),
            Cl::Severity(v) => put(&mut self.severity, v, "SEVERITY"),
            Cl::Device(v) => put(&mut self.device, v, "DEVICE"),
            Cl::Threads(v) => put(&mut self.threads, v, "THREADS"),
            Cl::Deterministic => { self.deterministic = true; Ok(()) }
            Cl::Metric(v) => put(&mut self.metric, v, "METRIC"),
            Cl::Metrics(v) => put(&mut self.metrics, v, "METRICS"),
            Cl::Seed(v) => put(&mut self.seed, v, "SEED"),
            Cl::Comment(v) => put(&mut self.comment, v, "COMMENT"),
            Cl::Save(v) => put(&mut self.save, v, "SAVE"),
            Cl::Into(v) => put(&mut self.into, v, "INTO"),
            Cl::Keep(v) => put(&mut self.keep, v, "KEEP"),
            Cl::Alias(v) => put(&mut self.alias, v, "AS"),
            Cl::Interval(v) => put(&mut self.interval, v, "INTERVAL"),
            Cl::Limit(v) => put(&mut self.limit, v, "LIMIT"),
            Cl::By(v) => put(&mut self.by, v, "BY"),
            Cl::Top(v) => put(&mut self.top, v, "TOP"),
            Cl::Method(v) => put(&mut self.method, v, "METHOD"),
            Cl::Values(v) => put(&mut self.values, v, "VALUES"),
            Cl::Scenarios(n, k) => put(&mut self.scenarios, (n, k), "SCENARIOS"),
            Cl::Scenario(p, props) => put(&mut self.scenario, (p, props), "SCENARIO"),
            Cl::Dampen => { self.dampen = true; Ok(()) }
            Cl::Backtest(v) => put(&mut self.backtest, v, "BACKTEST"),
            Cl::Future(v) => put(&mut self.future, v, "FUTURE"),
            Cl::Steps_(v) => put(&mut self.steps_n, v, "STEPS"),
            Cl::Paths(v) => put(&mut self.paths, v, "PATHS"),
            Cl::Every(v) => put(&mut self.every, v, "EVERY"),
            Cl::Indicators(v) => put(&mut self.indicators, v, "INDICATORS"),
            Cl::Ohlc(v) => put(&mut self.ohlc, v, "OHLC"),
            Cl::Start(v) => put(&mut self.start, v, "START"),
            Cl::MaxLag(v) => put(&mut self.max_lag, v, "MAX LAG"),
        }
    }

    /// Error if any clause is still set: the statement being built does not support it.
    pub fn reject(&self, stmt: &str) -> Result<(), String> {
        let mut bad: Vec<&str> = Vec::new();
        macro_rules! chk {
            ($($f:ident => $n:literal),* $(,)?) => { $( if self.$f.is_some() { bad.push($n); } )* };
        }
        chk!(using => "USING", task => "TASK", target => "TARGET", features => "FEATURES", from => "FROM/ON",
             filter => "WHERE", weight => "WEIGHT", split => "SPLIT", cv => "CROSS VALIDATE",
             early => "EARLY STOPPING", rounds => "ROUNDS", tune => "TUNE", pipeline => "PIPELINE",
             steps => "PREPROCESS", contamination => "CONTAMINATION", tag => "TAG", severity => "SEVERITY",
             device => "DEVICE", threads => "THREADS", metric => "METRIC", metrics => "METRICS",
             seed => "SEED", comment => "COMMENT", save => "SAVE", into => "INTO", keep => "KEEP",
             alias => "AS", interval => "INTERVAL", limit => "LIMIT", by => "BY", top => "TOP",
             method => "METHOD", values => "VALUES", scenarios => "SCENARIOS", scenario => "SCENARIO",
             backtest => "BACKTEST", future => "FUTURE", steps_n => "STEPS", paths => "PATHS",
             every => "EVERY", indicators => "INDICATORS", ohlc => "OHLC", start => "START",
             max_lag => "MAX LAG");
        if !self.params.is_empty() { bad.push("WITH (..)"); }
        if !self.emit.is_empty() { bad.push("WITH <output columns>"); }
        if !self.ts.is_empty() { bad.push("time-series clauses"); }
        if self.deterministic { bad.push("DETERMINISTIC"); }
        if self.dampen { bad.push("DAMPEN"); }
        if bad.is_empty() {
            Ok(())
        } else {
            Err(format!("{} not supported by {stmt}", bad.join(", ")))
        }
    }
}

