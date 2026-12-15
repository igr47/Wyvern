//! SELECT planning and execution.
//!
//! FROM (scan / subquery / hash joins, streaming) → WHERE → [GROUP BY + aggregates]
//! → [window functions] → HAVING → projection → DISTINCT → ORDER BY → LIMIT.
//! Aggregates, group keys and window results are computed first and then
//! *replaced* inside later expressions (see `Binder::repl`).

use crate::agg::{AggKind, AggSpec, Aggregator, GroupTable};
use crate::batch::{Batch, BatchStream, ColInfo, Scope};
use crate::bail;
use crate::bind::{cast_to, Binder, Bound};
use crate::cast::cast_value;
use crate::ctx::Ctx;
use crate::error::{EngineError, Result};
use crate::eval::{btype, collect_cols, eval, eval_const, shift_cols, BExpr};
use crate::join::{hash_join, JoinSpec};
use crate::result::ResultSet;
use crate::window::{self, WinKind};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use wyvern_parse::ast::*;
use wyvern_storage::{CmpOp, Column, DataType, ScanPred, Schema, Value};

// ----------------------------------------------------------------- AST helpers
fn walk<'q>(e: &Expr<'q>, f: &mut dyn FnMut(&Expr<'q>) -> bool) {
    if !f(e) {
        return;
    }
    match e {
        Expr::Literal(_) | Expr::Column { .. } | Expr::Subquery(_) | Expr::Exists(_) => {}
        Expr::Unary { expr, .. } | Expr::IsNull { expr, .. } | Expr::Cast { expr, .. } | Expr::InSubquery { expr, .. } => {
            walk(expr, f)
        }
        Expr::Binary { left, right, .. } => {
            walk(left, f);
            walk(right, f);
        }
        Expr::InList { expr, list, .. } => {
            walk(expr, f);
            list.iter().for_each(|x| walk(x, f));
        }
        Expr::Between { expr, low, high, .. } => {
            walk(expr, f);
            walk(low, f);
            walk(high, f);
        }
        Expr::Like { expr, pattern, .. } => {
            walk(expr, f);
            walk(pattern, f);
        }
        Expr::Case { operand, branches, else_branch } => {
            if let Some(o) = operand {
                walk(o, f);
            }
            for (w, t) in branches {
                walk(w, f);
                walk(t, f);
            }
            if let Some(x) = else_branch {
                walk(x, f);
            }
        }
        Expr::Function(fc) => {
            fc.args.iter().for_each(|a| walk(a, f));
            if let Some(w) = &fc.over {
                w.partition_by.iter().for_each(|p| walk(p, f));
                w.order_by.iter().for_each(|o| walk(&o.expr, f));
            }
        }
    }
}

fn is_agg_call(e: &Expr) -> bool {
    matches!(e, Expr::Function(fc) if fc.over.is_none() && AggKind::is_aggregate(fc.name))
}

fn is_ml_call(e: &Expr) -> bool {
    matches!(e, Expr::Function(fc) if fc.over.is_none() && fc.name.eq_ignore_ascii_case(wyvern_ml::SCALAR_FN))
}

fn is_window_call(e: &Expr) -> bool {
    matches!(e, Expr::Function(fc) if fc.over.is_some())
}

fn contains(e: &Expr, pred: fn(&Expr) -> bool) -> bool {
    let mut found = false;
    walk(e, &mut |x| {
        if pred(x) {
            found = true;
        }
        !found
    });
    found
}

fn collect_calls<'q>(exprs: &[&Expr<'q>], pred: fn(&Expr) -> bool) -> Vec<Expr<'q>> {
    let mut out: Vec<Expr<'q>> = Vec::new();
    for e in exprs {
        walk(e, &mut |x| {
            if pred(x) {
                if !out.contains(x) {
                    out.push(x.clone());
                }
                false
            } else {
                true
            }
        });
    }
    out
}

fn op_symbol(op: BinaryOp) -> &'static str {
    use BinaryOp::*;
    match op {
        Add => "+", Sub => "-", Mul => "*", Div => "/", Mod => "%", Concat => "||",
        Eq => "=", Ne => "!=", Lt => "<", Le => "<=", Gt => ">", Ge => ">=", And => "AND", Or => "OR",
    }
}

/// `predict(model [, 'what'])` → (model name, output selector)
fn ml_call_args<'a>(fc: &'a FunctionCall<'_>) -> Result<(ObjectName<'a>, String)> {
    if fc.star || fc.distinct || fc.args.is_empty() || fc.args.len() > 2 {
        bail!("usage: predict(model [, 'confidence' | 'proba:<class>' | 'distance' | 'tag' | 'severity'])");
    }
    let model = match &fc.args[0] {
        Expr::Column { table, name } => ObjectName { schema: *table, name },
        Expr::Literal(Literal::Str(s)) => ObjectName { schema: None, name: s.as_ref() },
        _ => bail!("predict(): the first argument must be a model name"),
    };
    let what = match fc.args.get(1) {
        None => String::new(),
        Some(Expr::Literal(Literal::Str(s))) => s.to_string(),
        Some(_) => bail!("predict(): the second argument must be a string literal"),
    };
    Ok((model, what))
}

/// Header text for an unaliased projection item.
pub fn expr_name(e: &Expr) -> String {
    match e {
        Expr::Column { name, .. } => name.to_string(),
        Expr::Literal(l) => match l {
            Literal::Null => "NULL".into(),
            Literal::Bool(b) => b.to_string(),
            Literal::Int(i) => i.to_string(),
            Literal::Float(f) => f.to_string(),
            Literal::Str(s) => format!("'{s}'"),
        },
        Expr::Function(fc) => {
            let args = if fc.star { "*".to_string() } else { fc.args.iter().map(expr_name).collect::<Vec<_>>().join(", ") };
            format!("{}({}{args})", fc.name.to_lowercase(), if fc.distinct { "DISTINCT " } else { "" })
        }
        Expr::Binary { op, left, right } => format!("{} {} {}", expr_name(left), op_symbol(*op), expr_name(right)),
        Expr::Unary { op: UnaryOp::Neg, expr } => format!("-{}", expr_name(expr)),
        Expr::Unary { expr, .. } => format!("NOT {}", expr_name(expr)),
        Expr::Cast { expr, .. } => format!("CAST({})", expr_name(expr)),
        _ => "expr".into(),
    }
}

/// Column names a query touches, or `None` if it needs every column (`*`).
fn referenced_columns(ctx: &Ctx, q: &Select) -> Option<HashSet<String>> {
    fn add(ctx: &Ctx, names: &mut HashSet<String>, e: &Expr) {
        walk(e, &mut |x| {
            match x {
                Expr::Column { name, .. } => { names.insert(name.to_ascii_lowercase()); }
                Expr::Function(fc) if is_ml_call(x) => {
                    if let (Some(rt), Ok((m, _))) = (ctx.ml, ml_call_args(fc)) {
                        if let Ok(fs) = rt.model_features(&ctx.current_db(), &m) {
                            names.extend(fs.iter().map(|f| f.to_ascii_lowercase()));
                        }
                    }
                }
                _ => {}
            }
            true
        })
    }
    let mut names = HashSet::new();
    for it in &q.projection {
        match it {
            SelectItem::Wildcard { .. } => return None,
            SelectItem::Expr { expr, .. } => add(ctx, &mut names, expr),
        }
    }
    if let Some(f) = &q.filter { add(ctx, &mut names, f) }
    if let Some(GroupBy::Exprs(g)) = &q.group_by { g.iter().for_each(|e| add(ctx, &mut names, e)) }
    if let Some(h) = &q.having { add(ctx, &mut names, h) }
    q.order_by.iter().for_each(|o| add(ctx, &mut names, &o.expr));
    for j in &q.joins {
        match &j.constraint {
            Some(JoinConstraint::On(e)) => add(ctx, &mut names, e),
            Some(JoinConstraint::Using(cols)) => cols.iter().for_each(|c| {
                names.insert(c.to_ascii_lowercase());
            }),
            None => {}
        }
    }
    Some(names)
}

// ------------------------------------------------------------------- scanning
fn const_value(e: &Expr) -> Option<Value> {
    match e {
        Expr::Literal(Literal::Int(i)) => Some(Value::Int(*i)),
        Expr::Literal(Literal::Float(f)) => Some(Value::Float(*f)),
        Expr::Literal(Literal::Str(s)) => Some(Value::Text(s.to_string())),
        Expr::Literal(Literal::Bool(b)) => Some(Value::Bool(*b)),
        Expr::Unary { op: UnaryOp::Neg, expr } => match const_value(expr)? {
            Value::Int(i) => Some(Value::Int(-i)),
            Value::Float(f) => Some(Value::Float(-f)),
            _ => None,
        },
        _ => None,
    }
}

/// `col <op> literal` conjuncts of WHERE, for partition pruning (zone maps).
pub(crate) fn scan_preds(filter: &Expr, schema: &Schema, out: &mut Vec<ScanPred>) {
    let Expr::Binary { op, left, right } = filter else { return };
    if *op == BinaryOp::And {
        scan_preds(left, schema, out);
        scan_preds(right, schema, out);
        return;
    }
    let (col, lit, flip) = match (&**left, &**right) {
        (Expr::Column { name, .. }, r) => (*name, r, false),
        (l, Expr::Column { name, .. }) => (*name, l, true),
        _ => return,
    };
    let (Some(ci), Some(mut v)) = (schema.index_of(col), const_value(lit)) else { return };
    let cop = match (op, flip) {
        (BinaryOp::Eq, _) => CmpOp::Eq,
        (BinaryOp::Lt, false) | (BinaryOp::Gt, true) => CmpOp::Lt,
        (BinaryOp::Le, false) | (BinaryOp::Ge, true) => CmpOp::Le,
        (BinaryOp::Gt, false) | (BinaryOp::Lt, true) => CmpOp::Gt,
        (BinaryOp::Ge, false) | (BinaryOp::Le, true) => CmpOp::Ge,
        _ => return,
    };
    if let Value::Text(_) = v {
        let t = schema.fields[ci].dtype;
        if matches!(t.canonical(), DataType::Date | DataType::DateTime) {
            match cast_value(v, t) {
                Ok(c) => v = c,
                Err(_) => return,
            }
        }
    }
    out.push(ScanPred { col: ci, op: cop, value: v });
}

fn plan_table_ref(
    ctx: &Ctx,
    t: &TableRef,
    needed: Option<&HashSet<String>>,
    filter: Option<&Expr>,
) -> Result<(BatchStream, Scope)> {
    match &t.factor {
        TableFactor::Table(name) => {
            let table = ctx.resolve_table(name)?;
            let projection: Vec<usize> = table
                .schema
                .fields
                .iter()
                .enumerate()
                .filter(|(_, f)| needed.map_or(true, |n| n.contains(&f.name.to_ascii_lowercase())))
                .map(|(i, _)| i)
                .collect();
            let qual = t.alias.unwrap_or(name.name).to_string();
            let scope = Scope {
                cols: projection
                    .iter()
                    .map(|&i| ColInfo {
                        qualifier: Some(qual.clone()),
                        name: table.schema.fields[i].name.clone(),
                        dtype: table.schema.fields[i].dtype.canonical(),
                        hidden: false,
                    })
                    .collect(),
            };
            let mut preds = Vec::new();
            if let Some(f) = filter {
                scan_preds(f, &table.schema, &mut preds);
            }
            let scan = table.scan(projection, preds);
            let stream: BatchStream = Box::new(scan.map(|r| {
                r.map(|b| Batch::new(b.columns, b.rows)).map_err(EngineError::from)
            }));
            Ok((stream, scope))
        }
        TableFactor::Subquery(q) => {
            let rs = execute_select(ctx, q)?;
            let qual = t.alias.map(|a| a.to_string());
            let scope = Scope {
                cols: rs
                    .names
                    .iter()
                    .zip(&rs.types)
                    .map(|(n, ty)| ColInfo { qualifier: qual.clone(), name: n.clone(), dtype: *ty, hidden: false })
                    .collect(),
            };
            let batch = Batch::new(rs.columns, rs.rows);
            Ok((Box::new(std::iter::once(Ok(batch))), scope))
        }
    }
}

fn collect_all(stream: BatchStream, types: &[DataType]) -> Result<Batch> {
    let parts = stream.collect::<Result<Vec<_>>>()?;
    Ok(Batch::concat(types, parts))
}

fn split_and(e: BExpr, out: &mut Vec<BExpr>) {
    match e {
        BExpr::Binary { op: BinaryOp::And, l, r, .. } => {
            split_and(*l, out);
            split_and(*r, out);
        }
        other => out.push(other),
    }
}

/// Cast a key pair to a common physical type so hashing/equality line up.
fn unify_keys(l: BExpr, lt: DataType, r: BExpr, rt: DataType) -> Result<(BExpr, BExpr)> {
    if lt == rt {
        return Ok((l, r));
    }
    let to = if lt.is_numeric() && rt.is_numeric() {
        DataType::Float
    } else if matches!((lt, rt), (DataType::Date, DataType::DateTime) | (DataType::DateTime, DataType::Date)) {
        DataType::DateTime
    } else {
        bail!("cannot join {lt} with {rt}; add an explicit CAST");
    };
    let wrap = |e: BExpr, t: DataType| if t == to { e } else { BExpr::Cast { e: Box::new(e), to } };
    Ok((wrap(l, lt), wrap(r, rt)))
}

fn apply_join(
    ctx: &Ctx,
    left: BatchStream,
    lscope: Scope,
    right: Batch,
    mut rscope: Scope,
    j: &Join,
) -> Result<(BatchStream, Scope)> {
    let nl = lscope.cols.len();
    let ltypes = lscope.types();
    let rtypes = rscope.types();
    let combined = lscope.concat(&rscope);
    let (mut lkeys, mut rkeys, mut rest) = (Vec::new(), Vec::new(), Vec::new());

    match &j.constraint {
        Some(JoinConstraint::On(e)) => {
            let b = Binder { ctx, scope: &combined, repl: &[], src_map: None }.bind(e)?;
            let b = cast_to(b, DataType::Bool)?;
            let ctypes = combined.types();
            let mut conj = Vec::new();
            split_and(b.e, &mut conj);
            for c in conj {
                if let BExpr::Binary { op: BinaryOp::Eq, l, r, .. } = &c {
                    let (mut a, mut b2) = (Vec::new(), Vec::new());
                    collect_cols(l, &mut a);
                    collect_cols(r, &mut b2);
                    let left_only = |v: &Vec<usize>| !v.is_empty() && v.iter().all(|i| *i < nl);
                    let right_only = |v: &Vec<usize>| !v.is_empty() && v.iter().all(|i| *i >= nl);
                    let pair = if left_only(&a) && right_only(&b2) {
                        Some(((**l).clone(), shift_cols(r, nl)))
                    } else if left_only(&b2) && right_only(&a) {
                        Some(((**r).clone(), shift_cols(l, nl)))
                    } else {
                        None
                    };
                    if let Some((lk, rk)) = pair {
                        let (lt, rt) = (btype(&lk, &ltypes), btype(&rk, &rtypes));
                        let _ = &ctypes;
                        let (lk, rk) = unify_keys(lk, lt, rk, rt)?;
                        lkeys.push(lk);
                        rkeys.push(rk);
                        continue;
                    }
                }
                rest.push(c);
            }
        }
        Some(JoinConstraint::Using(cols)) => {
            for c in cols {
                let li = lscope.resolve(None, c)?;
                let ri = rscope.resolve(None, c)?;
                let (lk, rk) = unify_keys(BExpr::Col(li), ltypes[li], BExpr::Col(ri), rtypes[ri])?;
                lkeys.push(lk);
                rkeys.push(rk);
                rscope.cols[ri].hidden = true;
            }
        }
        None => {}
    }
    let residual = rest.into_iter().reduce(|a, b| BExpr::Binary {
        op: BinaryOp::And,
        l: Box::new(a),
        r: Box::new(b),
        ty: DataType::Bool,
    });
    let spec = JoinSpec { kind: j.kind, left_keys: lkeys, right_keys: rkeys, residual };
    let stream = hash_join(left, ltypes, right, rtypes, spec)?;
    Ok((stream, lscope.concat(&rscope)))
}

fn plan_from(ctx: &Ctx, q: &Select, from: &TableRef, needed: Option<&HashSet<String>>) -> Result<(BatchStream, Scope)> {
    let pushdown = if q.joins.is_empty() { q.filter.as_ref() } else { None };
    let (mut stream, mut scope) = plan_table_ref(ctx, from, needed, pushdown)?;
    for j in &q.joins {
        let (rs, rscope) = plan_table_ref(ctx, &j.table, needed, None)?;
        let rbatch = collect_all(rs, &rscope.types())?;
        (stream, scope) = apply_join(ctx, stream, scope, rbatch, rscope, j)?;
    }
    Ok((stream, scope))
}

fn filter_stream(input: BatchStream, pred: BExpr) -> BatchStream {
    Box::new(input.filter_map(move |r| match r {
        Err(e) => Some(Err(e)),
        Ok(b) => match eval(&pred, &b) {
            Err(e) => Some(Err(e)),
            Ok(c) => {
                let m = c.truth_mask();
                let nb = if m.iter().all(|x| *x) { b } else { b.filter(&m) };
                if nb.rows == 0 { None } else { Some(Ok(nb)) }
            }
        },
    }))
}

// ---------------------------------------------------------------- aggregation
pub fn build_agg_spec(b: &Binder, fc: &FunctionCall) -> Result<AggSpec> {
    let mut kind = AggKind::lookup(fc.name).ok_or_else(|| EngineError::msg(format!("unknown aggregate `{}`", fc.name)))?;
    if fc.star {
        if kind != AggKind::Count {
            bail!("`{}(*)` is not valid; only count(*) accepts *", fc.name);
        }
        return Ok(AggSpec { kind: AggKind::CountStar, distinct: false, args: vec![], ty: DataType::Int });
    }
    let n = kind.arity();
    let extra_ok = matches!(kind, AggKind::Quantile(_) | AggKind::StringAgg(_));
    let max = if extra_ok { n + 1 } else { n };
    let min = if matches!(kind, AggKind::Quantile(_)) { n + 1 } else { n };
    if fc.args.len() < min || fc.args.len() > max {
        bail!("`{}` takes {} argument(s), got {}", fc.name, if min == max { min.to_string() } else { format!("{min} or {max}") }, fc.args.len());
    }
    let mut args = Vec::new();
    for a in &fc.args[..n] {
        args.push(b.bind(a)?);
    }
    if let Some(extra) = fc.args.get(n) {
        let v = eval_const(&b.bind(extra)?.e)?;
        match (&mut kind, v) {
            (AggKind::Quantile(p), v) => match v.as_f64() {
                Some(x) if (0.0..=1.0).contains(&x) => *p = x,
                _ => bail!("quantile fraction must be a number between 0 and 1"),
            },
            (AggKind::StringAgg(s), Value::Text(t)) => *s = t,
            _ => bail!("invalid constant argument for `{}`", fc.name),
        }
    }
    let ty = kind.result_type(args.first().map(|a| a.ty))?;
    Ok(AggSpec { kind, distinct: fc.distinct, args: args.into_iter().map(|a| a.e).collect(), ty })
}

// -------------------------------------------------------------- main executor
enum SortTarget {
    Out(usize),
    Extra(usize),
}

pub fn execute_select<'q>(ctx: &Ctx, q: &Select<'q>) -> Result<ResultSet> {
    // ---- FROM / WHERE
    let needed = referenced_columns(ctx, q);
    let (mut stream, src_scope): (BatchStream, Scope) = match &q.from {
        None => (Box::new(std::iter::once(Ok(Batch::new(vec![], 1)))), Scope::default()),
        Some(f) => plan_from(ctx, q, f, needed.as_ref())?,
    };
    if let Some(f) = &q.filter {
        let b = Binder { ctx, scope: &src_scope, repl: &[], src_map: None }.bind(f)?;
        stream = filter_stream(stream, cast_to(b, DataType::Bool)?.e);
    }

    let proj_exprs: Vec<&Expr<'q>> = q
        .projection
        .iter()
        .filter_map(|i| match i {
            SelectItem::Expr { expr, .. } => Some(expr),
            _ => None,
        })
        .collect();
    let mut all_exprs: Vec<&Expr<'q>> = proj_exprs.clone();
    if let Some(h) = &q.having {
        all_exprs.push(h);
    }
    all_exprs.extend(q.order_by.iter().map(|o| &o.expr));

    let has_wildcard = q.projection.iter().any(|i| matches!(i, SelectItem::Wildcard { .. }));
    let is_agg = q.group_by.is_some() || q.having.is_some() || all_exprs.iter().any(|e| contains(e, is_agg_call));

    // ---- ML scalar calls: score once over the (filtered) source rows, append hidden columns
    let mut src_scope = src_scope;
    let mut ml_repl: Vec<(Expr<'q>, usize)> = Vec::new();
    let ml_calls = collect_calls(&all_exprs, is_ml_call);
    if !ml_calls.is_empty() {
        let rt = ctx.ml.ok_or_else(|| EngineError::msg("ML runtime is not available here"))?;
        let db = ctx.current_db();
        let mut batch = collect_all(stream, &src_scope.types())?;
        for call in &ml_calls {
            let Expr::Function(fc) = call else { unreachable!() };
            let (model, what) = ml_call_args(fc)?;
            let col: Arc<Column> = if batch.rows == 0 {
                Arc::new(Column::with_capacity(DataType::Float, 0)) // nothing to score
            } else {
                let frame = wyvern_ml::Frame {
                    names: src_scope.cols.iter().map(|c| c.name.clone()).collect(),
                    columns: batch.cols.clone(),
                    rows: batch.rows,
                };
                rt.predict_column(&db, &model, &frame, &what).map_err(|e| EngineError::msg(e.to_string()))?
            };
            src_scope.cols.push(ColInfo {
                qualifier: None,
                name: expr_name(call),
                dtype: col.dtype().canonical(),
                hidden: true, // `SELECT *` must not pick it up
            });
            batch.cols.push(col);
            ml_repl.push((call.clone(), src_scope.cols.len() - 1));
        }
        stream = Box::new(std::iter::once(Ok(batch)));
    }

    let mut scope = src_scope.clone();
    //let mut repl: Vec<(Expr<'q>, usize)> = Vec::new();
    let mut repl: Vec<(Expr<'q>, usize)> = if is_agg { Vec::new() } else { ml_repl.clone() };
    let mut agg_map: Option<HashMap<usize, usize>> = None;

    // ---- aggregation
    if is_agg {
        if has_wildcard {
            bail!("SELECT * cannot be combined with GROUP BY or aggregate functions");
        }
        let group_exprs: Vec<Expr<'q>> = match &q.group_by {
            None => vec![],
            Some(GroupBy::All) => proj_exprs
                .iter()
                .filter(|e| !contains(e, is_agg_call) && !contains(e, is_window_call))
                .map(|e| (*e).clone())
                .collect(),
            Some(GroupBy::Exprs(list)) => list
                .iter()
                .map(|g| {
                    if let Expr::Literal(Literal::Int(n)) = g {
                        return match proj_exprs.get((*n as usize).wrapping_sub(1)) {
                            Some(e) => Ok((*e).clone()),
                            None => Err(EngineError::msg(format!("GROUP BY position {n} is out of range"))),
                        };
                    }
                    if let Expr::Column { table: None, name } = g {
                        if src_scope.resolve(None, name).is_err() {
                            for it in &q.projection {
                                if let SelectItem::Expr { expr, alias: Some(a) } = it {
                                    if a.eq_ignore_ascii_case(name) {
                                        return Ok(expr.clone());
                                    }
                                }
                            }
                        }
                    }
                    Ok(g.clone())
                })
                .collect::<Result<_>>()?,
        };
        let agg_calls = collect_calls(&all_exprs, is_agg_call);

        //let src_binder = Binder { ctx, scope: &src_scope, repl: &[], src_map: None };
        let src_binder = Binder { ctx, scope: &src_scope, repl: &ml_repl, src_map: None };
        let keys = group_exprs.iter().map(|g| src_binder.bind(g)).collect::<Result<Vec<Bound>>>()?;
        let specs = agg_calls
            .iter()
            .map(|c| match c {
                Expr::Function(fc) => build_agg_spec(&src_binder, fc),
                _ => unreachable!(),
            })
            .collect::<Result<Vec<_>>>()?;

        let key_types: Vec<DataType> = keys.iter().map(|k| k.ty).collect();
        let mut gt = GroupTable::new(&key_types);
        let mut aggs: Vec<Aggregator> = specs.into_iter().map(Aggregator::new).collect();
        for batch in stream {
            let batch = batch?;
            let kcols = keys.iter().map(|k| eval(&k.e, &batch)).collect::<Result<Vec<_>>>()?;
            let gids = gt.assign(&kcols, batch.rows)?;
            for a in aggs.iter_mut() {
                while a.groups() < gt.groups {
                    a.add_group();
                }
                let args = a.spec.args.iter().map(|x| eval(x, &batch)).collect::<Result<Vec<_>>>()?;
                for (i, g) in gids.iter().enumerate() {
                    a.update_row(*g, &args, i)?;
                }
            }
        }
        if keys.is_empty() {
            gt.groups = 1;
            for a in aggs.iter_mut() {
                while a.groups() < 1 {
                    a.add_group();
                }
            }
        }
        let n_keys = keys.len();
        let mut cols: Vec<Arc<Column>> = gt.keys.into_iter().map(Arc::new).collect();
        for a in &aggs {
            cols.push(Arc::new(a.finish()?));
        }
        let mut new_scope = Scope::default();
        let mut map = HashMap::new();
        for (i, (g, k)) in group_exprs.iter().zip(&keys).enumerate() {
            new_scope.cols.push(ColInfo { qualifier: None, name: expr_name(g), dtype: k.ty, hidden: false });
            repl.push((g.clone(), i));
            if let Expr::Column { table, name } = g {
                if let Ok(s) = src_scope.resolve(*table, name) {
                    map.insert(s, i);
                }
            }
        }
        for (j, (c, a)) in agg_calls.iter().zip(&aggs).enumerate() {
            new_scope.cols.push(ColInfo { qualifier: None, name: expr_name(c), dtype: a.spec.ty, hidden: false });
            repl.push((c.clone(), n_keys + j));
        }
        let rows = gt.groups;
        stream = Box::new(std::iter::once(Ok(Batch::new(cols, rows))));
        scope = new_scope;
        agg_map = Some(map);
    }

    macro_rules! binder {
        () => {
            Binder {
                ctx,
                scope: &scope,
                repl: &repl,
                src_map: agg_map.as_ref().map(|m| (&src_scope, m)),
            }
        };
    }

    // ---- window functions
    let win_calls = collect_calls(&all_exprs, is_window_call);
    if !win_calls.is_empty() {
        let mut batch = collect_all(stream, &scope.types())?;
        for call in &win_calls {
            let Expr::Function(fc) = call else { unreachable!() };
            let over = fc.over.as_ref().unwrap();
            let (col, ty) = {
                let b = binder!();
                let part = over.partition_by.iter().map(|p| eval(&b.bind(p)?.e, &batch)).collect::<Result<Vec<_>>>()?;
                let order = over
                    .order_by
                    .iter()
                    .map(|o| Ok((eval(&b.bind(&o.expr)?.e, &batch)?, o.descending)))
                    .collect::<Result<Vec<_>>>()?;
                let (kind, arg_exprs, ty): (WinKind, Vec<Bound>, DataType) = if let Some(mut k) = window::lookup(fc.name) {
                    let args = fc.args.iter().map(|a| b.bind(a)).collect::<Result<Vec<_>>>()?;
                    let need = match k {
                        WinKind::RowNumber | WinKind::Rank | WinKind::DenseRank => 0,
                        _ => 1,
                    };
                    if args.len() < need {
                        bail!("window function `{}` needs an argument", fc.name);
                    }
                    let ty = match k {
                        WinKind::RowNumber | WinKind::Rank | WinKind::DenseRank => DataType::Int,
                        _ => args[0].ty,
                    };
                    if let WinKind::Lag { offset, default } | WinKind::Lead { offset, default } = &mut k {
                        if let Some(o) = args.get(1) {
                            match eval_const(&o.e)? {
                                Value::Int(i) => *offset = i,
                                _ => bail!("lag/lead offset must be an integer constant"),
                            }
                        }
                        if let Some(d) = args.get(2) {
                            *default = cast_value(eval_const(&d.e)?, ty)?;
                        }
                    }
                    (k, args.into_iter().take(need).collect(), ty)
                } else if AggKind::is_aggregate(fc.name) {
                    let spec = build_agg_spec(&b, fc)?;
                    let ty = spec.ty;
                    (WinKind::Agg(spec.clone()), vec![], ty)
                } else {
                    bail!("`{}` is not a window function", fc.name)
                };
                let args: Vec<Arc<Column>> = match &kind {
                    WinKind::Agg(spec) => spec.args.iter().map(|a| eval(a, &batch)).collect::<Result<_>>()?,
                    _ => arg_exprs.iter().map(|a| eval(&a.e, &batch)).collect::<Result<_>>()?,
                };
                (window::compute(&kind, &part, &order, &args, batch.rows, ty)?, ty)
            };
            batch.cols.push(Arc::new(col));
            scope.cols.push(ColInfo { qualifier: None, name: expr_name(call), dtype: ty, hidden: false });
            repl.push((call.clone(), scope.cols.len() - 1));
        }
        stream = Box::new(std::iter::once(Ok(batch)));
    }

    // ---- HAVING
    if let Some(h) = &q.having {
        let b = cast_to(binder!().bind(h)?, DataType::Bool)?;
        stream = filter_stream(stream, b.e);
    }

    // ---- projection (+ hidden ORDER BY keys)
    let mut out_names: Vec<String> = Vec::new();
    let mut out_exprs: Vec<BExpr> = Vec::new();
    let mut out_types: Vec<DataType> = Vec::new();
    for item in &q.projection {
        match item {
            SelectItem::Wildcard { exclude } => {
                for (i, c) in scope.cols.iter().enumerate() {
                    if c.hidden || exclude.iter().any(|x| x.eq_ignore_ascii_case(&c.name)) {
                        continue;
                    }
                    out_names.push(c.name.clone());
                    out_exprs.push(BExpr::Col(i));
                    out_types.push(c.dtype);
                }
            }
            SelectItem::Expr { expr, alias } => {
                let b = binder!().bind(expr)?;
                out_names.push(alias.map(|a| a.to_string()).unwrap_or_else(|| expr_name(expr)));
                out_types.push(b.ty);
                out_exprs.push(b.e);
            }
        }
    }
    let n_out = out_exprs.len();
    let mut extra_exprs: Vec<BExpr> = Vec::new();
    let mut extra_types: Vec<DataType> = Vec::new();
    let mut sort_keys: Vec<(SortTarget, bool)> = Vec::new();
    for o in &q.order_by {
        let target = match &o.expr {
            Expr::Literal(Literal::Int(n)) if *n >= 1 && (*n as usize) <= n_out => SortTarget::Out(*n as usize - 1),
            Expr::Column { table: None, name } if out_names.iter().any(|x| x.eq_ignore_ascii_case(name)) => {
                SortTarget::Out(out_names.iter().position(|x| x.eq_ignore_ascii_case(name)).unwrap())
            }
            e => {
                let b = binder!().bind(e)?;
                extra_types.push(b.ty);
                extra_exprs.push(b.e);
                SortTarget::Extra(extra_exprs.len() - 1)
            }
        };
        sort_keys.push((target, o.descending));
    }
    let all_types: Vec<DataType> = out_types.iter().chain(&extra_types).copied().collect();
    let all_proj: Vec<BExpr> = out_exprs.into_iter().chain(extra_exprs).collect();
    let projected: BatchStream = Box::new(stream.map(move |r| {
        let b = r?;
        let cols = all_proj.iter().map(|e| eval(e, &b)).collect::<Result<Vec<_>>>()?;
        Ok(Batch::new(cols, b.rows))
    }));

    // ---- collect (stopping early for plain LIMIT)
    let offset = q.offset.unwrap_or(0) as usize;
    let limit = q.limit.map(|l| l as usize);
    let early = if q.order_by.is_empty() && !q.distinct { limit.map(|l| l + offset) } else { None };
    let mut parts = Vec::new();
    let mut have = 0;
    for b in projected {
        let b = b?;
        have += b.rows;
        parts.push(b);
        if early.is_some_and(|w| have >= w) {
            break;
        }
    }
    let mut all = Batch::concat(&all_types, parts);

    // ---- DISTINCT
    if q.distinct && all.rows > 0 {
        let mut gt = GroupTable::new(&out_types);
        let gids = gt.assign(&all.cols[..n_out], all.rows)?;
        let mut next = 0;
        let mut keep = Vec::new();
        for (i, g) in gids.iter().enumerate() {
            if *g == next {
                keep.push(i);
                next += 1;
            }
        }
        all = all.take(&keep);
    }

    // ---- ORDER BY
    if !sort_keys.is_empty() && all.rows > 1 {
        let keys: Vec<(Arc<Column>, bool)> = sort_keys
            .iter()
            .map(|(t, d)| {
                let i = match t {
                    SortTarget::Out(i) => *i,
                    SortTarget::Extra(i) => n_out + *i,
                };
                (all.cols[i].clone(), *d)
            })
            .collect();
        let cmp = |a: &usize, b: &usize| -> Ordering {
            for (c, desc) in &keys {
                let o = c.cmp_at(*a, *b);
                let o = if *desc { o.reverse() } else { o };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        };
        let mut idx: Vec<usize> = (0..all.rows).collect();
        match limit.map(|l| l + offset) {
            Some(k) if k > 0 && k < idx.len() / 2 => {
                idx.select_nth_unstable_by(k - 1, cmp);
                idx.truncate(k);
                idx.sort_by(cmp);
            }
            _ => idx.sort_by(cmp),
        }
        all = all.take(&idx);
    }

    // ---- OFFSET / LIMIT
    if offset > 0 || limit.is_some() {
        all = all.slice(offset, limit.unwrap_or(usize::MAX));
    }

    all.cols.truncate(n_out);
    Ok(ResultSet { names: out_names, types: out_types, rows: all.rows, columns: all.cols })
}

