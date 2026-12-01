//! INSERT / UPDATE / DELETE / LOAD.

use crate::batch::{Batch, ColInfo, Scope};
use crate::bail;
use crate::bind::{cast_to, Binder};
use crate::cast::{cast_column, cast_value};
use crate::ddl::lift;
use crate::error::{EngineError, Result};
use crate::eval::{eval, eval_const, BExpr};
use crate::io::CsvFile;
use crate::result::Output;
use crate::select::{execute_select, scan_preds};
use crate::{Engine, Loc};
use std::collections::HashSet;
use std::sync::Arc;
use wyvern_parse::ast::*;
use wyvern_storage::{Column, DataType, Field, Rewrite, Schema, StorageError, Table, TableKind, Value};

fn table_scope(t: &Table, qualifier: &str) -> Scope {
    Scope {
        cols: t
            .schema
            .fields
            .iter()
            .map(|f| ColInfo { qualifier: Some(qualifier.to_string()), name: f.name.clone(), dtype: f.dtype.canonical(), hidden: false })
            .collect(),
    }
}

/// PRIMARY KEY / UNIQUE enforcement: one scan over each constrained column.
fn verify_unique(t: &Table, only: Option<&[usize]>) -> Result<()> {
    let arc = Arc::new(t.clone());
    for (i, f) in t.schema.fields.iter().enumerate() {
        if !(f.unique || f.primary_key) || only.is_some_and(|o| !o.contains(&i)) {
            continue;
        }
        let mut seen: HashSet<wyvern_storage::Key> = HashSet::new();
        for b in arc.scan(vec![i], vec![]) {
            let b = b?;
            let c = &b.columns[0];
            for r in 0..b.rows {
                if c.is_null(r) {
                    continue;
                }
                let v = c.get(r);
                if !seen.insert(v.key()) {
                    bail!("duplicate value {v} violates the {} constraint on column `{}`", if f.primary_key { "PRIMARY KEY" } else { "UNIQUE" }, f.name);
                }
            }
        }
    }
    Ok(())
}

fn aborted() -> StorageError {
    StorageError::Invalid("aborted".into())
}

impl Engine {
    pub(crate) fn insert(&mut self, ins: &Insert) -> Result<Output> {
        let (loc, table) = self.locate_required(&ins.table)?;
        let ctx = self.ctx();
        let schema = &table.schema;
        let targets: Vec<usize> = if ins.columns.is_empty() {
            (0..schema.len()).collect()
        } else {
            let mut v = Vec::new();
            for c in &ins.columns {
                let Some(i) = schema.index_of(c) else { bail!("column `{c}` not found in table `{}`", table.name) };
                if v.contains(&i) {
                    bail!("column `{c}` listed twice");
                }
                v.push(i);
            }
            v
        };

        let (given, n): (Vec<Column>, usize) = match &ins.source {
            InsertSource::Values(rows) => {
                let mut cols: Vec<Column> =
                    targets.iter().map(|&i| Column::with_capacity(schema.fields[i].dtype, rows.len())).collect();
                let scope = Scope::default();
                let binder = Binder { ctx: &ctx, scope: &scope, repl: &[], src_map: None };
                for (r, row) in rows.iter().enumerate() {
                    if row.len() != targets.len() {
                        bail!("row {} has {} values but {} were expected", r + 1, row.len(), targets.len());
                    }
                    for (k, e) in row.iter().enumerate() {
                        let b = binder.bind(e)?;
                        let v = match b.e {
                            BExpr::Lit(v, _) => v,
                            other => eval_const(&other)?,
                        };
                        let v = cast_value(v, schema.fields[targets[k]].dtype)
                            .map_err(|e| EngineError::msg(format!("row {}, column `{}`: {e}", r + 1, schema.fields[targets[k]].name)))?;
                        cols[k].push(v).map_err(EngineError::msg)?;
                    }
                }
                (cols, rows.len())
            }
            InsertSource::Query(q) => {
                let rs = execute_select(&ctx, q)?;
                if rs.columns.len() != targets.len() {
                    bail!("query returns {} columns but {} were expected", rs.columns.len(), targets.len());
                }
                let cols = rs
                    .columns
                    .iter()
                    .zip(&targets)
                    .map(|(c, &i)| cast_column(c, schema.fields[i].dtype))
                    .collect::<Result<Vec<_>>>()?;
                (cols, rs.rows)
            }
        };

        let mut given: Vec<Option<Column>> = given.into_iter().map(Some).collect();
        let mut next = table.next_auto;
        let mut cols = Vec::with_capacity(schema.len());
        for (fi, f) in schema.fields.iter().enumerate() {
            let mut col = match targets.iter().position(|t| *t == fi) {
                Some(p) => given[p].take().unwrap(),
                None => Column::constant(f.dtype, &f.default.clone().unwrap_or(Value::Null), n).map_err(EngineError::msg)?,
            };
            if f.auto_increment {
                let mut filled = Column::with_capacity(DataType::Int, n);
                for i in 0..n {
                    match col.get(i) {
                        Value::Int(v) => {
                            next = next.max(v + 1);
                            filled.push(Value::Int(v)).map_err(EngineError::msg)?;
                        }
                        _ => {
                            filled.push(Value::Int(next)).map_err(EngineError::msg)?;
                            next += 1;
                        }
                    }
                }
                col = filled;
            }
            if !f.nullable && col.null_count() > 0 {
                bail!("NULL value in NOT NULL column `{}`", f.name);
            }
            cols.push(col);
        }
        let new_t = table.append(cols)?.with_next_auto(next);
        verify_unique(&new_t, None)?;
        self.put(&loc, new_t)?;
        Ok(Output::Done { message: format!("inserted {n} row(s)"), affected: n })
    }

    pub(crate) fn update(&mut self, u: &Update) -> Result<Output> {
        let (loc, table) = self.locate_required(&u.table)?;
        let ctx = self.ctx();
        let schema = table.schema.clone();
        let scope = table_scope(&table, u.table.name);
        let binder = Binder { ctx: &ctx, scope: &scope, repl: &[], src_map: None };
        let mut sets: Vec<(usize, BExpr)> = Vec::new();
        for (name, e) in &u.assignments {
            let Some(i) = schema.index_of(name) else { bail!("column `{name}` not found in table `{}`", table.name) };
            sets.push((i, cast_to(binder.bind(e)?, schema.fields[i].dtype)?.e));
        }
        let filter = match &u.filter {
            Some(f) => Some(cast_to(binder.bind(f)?, DataType::Bool)?.e),
            None => None,
        };
        let mut preds = Vec::new();
        if let Some(f) = &u.filter {
            scan_preds(f, &schema, &mut preds);
        }
        let all: Vec<usize> = (0..schema.len()).collect();
        let mut affected = 0usize;
        let new_t = lift(|err| {
            table.rewrite(|t, h| {
                let r = (|| -> Result<Rewrite> {
                    if !preds.iter().all(|p| h.may_match(p)) {
                        return Ok(Rewrite::Keep);
                    }
                    let cols = t.read_columns(h, &all)?;
                    let batch = Batch::new(cols.clone(), h.rows);
                    let mask = match &filter {
                        Some(f) => eval(f, &batch)?.truth_mask(),
                        None => vec![true; h.rows],
                    };
                    let cnt = mask.iter().filter(|x| **x).count();
                    if cnt == 0 {
                        return Ok(Rewrite::Keep);
                    }
                    affected += cnt;
                    let mut out: Vec<Column> = Vec::with_capacity(all.len());
                    for fi in 0..all.len() {
                        match sets.iter().find(|(i, _)| *i == fi) {
                            Some((_, e)) => {
                                let nv = eval(e, &batch)?;
                                let col = if cnt == h.rows {
                                    (*nv).clone()
                                } else {
                                    let mut c = Column::with_capacity(schema.fields[fi].dtype, h.rows);
                                    for i in 0..h.rows {
                                        c.push(if mask[i] { nv.get(i) } else { cols[fi].get(i) }).map_err(EngineError::msg)?;
                                    }
                                    c
                                };
                                if !schema.fields[fi].nullable && col.null_count() > 0 {
                                    bail!("NULL value in NOT NULL column `{}`", schema.fields[fi].name);
                                }
                                out.push(col);
                            }
                            None => out.push((*cols[fi]).clone()),
                        }
                    }
                    Ok(Rewrite::Replace(out))
                })();
                r.map_err(|e| {
                    *err = Some(e);
                    aborted()
                })
            })
        })?;
        let touched: Vec<usize> = sets.iter().map(|(i, _)| *i).collect();
        verify_unique(&new_t, Some(&touched))?;
        if affected > 0 {
            self.put(&loc, new_t)?;
        }
        Ok(Output::Done { message: format!("updated {affected} row(s)"), affected })
    }

    pub(crate) fn delete(&mut self, d: &Delete) -> Result<Output> {
        let (loc, table) = self.locate_required(&d.table)?;
        let ctx = self.ctx();
        let schema = table.schema.clone();
        let scope = table_scope(&table, d.table.name);
        let filter = match &d.filter {
            Some(f) => Some(cast_to(Binder { ctx: &ctx, scope: &scope, repl: &[], src_map: None }.bind(f)?, DataType::Bool)?.e),
            None => None,
        };
        let mut preds = Vec::new();
        if let Some(f) = &d.filter {
            scan_preds(f, &schema, &mut preds);
        }
        let all: Vec<usize> = (0..schema.len()).collect();
        let mut affected = 0usize;
        let new_t = lift(|err| {
            table.rewrite(|t, h| {
                let r = (|| -> Result<Rewrite> {
                    let Some(f) = &filter else {
                        affected += h.rows;
                        return Ok(Rewrite::Drop);
                    };
                    if !preds.iter().all(|p| h.may_match(p)) {
                        return Ok(Rewrite::Keep);
                    }
                    let cols = t.read_columns(h, &all)?;
                    let mask = eval(f, &Batch::new(cols.clone(), h.rows))?.truth_mask();
                    let cnt = mask.iter().filter(|x| **x).count();
                    affected += cnt;
                    if cnt == 0 {
                        Ok(Rewrite::Keep)
                    } else if cnt == h.rows {
                        Ok(Rewrite::Drop)
                    } else {
                        let keep: Vec<bool> = mask.iter().map(|m| !m).collect();
                        Ok(Rewrite::Replace(cols.iter().map(|c| c.filter(&keep)).collect()))
                    }
                })();
                r.map_err(|e| {
                    *err = Some(e);
                    aborted()
                })
            })
        })?;
        if affected > 0 {
            self.put(&loc, new_t)?;
        }
        Ok(Output::Done { message: format!("deleted {affected} row(s)"), affected })
    }

    pub(crate) fn load(&mut self, l: &Load) -> Result<Output> {
        let csv = CsvFile::open(&l.file)?;
        let (loc, mut table) = match self.locate(&l.table)? {
            Some((loc, t)) => (loc, (*t).clone()),
            None => {
                let db = l.table.schema.map(str::to_string).unwrap_or_else(|| self.session.current_db.clone());
                let Some(d) = self.storage.database(&db) else { bail!("database `{db}` not found") };
                let types = csv.infer_types()?;
                let schema = Schema::new(csv.names.iter().zip(&types).map(|(n, t)| Field::new(n.clone(), *t)).collect());
                (Loc::Db(d.name.clone()), d.new_table(l.table.name, TableKind::Persistent, schema))
            }
        };
        let types: Vec<DataType> = table.schema.fields.iter().map(|f| f.dtype).collect();
        if csv.names.len() != types.len() {
            bail!("file has {} columns but table `{}` has {}", csv.names.len(), table.name, types.len());
        }
        let mut rows = 0;
        for chunk in csv.chunks(types)? {
            let chunk = chunk?;
            for (f, c) in table.schema.fields.iter().zip(&chunk) {
                if !f.nullable && c.null_count() > 0 {
                    bail!("NULL value in NOT NULL column `{}`", f.name);
                }
            }
            rows += chunk[0].len();
            table = table.append(chunk)?;
        }
        verify_unique(&table, None)?;
        self.put(&loc, table)?;
        Ok(Output::Done { message: format!("loaded {rows} row(s)"), affected: rows })
    }
}

