//! SHOW / DESCRIBE / SUMMARIZE.

use crate::bail;
use crate::error::{EngineError, Result};
use crate::result::{Output, ResultSet};
use crate::select::execute_select;
use crate::Engine;
use std::collections::HashSet;
use std::sync::Arc;
use wyvern_parse::ast::*;
use wyvern_storage::{Column, DataType, TableKind, Value};

fn make(names: &[&str], cols: Vec<Column>) -> ResultSet {
    let rows = cols.first().map_or(0, |c| c.len());
    ResultSet {
        names: names.iter().map(|n| n.to_string()).collect(),
        types: cols.iter().map(|c| c.dtype()).collect(),
        columns: cols.into_iter().map(Arc::new).collect(),
        rows,
    }
}

fn quantile(sorted: &[f64], p: f64) -> f64 {
    let pos = p * (sorted.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64)
}

impl Engine {
    pub(crate) fn show(&self, t: ShowTarget) -> Result<Output> {
        Ok(Output::Rows(match t {
            ShowTarget::Databases => ResultSet::text_column("database", self.storage.database_names()),
            ShowTarget::Tables => {
                let mut rows: Vec<(String, &str, i64)> = Vec::new();
                for t in self.session.temp.values() {
                    rows.push((t.name.clone(), "temporary", t.row_count() as i64));
                }
                if let Some(db) = self.storage.database(&self.session.current_db) {
                    for n in db.table_names() {
                        if let Some(t) = db.table(&n) {
                            let kind = if t.kind == TableKind::InMemory { "in-memory" } else { "persistent" };
                            rows.push((t.name.clone(), kind, t.row_count() as i64));
                        }
                    }
                }
                rows.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
                make(
                    &["name", "kind", "rows"],
                    vec![
                        Column::from_strings(rows.iter().map(|r| r.0.clone()).collect()),
                        Column::from_strings(rows.iter().map(|r| r.1.to_string()).collect()),
                        Column::from_ints(rows.iter().map(|r| r.2).collect()),
                    ],
                )
            }
        }))
    }

    pub(crate) fn describe(&self, name: &ObjectName) -> Result<Output> {
        let (_, t) = self.locate_required(name)?;
        let f = &t.schema.fields;
        let text = |v: Vec<String>| Column::from_strings(v);
        Ok(Output::Rows(make(
            &["column_name", "column_type", "nullable", "key", "default", "extra"],
            vec![
                text(f.iter().map(|x| x.name.clone()).collect()),
                text(f.iter().map(|x| x.dtype.to_string()).collect()),
                text(f.iter().map(|x| if x.nullable { "YES" } else { "NO" }.to_string()).collect()),
                text(f.iter().map(|x| if x.primary_key { "PRI" } else if x.unique { "UNI" } else { "" }.to_string()).collect()),
                Column::from_values(DataType::Text, f.iter().map(|x| x.default.as_ref().map_or(Value::Null, |d| Value::Text(d.to_string()))).collect())
                    .map_err(EngineError::msg)?,
                text(f.iter().map(|x| if x.auto_increment { "auto_increment" } else { "" }.to_string()).collect()),
            ],
        )))
    }

    /// One profile row per column: count, nulls, distinct, min/max, mean, std, quartiles.
    pub(crate) fn summarize(&self, rel: &Relation) -> Result<Output> {
        let ctx = self.ctx();
        let rs = match rel {
            Relation::Query(q) => execute_select(&ctx, q)?,
            Relation::Table(n) => {
                let q = Select {
                    distinct: false,
                    projection: vec![SelectItem::Wildcard { exclude: vec![] }],
                    from: Some(TableRef { factor: TableFactor::Table(*n), alias: None }),
                    joins: vec![],
                    filter: None,
                    group_by: None,
                    having: None,
                    order_by: vec![],
                    limit: None,
                    offset: None,
                };
                execute_select(&ctx, &q)?
            }
        };
        if rs.columns.is_empty() {
            bail!("nothing to summarize");
        }
        let ncol = rs.columns.len();
        let mut count = Vec::with_capacity(ncol);
        let mut nulls = Vec::with_capacity(ncol);
        let mut distinct = Vec::with_capacity(ncol);
        let (mut mins, mut maxs) = (Vec::new(), Vec::new());
        let mut stats: Vec<Vec<Value>> = vec![Vec::new(); 5];
        for c in &rs.columns {
            let mut seen = HashSet::new();
            let (mut mn, mut mx): (Option<Value>, Option<Value>) = (None, None);
            let mut nums: Vec<f64> = Vec::new();
            for i in 0..rs.rows {
                if c.is_null(i) {
                    continue;
                }
                let v = c.get(i);
                if let Some(x) = c.f64_at(i) {
                    nums.push(x);
                }
                if mn.as_ref().map_or(true, |m| v.total_cmp(m).is_lt()) {
                    mn = Some(v.clone());
                }
                if mx.as_ref().map_or(true, |m| v.total_cmp(m).is_gt()) {
                    mx = Some(v.clone());
                }
                seen.insert(v.key());
            }
            let nn = rs.rows - c.null_count();
            count.push(nn as i64);
            nulls.push(c.null_count() as i64);
            distinct.push(seen.len() as i64);
            mins.push(mn.map_or(Value::Null, |v| Value::Text(v.to_string())));
            maxs.push(mx.map_or(Value::Null, |v| Value::Text(v.to_string())));
            if nums.is_empty() || !c.dtype().is_numeric() {
                for s in stats.iter_mut() {
                    s.push(Value::Null);
                }
            } else {
                nums.sort_by(|a, b| a.total_cmp(b));
                let n = nums.len() as f64;
                let mean = nums.iter().sum::<f64>() / n;
                let std = if nums.len() > 1 {
                    Value::Float((nums.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / (n - 1.0)).sqrt())
                } else {
                    Value::Null
                };
                stats[0].push(Value::Float(mean));
                stats[1].push(std);
                stats[2].push(Value::Float(quantile(&nums, 0.25)));
                stats[3].push(Value::Float(quantile(&nums, 0.5)));
                stats[4].push(Value::Float(quantile(&nums, 0.75)));
            }
        }
        let fcol = |v: Vec<Value>| Column::from_values(DataType::Float, v).map_err(EngineError::msg);
        let tcol = |v: Vec<Value>| Column::from_values(DataType::Text, v).map_err(EngineError::msg);
        let mut stats = stats.into_iter();
        Ok(Output::Rows(make(
            &["column_name", "column_type", "count", "null_count", "distinct", "min", "max", "mean", "std", "q25", "q50", "q75"],
            vec![
                Column::from_strings(rs.names.clone()),
                Column::from_strings(rs.types.iter().map(|t| t.to_string()).collect()),
                Column::from_ints(count),
                Column::from_ints(nulls),
                Column::from_ints(distinct),
                tcol(mins)?,
                tcol(maxs)?,
                fcol(stats.next().unwrap())?,
                fcol(stats.next().unwrap())?,
                fcol(stats.next().unwrap())?,
                fcol(stats.next().unwrap())?,
                fcol(stats.next().unwrap())?,
            ],
        )))
    }
}

