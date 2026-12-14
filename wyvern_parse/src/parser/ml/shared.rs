//! Small reusable parsers and the typed option extractor used by the ML grammar.

use crate::ast::*;
use crate::lexer::Token as T;
use crate::ml::algo::closest;
use crate::ml::*;
use crate::parser::common::*;
use crate::parser::values::*;
use chumsky::prelude::*;

/// A soft keyword looked up in a name table, with a precise error:
/// "unknown metric `aucc` (did you mean `auc`?); expected one of: ..."
pub fn named<'a, I: Inp<'a>, E: 'a>(
    what: &'static str,
    f: fn(&str) -> Option<E>,
    names: &'static [&'static str],
) -> impl Pr<'a, I, E> {
    select! { T::Ident(s) => s }.try_map(move |s, span| {
        f(s).ok_or_else(|| {
            let hint = closest(s, names).map(|c| format!(" (did you mean `{c}`?)")).unwrap_or_default();
            Rich::custom(span, format!("unknown {what} `{s}`{hint}; expected one of: {}", names.join(", ")))
        })
    })
}

/// `USING <algorithm>`'s argument, resolved through the registry.
pub fn algorithm<'a, I: Inp<'a>>() -> impl Pr<'a, I, Algorithm> {
    ident().try_map(|name, span| {
        Algorithm::from_name(name).ok_or_else(|| {
            let all: Vec<&'static str> = Algorithm::names_in(None).collect();
            let hint = closest(name, &all).map(|c| format!(" (did you mean `{c}`?)")).unwrap_or_default();
            Rich::custom(span, format!("unknown algorithm `{name}`{hint}; available: {}", all.join(", ")))
        })
    })
}

/// `0 < x < 1`
pub fn open_unit<'a, I: Inp<'a>>() -> impl Pr<'a, I, f64> {
    number().try_map(|v, span| {
        if v > 0.0 && v < 1.0 { Ok(v) } else { Err(Rich::custom(span, "expected a value strictly between 0 and 1")) }
    })
}

/// `0 < x <= 0.5`
pub fn contamination<'a, I: Inp<'a>>() -> impl Pr<'a, I, f64> {
    number().try_map(|v, span| {
        if v > 0.0 && v <= 0.5 { Ok(v) } else { Err(Rich::custom(span, "contamination must be in (0, 0.5]")) }
    })
}

/// `(1, 7, 30)`
pub fn u32_list<'a, I: Inp<'a>>() -> impl Pr<'a, I, Vec<u32>> {
    parens(comma_list(pos_u32()))
}

/// `(a, b, c)` or `a, b, c`
pub fn names<'a, I: Inp<'a>>() -> impl Pr<'a, I, Vec<&'a str>> {
    choice((parens(comma_list(ident())), comma_list(ident())))
}

/// `table` | `(SELECT ...)`
pub fn relation<'a, I: Inp<'a>>(query: impl Pr<'a, I, Select<'a>> + 'a) -> impl Pr<'a, I, Relation<'a>> {
    choice((
        parens(query).map(|q| Relation::Query(Box::new(q))),
        object_name().map(Relation::Table),
    ))
}

/// `*` [EXCLUDE (a, b)] | a, b, c | (a, b, c)
pub fn feature_spec<'a, I: Inp<'a>>() -> impl Pr<'a, I, Features<'a>> {
    choice((
        just(T::Star)
            .ignore_then(kw("exclude").ignore_then(names()).or_not())
            .map(|ex| Features::All { exclude: ex.unwrap_or_default() }),
        names().map(Features::Columns),
    ))
}

// ------------------------------------------------------------------ typed options
/// Typed access to a `key = value` list. Every accessor removes its key; `finish`
/// then reports whatever is left as an unknown option, with a spelling hint.
pub struct Opts<'a> {
    items: Vec<Prop<'a>>,
}

impl<'a> Opts<'a> {
    pub fn new(items: Vec<Prop<'a>>) -> Self { Opts { items } }

    pub fn take(&mut self, key: &str) -> Option<PropValue<'a>> {
        let i = self.items.iter().position(|p| p.key.eq_ignore_ascii_case(key))?;
        Some(self.items.swap_remove(i).value)
    }

    pub fn num(&mut self, key: &str) -> Result<Option<f64>, String> {
        match self.take(key) {
            None => Ok(None),
            Some(PropValue::Num(n)) => Ok(Some(n)),
            Some(_) => Err(format!("`{key}` expects a number")),
        }
    }

    pub fn uint(&mut self, key: &str) -> Result<Option<u64>, String> {
        match self.num(key)? {
            None => Ok(None),
            Some(n) if n >= 0.0 && n.fract() == 0.0 => Ok(Some(n as u64)),
            Some(_) => Err(format!("`{key}` expects a whole number >= 0")),
        }
    }

    #[allow(dead_code)]
    pub fn boolean(&mut self, key: &str) -> Result<Option<bool>, String> {
        match self.take(key) {
            None => Ok(None),
            Some(PropValue::Bool(b)) => Ok(Some(b)),
            Some(_) => Err(format!("`{key}` expects true or false")),
        }
    }

    pub fn word(&mut self, key: &str) -> Result<Option<&'a str>, String> {
        match self.take(key) {
            None => Ok(None),
            Some(PropValue::Word(w)) => Ok(Some(w)),
            Some(PropValue::Str(std::borrow::Cow::Borrowed(s))) => Ok(Some(s)),
            Some(_) => Err(format!("`{key}` expects a plain word")),
        }
    }

    pub fn finish(self, ctx: &str, known: &[&str]) -> Result<(), String> {
        match self.items.first() {
            None => Ok(()),
            Some(p) => Err(match closest(p.key, known) {
                Some(s) => format!("unknown {ctx} option `{}` (did you mean `{s}`?)", p.key),
                None => format!("unknown {ctx} option `{}`; expected one of: {}", p.key, known.join(", ")),
            }),
        }
    }
}

/// `SPLIT (test = 0.2, validation = 0.1, strategy = stratified, group = customer, seed = 1)`
pub fn split_from_props(props: Vec<Prop<'_>>) -> Result<Split<'_>, String> {
    const KNOWN: &[&str] = &["test", "validation", "strategy", "group", "seed"];
    let mut o = Opts::new(props);
    let mut s = Split::default();
    if let Some(v) = o.num("test")? { s.test = v; }
    if let Some(v) = o.num("validation")? { s.validation = v; }
    if let Some(w) = o.word("strategy")? {
        s.strategy = SplitStrategy::from_name(w).ok_or_else(|| {
            format!("unknown split strategy `{w}`; expected one of: {}", SplitStrategy::NAMES.join(", "))
        })?;
    }
    s.group_by = o.word("group")?;
    s.seed = o.uint("seed")?;
    o.finish("SPLIT", KNOWN)?;
    if !(0.0..1.0).contains(&s.test) || !(0.0..1.0).contains(&s.validation) || s.test + s.validation >= 1.0 {
        return Err("SPLIT fractions must satisfy 0 <= test, validation and test + validation < 1".into());
    }
    if s.strategy == SplitStrategy::Group && s.group_by.is_none() {
        return Err("strategy = group needs `group = <column>`".into());
    }
    Ok(s)
}

