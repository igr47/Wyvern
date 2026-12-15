//! `Frame`: the plot crate's view of a query result. Columns stay `Arc<Column>`
//! (cheap to clone); numbers are extracted once per needed column.

use crate::error::{PlotError, Result};
use crate::util::parse_iso;
use std::sync::Arc;
use wyvern_parse::ast::ColRef;
use wyvern_storage::{Column, DataType, Value};

/// A column reference with owned data (the AST borrows the source text).
#[derive(Clone, Debug)]
pub enum Sel {
    Name(String),
    Index(u32),
}
impl From<&ColRef<'_>> for Sel {
    fn from(c: &ColRef<'_>) -> Self {
        match c {
            ColRef::Name(n) => Sel::Name((*n).to_string()),
            ColRef::Index(i) => Sel::Index(*i),
        }
    }
}

#[derive(Clone)]
pub struct Frame {
    pub names: Vec<String>,
    pub types: Vec<DataType>,
    pub cols: Vec<Arc<Column>>,
    pub rows: usize,
}

impl Frame {
    /// Same fields as `wyvern_engine::ResultSet`, so the engine just moves them in.
    pub fn new(names: Vec<String>, types: Vec<DataType>, cols: Vec<Arc<Column>>, rows: usize) -> Frame {
        Frame { names, types, cols, rows }
    }

    pub fn resolve(&self, s: &Sel) -> Result<usize> {
        match s {
            Sel::Index(i) => {
                let i = *i as usize;
                if (1..=self.names.len()).contains(&i) {
                    Ok(i - 1)
                } else {
                    Err(PlotError::Data(format!("column position {i} is out of range (1..={})", self.names.len())))
                }
            }
            Sel::Name(n) => self.names.iter().position(|c| c.eq_ignore_ascii_case(n)).ok_or_else(|| {
                PlotError::Data(format!("unknown column `{n}` (available: {})", self.names.join(", ")))
            }),
        }
    }

    pub fn is_time(&self, i: usize) -> bool {
        matches!(self.types[i], DataType::Date | DataType::DateTime)
    }
    pub fn is_numeric(&self, i: usize) -> bool {
        self.types[i].is_numeric()
    }

    /// NaN for NULL / non-numeric. Date and DateTime become epoch seconds.
    pub fn f64s(&self, i: usize) -> Vec<f64> {
        let (c, time) = (&self.cols[i], self.is_time(i));
        (0..self.rows).map(|r| value_f64(&c.get(r), time)).collect()
    }

    pub fn texts(&self, i: usize) -> Vec<String> {
        let c = &self.cols[i];
        (0..self.rows)
            .map(|r| match c.get(r) {
                Value::Null => String::new(),
                v => v.to_string(),
            })
            .collect()
    }
}

/// ADAPT: the only place that knows `Value`'s variants. If `Column` exposes typed
/// slices (e.g. `&[i64]` / `&[f64]`), read those in `Frame::f64s` instead: that is
/// zero-copy and skips the per-row `Value` construction.
fn value_f64(v: &Value, time: bool) -> f64 {
    match v {
        Value::Null => f64::NAN,
        Value::Int(i) => *i as f64,
        Value::Float(f) => *f,
        other => {
            let s = other.to_string();
            if time {
                parse_iso(&s).unwrap_or(f64::NAN)
            } else {
                match s.as_str() {
                    "true" => 1.0,
                    "false" => 0.0,
                    _ => s.parse().unwrap_or(f64::NAN),
                }
            }
        }
    }
}



