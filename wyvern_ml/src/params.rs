//! Owned, serialisable versions of the AST's borrowed option lists, plus typed getters.

use crate::error::*;
use serde::{Deserialize, Serialize};
use wyvern_parse::ast::{Prop, PropValue};
use wyvern_parse::ml::{Step, StepKind};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ParamValue {
    Num(f64),
    Bool(bool),
    Text(String),
}

impl ParamValue {
    pub fn from_prop(v: &PropValue<'_>) -> Self {
        match v {
            PropValue::Num(n) => ParamValue::Num(*n),
            PropValue::Bool(b) => ParamValue::Bool(*b),
            PropValue::Word(w) => ParamValue::Text(w.to_string()),
            PropValue::Str(s) => ParamValue::Text(s.to_string()),
            other => ParamValue::Text(format!("{other:?}")),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::json;
        match self {
            ParamValue::Num(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(*n as i64),
            ParamValue::Num(n) => json!(n),
            ParamValue::Bool(b) => json!(b),
            ParamValue::Text(t) => json!(t),
        }
    }

    pub fn display(&self) -> String {
        match self {
            ParamValue::Num(n) => n.to_string(),
            ParamValue::Bool(b) => b.to_string(),
            ParamValue::Text(t) => t.clone(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Params(pub Vec<(String, ParamValue)>);

impl Params {
    pub fn from_props(props: &[Prop<'_>]) -> Self {
        Params(props.iter().map(|p| (p.key.to_string(), ParamValue::from_prop(&p.value))).collect())
    }

    /// First match among `keys` (aliases such as `k` / `n_clusters`).
    fn find(&self, keys: &[&str]) -> Option<&ParamValue> {
        keys.iter().find_map(|k| self.0.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v))
    }

    pub fn opt_f64(&self, keys: &[&str]) -> Result<Option<f64>> {
        match self.find(keys) {
            None => Ok(None),
            Some(ParamValue::Num(n)) => Ok(Some(*n)),
            Some(_) => invalid(format!("`{}` expects a number", keys[0])),
        }
    }

    pub fn f64(&self, keys: &[&str], default: f64) -> Result<f64> {
        Ok(self.opt_f64(keys)?.unwrap_or(default))
    }

    pub fn usize(&self, keys: &[&str], default: usize) -> Result<usize> {
        match self.opt_f64(keys)? {
            None => Ok(default),
            Some(n) if n >= 0.0 && n.fract() == 0.0 => Ok(n as usize),
            Some(_) => invalid(format!("`{}` expects a whole number >= 0", keys[0])),
        }
    }

    pub fn bool(&self, keys: &[&str], default: bool) -> Result<bool> {
        match self.find(keys) {
            None => Ok(default),
            Some(ParamValue::Bool(b)) => Ok(*b),
            Some(_) => invalid(format!("`{}` expects true or false", keys[0])),
        }
    }

    pub fn text(&self, keys: &[&str]) -> Option<&str> {
        match self.find(keys) {
            Some(ParamValue::Text(t)) => Some(t),
            _ => None,
        }
    }
}

/// A preprocessing step detached from the source text, so pipelines can be stored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OwnedStep {
    pub kind: String,
    pub method: Option<String>,
    pub columns: Vec<String>,
    pub params: Params,
}

impl OwnedStep {
    pub fn from_ast(s: &Step<'_>) -> Self {
        OwnedStep {
            kind: s.kind.as_str().to_string(),
            method: s.method.map(str::to_string),
            columns: s.columns.iter().map(|c| c.to_string()).collect(),
            params: Params::from_props(&s.params),
        }
    }

    pub fn kind(&self) -> StepKind {
        StepKind::from_name(&self.kind).expect("kind written by from_ast")
    }

    pub fn describe(&self) -> String {
        let cols = if self.columns.is_empty() { String::new() } else { format!(" ON ({})", self.columns.join(", ")) };
        format!("{} {}{cols}", self.kind, self.method.as_deref().unwrap_or("(default)"))
    }
}

