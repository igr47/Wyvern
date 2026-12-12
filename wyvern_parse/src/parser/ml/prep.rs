//! Preprocessing steps (`SCALE standard ON (a, b)`) and hyper-parameter search (`TUNE`).

use super::shared::*;
use crate::ast::*;
use crate::lexer::Token as T;
use crate::ml::*;
use crate::parser::common::*;
use crate::parser::values::*;
use chumsky::prelude::*;
use std::time::Duration;

/// `kind [method] [ON (cols)] [WITH (k = v, ..)]`
///   IMPUTE median ON (age)   SCALE standard   ENCODE onehot ON (region)
///   SAMPLE smote WITH (ratio = 1.0)   PRUNE mutual_info WITH (k = 20)
pub fn step<'a, I: Inp<'a>>() -> impl Pr<'a, I, Step<'a>> {
    let method = ident().filter(|s| !s.eq_ignore_ascii_case("with"));
    named("preprocessing step", StepKind::from_name, StepKind::NAMES)
        .then(method.or_not())
        .then(just(T::On).ignore_then(names()).or_not())
        .then(kw("with").ignore_then(props()).or_not())
        .map(|(((kind, method), cols), params)| Step {
            kind,
            method,
            columns: cols.unwrap_or_default(),
            params: params.unwrap_or_default(),
        })
}

/// `(step, step, ...)`
pub fn steps<'a, I: Inp<'a>>() -> impl Pr<'a, I, Vec<Step<'a>>> {
    parens(comma_list(step()))
}

/// `TUNE [grid|random|bayesian] [(trials = 20, folds = 3, metric = auc, jobs = 4, timeout = 300)]
///        [SPACE (num_leaves IN [15, 31, 63], learning_rate IN RANGE(0.01, 0.3) LOG)]`
/// Without `SPACE` the executor uses its built-in search space for the algorithm.
pub fn tune<'a, I: Inp<'a>>() -> impl Pr<'a, I, Tune<'a>> {
    let list = choice((
        prop_value()
            .separated_by(just(T::Comma))
            .allow_trailing()
            .at_least(1)
            .collect::<Vec<_>>()
            .delimited_by(just(T::LBracket), just(T::RBracket)),
        parens(comma_list(prop_value())),
    ))
    .map(Domain::Choices);

    let range = kw("range")
        .ignore_then(parens(number().then_ignore(just(T::Comma)).then(number())))
        .then(kw("log").or_not().map(|o| o.is_some()))
        .then(kw("step").ignore_then(number()).or_not())
        .try_map(|(((lo, hi), log), step), span| {
            if !(lo < hi) {
                return Err(Rich::custom(span, "RANGE(lo, hi) needs lo < hi"));
            }
            if log && lo <= 0.0 {
                return Err(Rich::custom(span, "a LOG range needs lo > 0"));
            }
            if matches!(step, Some(s) if s <= 0.0) {
                return Err(Rich::custom(span, "STEP must be > 0"));
            }
            Ok(Domain::Range { lo, hi, log, step })
        });

    let dim = word()
        .then_ignore(just(T::In))
        .then(choice((range, list)))
        .map(|(name, domain)| Dim { name, domain });
    let space = kw("space").ignore_then(parens(comma_list(dim)));

    named("tuning method", TuneMethod::from_name, TuneMethod::NAMES)
        .or_not()
        .then(props().or_not())
        .then(space.or_not())
        .try_map(|((method, opts), space), span| {
            build_tune(method, opts.unwrap_or_default(), space.unwrap_or_default())
                .map_err(|m| Rich::custom(span, m))
        })
}

fn build_tune<'a>(
    method: Option<TuneMethod>,
    props: Vec<Prop<'a>>,
    space: Vec<Dim<'a>>,
) -> Result<Tune<'a>, String> {
    const KNOWN: &[&str] = &["trials", "folds", "metric", "jobs", "timeout"];
    let mut o = Opts::new(props);
    let trials = o.uint("trials")?.unwrap_or(10);
    let folds = o.uint("folds")?.unwrap_or(3);
    let metric = match o.word("metric")? {
        None => None,
        Some(w) => Some(Metric::from_name(w).ok_or_else(|| {
            format!("unknown metric `{w}`; expected one of: {}", Metric::NAMES.join(", "))
        })?),
    };
    let jobs = o.uint("jobs")?.map(|j| j as u32);
    let timeout = match o.num("timeout")? {
        None => None,
        Some(s) => Some(
            Duration::try_from_secs_f64(s).map_err(|_| "timeout must be a number of seconds >= 0".to_string())?,
        ),
    };
    o.finish("TUNE", KNOWN)?;
    if trials == 0 || folds < 2 {
        return Err("TUNE needs trials >= 1 and folds >= 2".into());
    }
    // a grid over continuous ranges is meaningless: default to random search then
    let has_range = space.iter().any(|d| matches!(d.domain, Domain::Range { .. }));
    let method = method.unwrap_or(if has_range { TuneMethod::Random } else { TuneMethod::Grid });
    if method == TuneMethod::Grid && has_range && space.iter().any(|d| matches!(d.domain, Domain::Range { step: None, .. })) {
        return Err("grid search needs `STEP n` on every RANGE (or use `TUNE random`)".into());
    }
    Ok(Tune { method, trials: trials as u32, folds: folds as u32, metric, jobs, timeout, space })
}

