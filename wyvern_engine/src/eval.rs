//! Bound expressions (`BExpr`, column indices already resolved) and their
//! vectorised evaluation over a [`Batch`].

use crate::batch::Batch;
use crate::cast::cast_column;
use crate::error::{EngineError, Result};
use crate::scalar::ScalarFn;
use crate::bail;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::Arc;
use wyvern_parse::ast::BinaryOp;
use wyvern_storage::{Column, ColumnData, DataType, Key, Value};

#[derive(Debug, Clone)]
pub enum BExpr {
    Lit(Value, DataType),
    Col(usize),
    Neg(Box<BExpr>),
    Not(Box<BExpr>),
    Binary { op: BinaryOp, l: Box<BExpr>, r: Box<BExpr>, ty: DataType },
    IsNull { e: Box<BExpr>, neg: bool },
    InSet { e: Box<BExpr>, set: Arc<HashSet<Key>>, has_null: bool, neg: bool },
    Like { e: Box<BExpr>, pat: Box<BExpr>, neg: bool, ci: bool },
    Case { branches: Vec<(BExpr, BExpr)>, else_: Option<Box<BExpr>>, ty: DataType },
    Cast { e: Box<BExpr>, to: DataType },
    Func { f: ScalarFn, args: Vec<BExpr>, ty: DataType },
}

fn col_err(e: String) -> EngineError {
    EngineError::Msg(e)
}

pub fn eval(e: &BExpr, b: &Batch) -> Result<Arc<Column>> {
    Ok(match e {
        BExpr::Lit(v, ty) => Arc::new(Column::constant(*ty, v, b.rows).map_err(col_err)?),
        BExpr::Col(i) => b.cols[*i].clone(),
        BExpr::Neg(x) => { let c = eval(x, b)?; Arc::new(neg(&c)?) },
        BExpr::Not(x) => {
            let c = eval(x, b)?;
            match &c.data {
                ColumnData::Bool(v) => Arc::new(Column::from_parts(
                    ColumnData::Bool(v.iter().map(|x| !x).collect()),
                    c.nulls.clone(),
                )),
                _ => bail!("NOT expects a boolean"),
            }
        }
        BExpr::Binary { op, l, r, ty } => { let (a, c) = (eval(l, b)?, eval(r, b)?); Arc::new(binary(*op, &a, &c, *ty)?) },
        BExpr::IsNull { e, neg } => {
            let c = eval(e, b)?;
            Arc::new(Column::from_bools((0..c.len()).map(|i| c.is_null(i) != *neg).collect()))
        }
        BExpr::InSet { e, set, has_null, neg } => {
            let c = eval(e, b)?;
            let n = c.len();
            let mut out = Vec::with_capacity(n);
            let mut nulls = vec![false; n];
            for i in 0..n {
                if c.is_null(i) {
                    out.push(false);
                    nulls[i] = true;
                    continue;
                }
                let found = match &c.data {
                    ColumnData::Int(v) => set.contains(&Key::Int(v[i])),
                    _ => set.contains(&c.get(i).key()),
                };
                if found {
                    out.push(!*neg);
                } else if *has_null {
                    out.push(false);
                    nulls[i] = true;
                } else {
                    out.push(*neg);
                }
            }
            Arc::new(Column::from_parts(ColumnData::Bool(out), Some(nulls)))
        }
        BExpr::Like { e, pat, neg, ci } => { let (a, p) = (eval(e, b)?, eval(pat, b)?); Arc::new(like(&a, &p, *neg, *ci)?) },
        BExpr::Case { branches, else_, ty } => {
            let mut conds = Vec::with_capacity(branches.len());
            let mut vals = Vec::with_capacity(branches.len());
            for (c, v) in branches {
                conds.push(eval(c, b)?.truth_mask());
                vals.push(eval(v, b)?);
            }
            let els = match else_ {
                Some(x) => Some(eval(x, b)?),
                None => None,
            };
            let mut out = Column::with_capacity(*ty, b.rows);
            for i in 0..b.rows {
                let v = match conds.iter().position(|c| c[i]) {
                    Some(k) => vals[k].get(i),
                    None => els.as_ref().map_or(Value::Null, |c| c.get(i)),
                };
                out.push(v).map_err(col_err)?;
            }
            Arc::new(out)
        }
        BExpr::Cast { e, to } => { let c = eval(e, b)?; Arc::new(cast_column(&c, *to)?) },
        BExpr::Func { f, args, ty } => {
            let cols = args.iter().map(|a| eval(a, b)).collect::<Result<Vec<_>>>()?;
            Arc::new(f.call(&cols, b.rows, *ty)?)
        }
    })
}

/// Evaluate an expression that references no columns.
pub fn eval_const(e: &BExpr) -> Result<Value> {
    let c = eval(e, &Batch::new(vec![], 1))?;
    Ok(c.get(0))
}

pub fn collect_cols(e: &BExpr, out: &mut Vec<usize>) {
    match e {
        BExpr::Lit(..) => {}
        BExpr::Col(i) => out.push(*i),
        BExpr::Neg(x) | BExpr::Not(x) => collect_cols(x, out),
        BExpr::Binary { l, r, .. } => {
            collect_cols(l, out);
            collect_cols(r, out);
        }
        BExpr::IsNull { e, .. } | BExpr::InSet { e, .. } | BExpr::Cast { e, .. } => collect_cols(e, out),
        BExpr::Like { e, pat, .. } => {
            collect_cols(e, out);
            collect_cols(pat, out);
        }
        BExpr::Case { branches, else_, .. } => {
            for (c, v) in branches {
                collect_cols(c, out);
                collect_cols(v, out);
            }
            if let Some(x) = else_ {
                collect_cols(x, out);
            }
        }
        BExpr::Func { args, .. } => args.iter().for_each(|a| collect_cols(a, out)),
    }
}

/// Re-index column references (`Col(i)` becomes `Col(i - by)`), used to move
/// a join-side expression into that side's own scope.
pub fn shift_cols(e: &BExpr, by: usize) -> BExpr {
    let s = |x: &BExpr| Box::new(shift_cols(x, by));
    match e {
        BExpr::Lit(..) => e.clone(),
        BExpr::Col(i) => BExpr::Col(i - by),
        BExpr::Neg(x) => BExpr::Neg(s(x)),
        BExpr::Not(x) => BExpr::Not(s(x)),
        BExpr::Binary { op, l, r, ty } => BExpr::Binary { op: *op, l: s(l), r: s(r), ty: *ty },
        BExpr::IsNull { e, neg } => BExpr::IsNull { e: s(e), neg: *neg },
        BExpr::InSet { e, set, has_null, neg } => {
            BExpr::InSet { e: s(e), set: set.clone(), has_null: *has_null, neg: *neg }
        }
        BExpr::Cast { e, to } => BExpr::Cast { e: s(e), to: *to },
        BExpr::Like { e, pat, neg, ci } => BExpr::Like { e: s(e), pat: s(pat), neg: *neg, ci: *ci },
        BExpr::Case { branches, else_, ty } => BExpr::Case {
            branches: branches.iter().map(|(c, v)| (shift_cols(c, by), shift_cols(v, by))).collect(),
            else_: else_.as_ref().map(|x| s(x)),
            ty: *ty,
        },
        BExpr::Func { f, args, ty } => {
            BExpr::Func { f: *f, args: args.iter().map(|a| shift_cols(a, by)).collect(), ty: *ty }
        }
    }
}

// --------------------------------------------------------------------- helpers
fn merge_nulls(a: &Column, b: &Column) -> Option<Vec<bool>> {
    match (&a.nulls, &b.nulls) {
        (None, None) => None,
        (Some(x), None) => Some(x.clone()),
        (None, Some(y)) => Some(y.clone()),
        (Some(x), Some(y)) => Some(x.iter().zip(y).map(|(p, q)| *p || *q).collect()),
    }
}

fn neg(c: &Column) -> Result<Column> {
    Ok(match &c.data {
        ColumnData::Int(v) => {
            let out = v
                .iter()
                .map(|x| x.checked_neg().ok_or_else(|| EngineError::msg("integer overflow")))
                .collect::<Result<Vec<_>>>()?;
            Column::from_parts(ColumnData::Int(out), c.nulls.clone())
        }
        ColumnData::Float(v) => Column::from_parts(ColumnData::Float(v.iter().map(|x| -x).collect()), c.nulls.clone()),
        _ => bail!("cannot negate a {} value", c.dtype()),
    })
}

fn holds(op: BinaryOp, o: Option<Ordering>) -> bool {
    match o {
        None => op == BinaryOp::Ne,
        Some(o) => match op {
            BinaryOp::Eq => o == Ordering::Equal,
            BinaryOp::Ne => o != Ordering::Equal,
            BinaryOp::Lt => o == Ordering::Less,
            BinaryOp::Le => o != Ordering::Greater,
            BinaryOp::Gt => o == Ordering::Greater,
            _ => o != Ordering::Less,
        },
    }
}

fn cmp_by<A, B>(op: BinaryOp, x: &[A], y: &[B], f: impl Fn(&A, &B) -> Option<Ordering>) -> Vec<bool> {
    x.iter().zip(y).map(|(a, b)| holds(op, f(a, b))).collect()
}

fn compare(op: BinaryOp, a: &Column, b: &Column) -> Result<Column> {
    use ColumnData::*;
    let out = match (&a.data, &b.data) {
        (Int(x), Int(y)) => cmp_by(op, x, y, |a, b| Some(a.cmp(b))),
        (Float(x), Float(y)) => cmp_by(op, x, y, |a, b| a.partial_cmp(b)),
        (Int(x), Float(y)) => cmp_by(op, x, y, |a, b| (*a as f64).partial_cmp(b)),
        (Float(x), Int(y)) => cmp_by(op, x, y, |a, b| a.partial_cmp(&(*b as f64))),
        (Text(x), Text(y)) => cmp_by(op, x, y, |a, b| Some(a.cmp(b))),
        (Date(x), Date(y)) => cmp_by(op, x, y, |a, b| Some(a.cmp(b))),
        (DateTime(x), DateTime(y)) => cmp_by(op, x, y, |a, b| Some(a.cmp(b))),
        (Bool(x), Bool(y)) => cmp_by(op, x, y, |a, b| Some(a.cmp(b))),
        (Uuid(x), Uuid(y)) => cmp_by(op, x, y, |a, b| Some(a.cmp(b))),
        _ => bail!("cannot compare {} with {}; add an explicit CAST", a.dtype(), b.dtype()),
    };
    Ok(Column::from_parts(Bool(out), merge_nulls(a, b)))
}

fn as_f64s(c: &Column) -> Option<Cow<'_, [f64]>> {
    match &c.data {
        ColumnData::Float(v) => Some(Cow::Borrowed(v)),
        ColumnData::Int(v) => Some(Cow::Owned(v.iter().map(|x| *x as f64).collect())),
        _ => None,
    }
}

fn overflow() -> EngineError {
    EngineError::msg("integer overflow")
}

fn arith(op: BinaryOp, a: &Column, b: &Column) -> Result<Column> {
    use BinaryOp::*;
    use ColumnData::*;
    let n = a.len();
    let mut nulls = merge_nulls(a, b).unwrap_or_else(|| vec![false; n]);
    let data = match (&a.data, &b.data) {
        (Int(x), Int(y)) if op != Div => {
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let (p, q) = (x[i], y[i]);
                out.push(match op {
                    Add => p.checked_add(q).ok_or_else(overflow)?,
                    Sub => p.checked_sub(q).ok_or_else(overflow)?,
                    Mul => p.checked_mul(q).ok_or_else(overflow)?,
                    _ => match p.checked_rem(q) {
                        Some(r) => r,
                        None => {
                            nulls[i] = true;
                            0
                        }
                    },
                });
            }
            Int(out)
        }
        (Date(x), Int(y)) if matches!(op, Add | Sub) => Date(
            x.iter().zip(y).map(|(d, k)| if op == Add { *d + *k as i32 } else { *d - *k as i32 }).collect(),
        ),
        (Int(x), Date(y)) if op == Add => Date(x.iter().zip(y).map(|(k, d)| *d + *k as i32).collect()),
        (Date(x), Date(y)) if op == Sub => Int(x.iter().zip(y).map(|(p, q)| (*p - *q) as i64).collect()),
        _ => {
            let (Some(x), Some(y)) = (as_f64s(a), as_f64s(b)) else {
                bail!("operator {op:?} is not defined for {} and {}", a.dtype(), b.dtype());
            };
            let mut out = Vec::with_capacity(n);
            for i in 0..n {
                let (p, q) = (x[i], y[i]);
                out.push(match op {
                    Add => p + q,
                    Sub => p - q,
                    Mul => p * q,
                    Div if q == 0.0 => {
                        nulls[i] = true;
                        0.0
                    }
                    Div => p / q,
                    _ if q == 0.0 => {
                        nulls[i] = true;
                        0.0
                    }
                    _ => p % q,
                });
            }
            Float(out)
        }
    };
    Ok(Column::from_parts(data, Some(nulls)))
}

fn logic(op: BinaryOp, a: &Column, b: &Column) -> Result<Column> {
    let (ColumnData::Bool(x), ColumnData::Bool(y)) = (&a.data, &b.data) else {
        bail!("AND / OR expect boolean operands");
    };
    let n = x.len();
    let mut out = Vec::with_capacity(n);
    let mut nulls = vec![false; n];
    for i in 0..n {
        let p = (!a.is_null(i)).then(|| x[i]);
        let q = (!b.is_null(i)).then(|| y[i]);
        let r = if op == BinaryOp::And {
            match (p, q) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            }
        } else {
            match (p, q) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            }
        };
        match r {
            Some(v) => out.push(v),
            None => {
                out.push(false);
                nulls[i] = true;
            }
        }
    }
    Ok(Column::from_parts(ColumnData::Bool(out), Some(nulls)))
}

fn binary(op: BinaryOp, a: &Column, b: &Column, ty: DataType) -> Result<Column> {
    use BinaryOp::*;
    match op {
        And | Or => logic(op, a, b),
        Eq | Ne | Lt | Le | Gt | Ge => compare(op, a, b),
        Add | Sub | Mul | Div | Mod => arith(op, a, b),
        Concat => {
            let mut out = Column::with_capacity(ty, a.len());
            for i in 0..a.len() {
                if a.is_null(i) || b.is_null(i) {
                    out.push_null();
                } else {
                    out.push(Value::Text(format!("{}{}", a.get(i), b.get(i)))).map_err(col_err)?;
                }
            }
            Ok(out)
        }
    }
}

// ------------------------------------------------------------------------ LIKE
fn glob(s: &[char], p: &[char]) -> bool {
    let (mut i, mut j) = (0, 0);
    let mut star: Option<usize> = None;
    let mut mark = 0;
    while i < s.len() {
        if j < p.len() && p[j] == '%' {
            star = Some(j);
            mark = i;
            j += 1;
        } else if j < p.len() && (p[j] == '_' || p[j] == s[i]) {
            i += 1;
            j += 1;
        } else if let Some(sj) = star {
            j = sj + 1;
            mark += 1;
            i = mark;
        } else {
            return false;
        }
    }
    while j < p.len() && p[j] == '%' {
        j += 1;
    }
    j == p.len()
}

enum LikePat {
    Exact(String),
    Prefix(String),
    Suffix(String),
    Contains(String),
    General(Vec<char>),
}

impl LikePat {
    fn compile(p: &str) -> LikePat {
        let inner = |s: &str| !s.contains(['%', '_']);
        if inner(p) {
            LikePat::Exact(p.to_string())
        } else if let Some(x) = p.strip_suffix('%').filter(|x| inner(x)) {
            LikePat::Prefix(x.to_string())
        } else if let Some(x) = p.strip_prefix('%').filter(|x| inner(x)) {
            LikePat::Suffix(x.to_string())
        } else if let Some(x) = p.strip_prefix('%').and_then(|x| x.strip_suffix('%')).filter(|x| inner(x)) {
            LikePat::Contains(x.to_string())
        } else {
            LikePat::General(p.chars().collect())
        }
    }
    fn is_match(&self, s: &str) -> bool {
        match self {
            LikePat::Exact(p) => s == p,
            LikePat::Prefix(p) => s.starts_with(p.as_str()),
            LikePat::Suffix(p) => s.ends_with(p.as_str()),
            LikePat::Contains(p) => s.contains(p.as_str()),
            LikePat::General(p) => glob(&s.chars().collect::<Vec<_>>(), p),
        }
    }
}

fn like(a: &Column, pat: &Column, neg: bool, ci: bool) -> Result<Column> {
    let (ColumnData::Text(s), ColumnData::Text(p)) = (&a.data, &pat.data) else {
        bail!("LIKE expects text operands");
    };
    let norm = |x: &str| if ci { x.to_lowercase() } else { x.to_string() };
    let constant = p.len() > 1 && pat.nulls.is_none() && p.iter().all(|x| *x == p[0]);
    let shared = constant.then(|| LikePat::compile(&norm(&p[0])));
    let mut out = Vec::with_capacity(s.len());
    for i in 0..s.len() {
        let m = match &shared {
            Some(lp) => lp.is_match(&norm(&s[i])),
            None => LikePat::compile(&norm(&p[i])).is_match(&norm(&s[i])),
        };
        out.push(m != neg);
    }
    Ok(Column::from_parts(ColumnData::Bool(out), merge_nulls(a, pat)))
}

/// Static type of a bound expression given the types of its input columns.
pub fn btype(e: &BExpr, cols: &[DataType]) -> DataType {
    match e {
        BExpr::Lit(_, t) => *t,
        BExpr::Col(i) => cols[*i],
        BExpr::Neg(x) => btype(x, cols),
        BExpr::Not(_) | BExpr::IsNull { .. } | BExpr::InSet { .. } | BExpr::Like { .. } => DataType::Bool,
        BExpr::Binary { ty, .. } | BExpr::Case { ty, .. } | BExpr::Func { ty, .. } => *ty,
        BExpr::Cast { to, .. } => to.canonical(),
    }
}

