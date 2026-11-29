//! Batches (a horizontal slice of a relation) and name-resolution scopes.

use crate::bail;
use crate::error::Result;
use std::sync::Arc;
use wyvern_storage::{Column, DataType};

/// A group of equally long columns. `rows` is explicit so zero-column batches
/// (e.g. `SELECT count(*) FROM t`) still know their height.
#[derive(Clone, Debug)]
pub struct Batch {
    pub cols: Vec<Arc<Column>>,
    pub rows: usize,
}

pub type BatchStream = Box<dyn Iterator<Item = Result<Batch>>>;

impl Batch {
    pub fn new(cols: Vec<Arc<Column>>, rows: usize) -> Batch {
        Batch { cols, rows }
    }

    pub fn take(&self, idx: &[usize]) -> Batch {
        Batch { cols: self.cols.iter().map(|c| Arc::new(c.take(idx))).collect(), rows: idx.len() }
    }

    pub fn filter(&self, mask: &[bool]) -> Batch {
        let idx: Vec<usize> = mask.iter().enumerate().filter(|(_, m)| **m).map(|(i, _)| i).collect();
        self.take(&idx)
    }

    pub fn slice(&self, start: usize, len: usize) -> Batch {
        let len = len.min(self.rows.saturating_sub(start));
        Batch { cols: self.cols.iter().map(|c| Arc::new(c.slice(start, len))).collect(), rows: len }
    }

    /// Stacks batches vertically. `types` supplies the schema when `parts` is empty.
    pub fn concat(types: &[DataType], mut parts: Vec<Batch>) -> Batch {
        if parts.len() == 1 {
            return parts.pop().unwrap();
        }
        let rows = parts.iter().map(|b| b.rows).sum();
        let cols = types
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let refs: Vec<&Column> = parts.iter().map(|b| b.cols[i].as_ref()).collect();
                Arc::new(Column::concat(*t, &refs))
            })
            .collect();
        Batch { cols, rows }
    }
}

#[derive(Clone, Debug)]
pub struct ColInfo {
    pub qualifier: Option<String>,
    pub name: String,
    pub dtype: DataType,
    /// Hidden columns (the right copy of a `USING` column) are skipped by `*`.
    pub hidden: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Scope {
    pub cols: Vec<ColInfo>,
}

impl Scope {
    pub fn types(&self) -> Vec<DataType> {
        self.cols.iter().map(|c| c.dtype).collect()
    }

    pub fn with_qualifier(&self, q: &str) -> Scope {
        Scope {
            cols: self
                .cols
                .iter()
                .map(|c| ColInfo { qualifier: Some(q.to_string()), ..c.clone() })
                .collect(),
        }
    }

    pub fn concat(&self, other: &Scope) -> Scope {
        let mut cols = self.cols.clone();
        cols.extend(other.cols.iter().cloned());
        Scope { cols }
    }

    /// Case-insensitive lookup; errors on unknown or ambiguous references.
    pub fn resolve(&self, table: Option<&str>, name: &str) -> Result<usize> {
        let mut hits = self.cols.iter().enumerate().filter(|(_, c)| {
            c.name.eq_ignore_ascii_case(name)
                && table.map_or(true, |t| c.qualifier.as_deref().is_some_and(|q| q.eq_ignore_ascii_case(t)))
        });
        let first = hits.next();
        let rest: Vec<_> = hits.collect();
        match first {
            None => match table {
                Some(t) => bail!("column `{t}.{name}` not found"),
                None => bail!("column `{name}` not found"),
            },
            Some((i, _)) if rest.is_empty() => Ok(i),
            Some((i, c)) => {
                // `USING` joins leave a hidden twin; prefer the visible one.
                let visible: Vec<usize> =
                    std::iter::once((i, c)).chain(rest).filter(|(_, c)| !c.hidden).map(|(i, _)| i).collect();
                match visible.as_slice() {
                    [one] => Ok(*one),
                    [] => Ok(i),
                    _ => bail!("column reference `{name}` is ambiguous; qualify it with a table name"),
                }
            }
        }
    }
}

