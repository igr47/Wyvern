//! Reusable value parsers: numbers, durations, `key = value` option lists,
//! column references. Not plot-specific, so future commands (ML, export...) can
//! share them.

use super::common::*;
use crate::ast::*;
use crate::lexer::Token as T;
use chumsky::prelude::*;
use std::time::Duration;

/// A soft keyword that maps to an enum through its `from_name` table:
/// `soft_enum(PlotKind::from_name)`. Fails (without consuming) on unknown words,
/// so it is safe inside `or_not()` / `repeated()`.
pub fn soft_enum<'a, I: Inp<'a>, E: 'a>(f: fn(&str) -> Option<E>) -> impl Pr<'a, I, E> {
    select! { T::Ident(s) => f(s) }
        .filter(|o| o.is_some())
        .map(|o| o.expect("filtered"))
}

/// Any word-like token: identifiers, quoted identifiers and the few reserved
/// words that are also natural option values (`left`, `desc`, ...).
pub fn word<'a, I: Inp<'a>>() -> impl Pr<'a, I, &'a str> {
    select! {
        T::Ident(s) => s,
        T::QuotedIdent(s) => s,
        T::Left => "left", T::Right => "right",
        T::Asc => "asc", T::Desc => "desc",
        T::Full => "full", T::Cross => "cross",
        T::Group => "group", T::Order => "order",
        T::In => "in", T::On => "on", T::End => "end", T::Set => "set",
    }
}

/// `-1`, `+2.5`, `3`, `1e6`
pub fn number<'a, I: Inp<'a>>() -> impl Pr<'a, I, f64> {
    let sign = choice((just(T::Minus).to(-1.0), just(T::Plus).to(1.0)))
        .or_not()
        .map(|s| s.unwrap_or(1.0));
    let mag = select! { T::Int(s) => s, T::Float(s) => s }.try_map(|s, span| {
        s.parse::<f64>()
            .map_err(|e| Rich::custom(span, format!("invalid number `{s}`: {e}")))
    });
    sign.then(mag).map(|(s, m)| s * m)
}

/// Integer >= 1 that fits in `u32` (sizes, counts, fps ...).
pub fn pos_u32<'a, I: Inp<'a>>() -> impl Pr<'a, I, u32> {
    uint().try_map(|n, span| match u32::try_from(n) {
        Ok(v) if v > 0 => Ok(v),
        _ => Err(Rich::custom(span, "expected a whole number of at least 1")),
    })
}

/// `500 ms`, `1 s`, `0.5 sec`, `5 min`, `2 hours`, `1 day`
pub fn duration<'a, I: Inp<'a>>() -> impl Pr<'a, I, Duration> {
    let amount = select! { T::Int(s) => s, T::Float(s) => s };
    amount.then(ident()).try_map(|(n, unit), span| -> Result<Duration, Rich<'a, T<'a>>> {
        let v: f64 = n
            .parse()
            .map_err(|e| Rich::custom(span, format!("invalid number `{n}`: {e}")))?;
        let secs = match unit.to_ascii_lowercase().as_str() {
            "ms" | "msec" | "milli" | "millis" | "millisecond" | "milliseconds" => 1e-3,
            "s" | "sec" | "secs" | "second" | "seconds" => 1.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600.0,
            "d" | "day" | "days" => 86_400.0,
            _ => {
                return Err(Rich::custom(
                    span,
                    format!("unknown time unit `{unit}` (use ms, s, min, h or d)"),
                ))
            }
        };
        if v <= 0.0 {
            return Err(Rich::custom(span, "duration must be greater than zero"));
        }
        Duration::try_from_secs_f64(v * secs).map_err(|_| Rich::custom(span, "duration out of range"))
    })
}

/// `'text'`, `12`, `-0.5`, `true`, `null`, `dashed`, `[1, 2, 'a']`
pub fn prop_value<'a, I: Inp<'a>>() -> impl Pr<'a, I, PropValue<'a>> {
    recursive(|value| {
        let list = value
            .separated_by(just(T::Comma))
            .allow_trailing()
            .collect::<Vec<_>>()
            .delimited_by(just(T::LBracket), just(T::RBracket))
            .map(PropValue::List);
        choice((
            string().map(PropValue::Str),
            number().map(PropValue::Num),
            just(T::True).to(PropValue::Bool(true)),
            just(T::False).to(PropValue::Bool(false)),
            just(T::Null).to(PropValue::Null),
            list,
            word().map(PropValue::Word),
        ))
    })
}

/// `(key = value, key2 = value2)`
pub fn props<'a, I: Inp<'a>>() -> impl Pr<'a, I, Vec<Prop<'a>>> {
    let prop = word()
        .then_ignore(just(T::Equals))
        .then(prop_value())
        .map(|(key, value)| Prop { key, value });
    parens(prop.separated_by(just(T::Comma)).allow_trailing().collect::<Vec<_>>())
}

/// A column of the SELECT output: `close`, `"my col"`, or position `2` (1-based).
pub fn col_ref<'a, I: Inp<'a>>() -> impl Pr<'a, I, ColRef<'a>> {
    choice((ident().map(ColRef::Name), pos_u32().map(ColRef::Index)))
}

/// `a, b, c` or `(a, b, c)`
pub fn col_list<'a, I: Inp<'a>>() -> impl Pr<'a, I, Vec<ColRef<'a>>> {
    choice((parens(comma_list(col_ref())), comma_list(col_ref())))
}

