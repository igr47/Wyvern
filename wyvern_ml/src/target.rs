//! Target handling: task inference, class labels, ground truth containers.

use crate::error::*;
use crate::mat::column_to_f64;
use crate::model::TaskKind;
use std::collections::{BTreeSet, HashMap, HashSet};
use wyvern_parse::ml::Task;
use wyvern_storage::{Column, ColumnData};

#[derive(Debug, Clone)]
pub enum Truth {
    Reg(Vec<f64>),
    Cls(Vec<usize>),
}

impl Truth {
    pub fn take(&self, idx: &[usize]) -> Truth {
        match self {
            Truth::Reg(v) => Truth::Reg(idx.iter().map(|&i| v[i]).collect()),
            Truth::Cls(v) => Truth::Cls(idx.iter().map(|&i| v[i]).collect()),
        }
    }
}

pub struct TargetData {
    pub task: TaskKind,
    /// sorted class labels as text (empty for regression)
    pub classes: Vec<String>,
    pub label_is_int: bool,
    pub truth: Truth,
}

/// Distinct integers up to which an INT target is treated as classification when no `TASK` is given.
const MAX_INT_CLASSES: usize = 20;

impl TargetData {
    pub fn from_column(col: &Column, hint: Option<Task>) -> Result<Self> {
        let is_reg = match hint {
            Some(Task::Regression | Task::Quantile) => true,
            Some(Task::Binary | Task::Multiclass | Task::Classification) => false,
            Some(Task::Ranking) => return unsupported("TASK ranking (needs query groups)"),
            Some(Task::Forecast) => return unsupported("TASK forecast (time-series features)"),
            None => match &col.data {
                ColumnData::Float(_) => true,
                ColumnData::Int(v) => v.iter().copied().collect::<HashSet<_>>().len() > MAX_INT_CLASSES,
                ColumnData::Bool(_) | ColumnData::Text(_) => false,
                _ => return invalid("target must be numeric, boolean or text"),
            },
        };
        if is_reg {
            return Ok(TargetData {
                task: TaskKind::Regression,
                classes: vec![],
                label_is_int: false,
                truth: Truth::Reg(column_to_f64(col)?),
            });
        }
        let classes: Vec<String> = match &col.data {
            ColumnData::Int(v) => v
                .iter()
                .enumerate()
                .filter(|(i, _)| !col.is_null(*i))
                .map(|(_, x)| *x)
                .collect::<BTreeSet<i64>>()
                .into_iter()
                .map(|x| x.to_string())
                .collect(),
            _ => (0..col.len())
                .filter(|&i| !col.is_null(i))
                .map(|i| col.get(i).to_string())
                .collect::<BTreeSet<String>>()
                .into_iter()
                .collect(),
        };
        if classes.len() < 2 {
            return invalid("classification needs at least 2 distinct target values");
        }
        if hint == Some(Task::Binary) && classes.len() != 2 {
            return invalid(format!("TASK binary but the target has {} classes", classes.len()));
        }
        let idx = encode_with_classes(col, &classes);
        Ok(TargetData {
            task: if classes.len() == 2 { TaskKind::Binary } else { TaskKind::Multiclass },
            label_is_int: matches!(col.data, ColumnData::Int(_)),
            truth: Truth::Cls(idx.into_iter().map(|c| c.unwrap_or(0)).collect()),
            classes,
        })
    }

    pub fn lgbm_labels(&self, idx: &[usize]) -> Vec<f32> {
        match &self.truth {
            Truth::Reg(v) => idx.iter().map(|&i| v[i] as f32).collect(),
            Truth::Cls(v) => idx.iter().map(|&i| v[i] as f32).collect(),
        }
    }
}

/// Class index per row; `None` for NULL or an unknown label.
pub fn encode_with_classes(col: &Column, classes: &[String]) -> Vec<Option<usize>> {
    let n = col.len();
    match &col.data {
        ColumnData::Int(v) => {
            let map: HashMap<i64, usize> = classes.iter().enumerate().filter_map(|(i, c)| c.parse().ok().map(|x| (x, i))).collect();
            (0..n).map(|i| if col.is_null(i) { None } else { map.get(&v[i]).copied() }).collect()
        }
        ColumnData::Text(v) => {
            let map: HashMap<&str, usize> = classes.iter().enumerate().map(|(i, c)| (c.as_str(), i)).collect();
            (0..n).map(|i| if col.is_null(i) { None } else { map.get(v[i].as_str()).copied() }).collect()
        }
        _ => {
            let map: HashMap<&str, usize> = classes.iter().enumerate().map(|(i, c)| (c.as_str(), i)).collect();
            (0..n).map(|i| if col.is_null(i) { None } else { map.get(col.get(i).to_string().as_str()).copied() }).collect()
        }
    }
}

