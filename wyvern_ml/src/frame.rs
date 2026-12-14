use crate::error::*;
use std::sync::Arc;
use wyvern_storage::{Column, ColumnData};

/// Named columns, cheap to clone (columns are `Arc`s). Same shape as the engine's `ResultSet`.
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub names: Vec<String>,
    pub columns: Vec<Arc<Column>>,
    pub rows: usize,
}

impl Frame {
    pub fn new(names: Vec<String>, columns: Vec<Arc<Column>>) -> Frame {
        let rows = columns.first().map_or(0, |c| c.len());
        Frame { names, columns, rows }
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n.eq_ignore_ascii_case(name))
    }

    pub fn col(&self, name: &str) -> Result<&Arc<Column>> {
        self.index_of(name).map(|i| &self.columns[i]).ok_or_else(|| {
            MlError::Invalid(format!("column `{name}` not found (available: {})", self.names.join(", ")))
        })
    }

    /// Adds a column, replacing an existing one with the same name.
    pub fn set(&mut self, name: impl Into<String>, col: Column) {
        let name = name.into();
        match self.index_of(&name) {
            Some(i) => self.columns[i] = Arc::new(col),
            None => {
                self.names.push(name);
                self.columns.push(Arc::new(col));
            }
        }
        if self.columns.len() == 1 {
            self.rows = self.columns[0].len();
        }
    }

    pub fn head(&self, n: usize) -> Frame {
        if n >= self.rows {
            return self.clone();
        }
        Frame {
            names: self.names.clone(),
            columns: self.columns.iter().map(|c| Arc::new(c.slice(0, n))).collect(),
            rows: n,
        }
    }

    pub fn take(&self, idx: &[usize]) -> Frame {
        Frame {
            names: self.names.clone(),
            columns: self.columns.iter().map(|c| Arc::new(c.take(idx))).collect(),
            rows: idx.len(),
        }
    }

    pub fn select(&self, names: &[&str]) -> Result<Frame> {
        let mut cols = Vec::with_capacity(names.len());
        let mut out = Vec::with_capacity(names.len());
        for n in names {
            let i = self.index_of(n).ok_or_else(|| MlError::Invalid(format!("column `{n}` not found")))?;
            out.push(self.names[i].clone());
            cols.push(self.columns[i].clone());
        }
        Ok(Frame::new(out, cols))
    }

    /// Text-only frame (SHOW / DESCRIBE output).
    pub fn text_table(names: &[&str], rows: Vec<Vec<String>>) -> Frame {
        let mut cols: Vec<Vec<String>> = vec![Vec::with_capacity(rows.len()); names.len()];
        for r in rows {
            for (c, v) in cols.iter_mut().zip(r) {
                c.push(v);
            }
        }
        let n = cols.first().map_or(0, |c| c.len());
        Frame {
            names: names.iter().map(|s| s.to_string()).collect(),
            columns: cols.into_iter().map(|c| Arc::new(Column::from_strings(c))).collect(),
            rows: n,
        }
    }
}

pub fn floats(v: Vec<f64>) -> Column {
    Column::from_floats(v)
}
pub fn ints(v: Vec<i64>) -> Column {
    Column::from_ints(v)
}
pub fn texts(v: Vec<String>) -> Column {
    Column::from_strings(v)
}
/// Text column with NULLs.
pub fn opt_text(v: Vec<Option<String>>) -> Column {
    let nulls: Vec<bool> = v.iter().map(Option::is_none).collect();
    let data = v.into_iter().map(Option::unwrap_or_default).collect();
    Column::from_parts(ColumnData::Text(data), Some(nulls))
}


