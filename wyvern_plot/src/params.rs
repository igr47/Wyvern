//! CONTROLS support: the values of sliders / dropdowns / checkboxes / buttons and the
//! substitution of those values into the query text.
//!
//! Flow (realtime only):
//! `CONTROLS (...)` -> `ControlSpec`s in the `ViewSpec` -> the window draws widgets ->
//! a change is sent to the polling thread -> `Params` are updated (validated against the
//! spec) -> the next poll calls `DataProvider::fetch_with(&params)` immediately, and the
//! provider re-runs its query with `params.substitute(sql)`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CtlKind {
    Slider,
    Dropdown,
    Checkbox,
    Button,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ParamValue {
    Num(f64),
    Bool(bool),
    Str(String),
}

impl ParamValue {
    pub fn as_f64(&self) -> f64 {
        match self {
            ParamValue::Num(n) => *n,
            ParamValue::Bool(b) => *b as u8 as f64,
            ParamValue::Str(s) => s.parse().unwrap_or(f64::NAN),
        }
    }
    pub fn as_bool(&self) -> bool {
        match self {
            ParamValue::Num(n) => *n != 0.0,
            ParamValue::Bool(b) => *b,
            ParamValue::Str(s) => matches!(s.as_str(), "true" | "1" | "on" | "yes"),
        }
    }
    pub fn as_text(&self) -> String {
        match self {
            ParamValue::Num(n) => fmt_f64(*n),
            ParamValue::Bool(b) => b.to_string(),
            ParamValue::Str(s) => s.clone(),
        }
    }
    /// SQL literal: numbers / booleans bare, text single-quoted with `'` doubled.
    pub fn sql_literal(&self) -> String {
        match self {
            ParamValue::Str(s) => format!("'{}'", s.replace('\'', "''")),
            other => other.as_text(),
        }
    }
}

fn fmt_f64(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// One widget of `CONTROLS (...)`. Crosses the process boundary inside `ViewSpec`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ControlSpec {
    pub kind: CtlKind,
    pub name: String,
    pub label: String,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub default: ParamValue,
    pub options: Vec<String>,
}

/// Current control values, by control name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Params(BTreeMap<String, ParamValue>);

impl Params {
    pub fn new() -> Params {
        Params::default()
    }

    pub fn from_controls(c: &[ControlSpec]) -> Params {
        let mut p = Params::default();
        for s in c {
            p.0.insert(
                s.name.clone(),
                match s.kind {
                    CtlKind::Button => ParamValue::Num(0.0), // press counter
                    _ => s.default.clone(),
                },
            );
        }
        p
    }

    pub fn set(&mut self, name: &str, v: ParamValue) {
        self.0.insert(name.to_string(), v);
    }
    pub fn get(&self, name: &str) -> Option<&ParamValue> {
        self.0.get(name)
    }
    pub fn f64(&self, name: &str) -> Option<f64> {
        self.get(name).map(|v| v.as_f64())
    }
    pub fn bool(&self, name: &str) -> Option<bool> {
        self.get(name).map(|v| v.as_bool())
    }
    pub fn text(&self, name: &str) -> Option<String> {
        self.get(name).map(|v| v.as_text())
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &ParamValue)> {
        self.0.iter()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Applies a UI change after validating it against the control's spec, so the
    /// query text can never receive a value the author did not allow (a dropdown only
    /// accepts one of its options, a slider is clamped and snapped to its step).
    /// Returns `true` when the value changed.
    pub fn apply(&mut self, controls: &[ControlSpec], name: &str, v: ParamValue, press: bool) -> bool {
        let Some(c) = controls.iter().find(|c| c.name == name) else { return false };
        let new = match c.kind {
            CtlKind::Slider => {
                let mut n = v.as_f64();
                if !n.is_finite() {
                    return false;
                }
                if c.step > 0.0 {
                    n = c.min + ((n - c.min) / c.step).round() * c.step;
                }
                ParamValue::Num(n.clamp(c.min, c.max))
            }
            CtlKind::Dropdown => {
                let s = v.as_text();
                if !c.options.contains(&s) {
                    return false;
                }
                ParamValue::Str(s)
            }
            CtlKind::Checkbox => ParamValue::Bool(v.as_bool()),
            CtlKind::Button => {
                if !press {
                    return false;
                }
                ParamValue::Num(self.f64(name).unwrap_or(0.0) + 1.0)
            }
        };
        let changed = self.0.get(name) != Some(&new);
        self.0.insert(name.to_string(), new);
        changed
    }

    /// Replaces `:name` and `$name` with the SQL literal of the control and `{name}`
    /// with its raw text (for column / table names: dropdown values are limited to the
    /// options the author listed). `::` casts, names that are not controls and anything
    /// inside single-quoted strings are left alone.
    pub fn substitute(&self, sql: &str) -> String {
        scan(sql, &mut |sigil, name| {
            let v = self.get(name)?;
            Some(if sigil == '{' { v.as_text() } else { v.sql_literal() })
        })
    }

    /// Makes a statement that contains placeholders parseable *before* any control value
    /// is known: `:name` / `$name` become `NULL`, `{name}` becomes `__param_name`. Use it
    /// for the first parse (which yields the `CONTROLS` specs); re-run the original text
    /// through `substitute` on every poll.
    pub fn neutralize(sql: &str) -> String {
        scan(sql, &mut |sigil, name| Some(if sigil == '{' { format!("__param_{name}") } else { "NULL".to_string() }))
    }
}

/// Walks `sql` (skipping quoted strings and `::` casts) and lets `on(sigil, name)` replace
/// each `:name`, `$name` or `{name}`; `None` keeps the original text.
fn scan(sql: &str, on: &mut dyn FnMut(char, &str) -> Option<String>) -> String {
    let b: Vec<char> = sql.chars().collect();
    let mut out = String::with_capacity(sql.len());
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let start = |c: Option<&char>| c.map_or(false, |n| n.is_ascii_alphabetic() || *n == '_');
    let (mut i, mut in_str) = (0, false);
    while i < b.len() {
        let c = b[i];
        if in_str {
            out.push(c);
            if c == '\'' {
                if b.get(i + 1) == Some(&'\'') {
                    out.push('\'');
                    i += 1;
                } else {
                    in_str = false;
                }
            }
            i += 1;
            continue;
        }
        let is_cast = c == ':' && (b.get(i + 1) == Some(&':') || (i > 0 && b[i - 1] == ':'));
        if c == '\'' {
            in_str = true;
            out.push(c);
            i += 1;
        } else if (c == ':' || c == '$') && start(b.get(i + 1)) && !is_cast {
            let mut j = i + 1;
            while j < b.len() && ident(b[j]) {
                j += 1;
            }
            let name: String = b[i + 1..j].iter().collect();
            match on(c, &name) {
                Some(r) => out.push_str(&r),
                None => out.extend(&b[i..j]),
            }
            i = j;
        } else if c == '{' && start(b.get(i + 1)) {
            let mut j = i + 1;
            while j < b.len() && ident(b[j]) {
                j += 1;
            }
            if b.get(j) == Some(&'}') {
                let name: String = b[i + 1..j].iter().collect();
                if let Some(r) = on('{', &name) {
                    out.push_str(&r);
                    i = j + 1;
                    continue;
                }
            }
            out.push(c);
            i += 1;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn controls() -> Vec<ControlSpec> {
        let mk = |kind, name: &str| ControlSpec { kind, name: name.into(), label: name.into(), min: 0.0, max: 10.0, step: 2.0, default: ParamValue::Num(4.0), options: vec![] };
        vec![
            mk(CtlKind::Slider, "n"),
            ControlSpec { options: vec!["bid".into(), "ask".into()], default: ParamValue::Str("bid".into()), ..mk(CtlKind::Dropdown, "side") },
            ControlSpec { default: ParamValue::Bool(false), ..mk(CtlKind::Checkbox, "on") },
            mk(CtlKind::Button, "go"),
        ]
    }

    #[test]
    fn defaults_and_validation() {
        let c = controls();
        let mut p = Params::from_controls(&c);
        assert_eq!(p.f64("n"), Some(4.0));
        assert!(p.apply(&c, "n", ParamValue::Num(7.1), false)); // snapped to step 2 -> 8
        assert_eq!(p.f64("n"), Some(8.0));
        p.apply(&c, "n", ParamValue::Num(99.0), false);
        assert_eq!(p.f64("n"), Some(10.0)); // clamped
        assert!(!p.apply(&c, "side", ParamValue::Str("x'; DROP TABLE t; --".into()), false)); // not an option
        assert_eq!(p.text("side").as_deref(), Some("bid"));
        assert!(p.apply(&c, "side", ParamValue::Str("ask".into()), false));
        assert!(!p.apply(&c, "nope", ParamValue::Num(1.0), false));
        assert!(p.apply(&c, "go", ParamValue::Num(0.0), true));
        assert!(p.apply(&c, "go", ParamValue::Num(0.0), true));
        assert_eq!(p.f64("go"), Some(2.0));
        assert!(!p.apply(&c, "go", ParamValue::Num(0.0), false)); // not a press
    }

    #[test]
    fn substitution() {
        let c = controls();
        let mut p = Params::from_controls(&c);
        p.apply(&c, "side", ParamValue::Str("ask".into()), false);
        p.apply(&c, "on", ParamValue::Bool(true), false);
        let sql = "SELECT {side}, t FROM q WHERE v > :n AND on = :on AND s = :side AND note = 'keep :n {side}' AND x::int > $n AND y = :missing";
        let out = p.substitute(sql);
        assert_eq!(
            out,
            "SELECT ask, t FROM q WHERE v > 4 AND on = true AND s = 'ask' AND note = 'keep :n {side}' AND x::int > 4 AND y = :missing"
        );
        let mut q = Params::new();
        q.set("s", ParamValue::Str("it's".into()));
        assert_eq!(q.substitute("a = :s"), "a = 'it''s'");
    }

    #[test]
    fn neutralize_makes_placeholders_parseable() {
        let out = Params::neutralize("SELECT {fn}(t) FROM q WHERE v > :n AND s = 'a :n' AND x::int > $n");
        assert_eq!(out, "SELECT __param_fn(t) FROM q WHERE v > NULL AND s = 'a :n' AND x::int > NULL");
    }
}

