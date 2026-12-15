//! Turns AST expressions into bound, typed expressions (`BExpr`):
//! names → column indices, implicit casts inserted, constants and
//! uncorrelated subqueries evaluated once.

use crate::agg::AggKind;
use crate::batch::Scope;
use crate::bail;
use crate::cast::cast_value;
use crate::ctx::Ctx;
use crate::error::Result;
use crate::eval::BExpr;
use crate::scalar::ScalarFn;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use wyvern_parse::ast::*;
use wyvern_storage::{DataType, Value};

#[derive(Debug, Clone)]
pub struct Bound {
    pub e: BExpr,
    pub ty: DataType,
    /// A bare `NULL` literal: its type is chosen by the surrounding expression.
    pub null_lit: bool,
}

impl Bound {
    fn new(e: BExpr, ty: DataType) -> Bound {
        Bound { e, ty: ty.canonical(), null_lit: false }
    }
    fn lit(v: Value, ty: DataType) -> Bound {
        Bound::new(BExpr::Lit(v, ty.canonical()), ty)
    }
    pub fn is_lit(&self) -> bool {
        matches!(self.e, BExpr::Lit(..))
    }
}

pub struct Binder<'b, 'q> {
    pub ctx: &'b Ctx<'b>,
    pub scope: &'b Scope,
    /// Sub-expressions already computed (group keys, aggregates, windows).
    pub repl: &'b [(Expr<'q>, usize)],
    /// In aggregate queries: source scope + (source column → output column).
    pub src_map: Option<(&'b Scope, &'b HashMap<usize, usize>)>,
}

fn is_text_lit(b: &Bound) -> bool {
    matches!(&b.e, BExpr::Lit(Value::Text(_), _))
}

/// Wraps `b` so it produces `ty` (folding constants).
pub fn cast_to(b: Bound, ty: DataType) -> Result<Bound> {
    let ty = ty.canonical();
    if b.null_lit {
        return Ok(Bound::lit(Value::Null, ty));
    }
    if b.ty == ty {
        return Ok(b);
    }
    if let BExpr::Lit(v, _) = &b.e {
        return Ok(Bound::lit(cast_value(v.clone(), ty)?, ty));
    }
    Ok(Bound::new(BExpr::Cast { e: Box::new(b.e), to: ty }, ty))
}

fn common_type(items: &[&Bound]) -> Result<DataType> {
    let mut ty: Option<DataType> = None;
    for b in items.iter().filter(|b| !b.null_lit) {
        ty = Some(match ty {
            None => b.ty,
            Some(t) if t == b.ty => t,
            Some(t) if t.is_numeric() && b.ty.is_numeric() => DataType::Float,
            Some(DataType::Date) if b.ty == DataType::DateTime => DataType::DateTime,
            Some(DataType::DateTime) if b.ty == DataType::Date => DataType::DateTime,
            Some(t) if is_text_lit(b) => t,
            Some(t) => bail!("incompatible types {t} and {} in expression", b.ty),
        });
    }
    Ok(ty.unwrap_or(DataType::Int))
}

/// Gives both sides compatible types (text literals adapt to dates, etc.).
fn harmonize(l: Bound, r: Bound) -> Result<(Bound, Bound)> {
    if l.null_lit || r.null_lit {
        let t = if !l.null_lit { l.ty } else if !r.null_lit { r.ty } else { DataType::Int };
        return Ok((cast_to(l, t)?, cast_to(r, t)?));
    }
    if l.ty == r.ty || (l.ty.is_numeric() && r.ty.is_numeric()) {
        return Ok((l, r));
    }
    if is_text_lit(&l) && !is_text_lit(&r) {
        let t = r.ty;
        return Ok((cast_to(l, t)?, r));
    }
    if is_text_lit(&r) && !is_text_lit(&l) {
        let t = l.ty;
        return Ok((l, cast_to(r, t)?));
    }
    let dt = |a: DataType, b: DataType| matches!((a, b), (DataType::Date, DataType::DateTime) | (DataType::DateTime, DataType::Date));
    if dt(l.ty, r.ty) {
        return Ok((cast_to(l, DataType::DateTime)?, cast_to(r, DataType::DateTime)?));
    }
    Ok((l, r))
}

fn boxed(b: Bound) -> Box<BExpr> {
    Box::new(b.e)
}

pub fn make_binary(op: BinaryOp, l: Bound, r: Bound) -> Result<Bound> {
    use BinaryOp::*;
    let (l, r) = harmonize(l, r)?;
    let ty = match op {
        And | Or => {
            if l.ty != DataType::Bool || r.ty != DataType::Bool {
                bail!("AND / OR expect boolean operands, got {} and {}", l.ty, r.ty);
            }
            DataType::Bool
        }
        Eq | Ne | Lt | Le | Gt | Ge => {
            if !(l.ty == r.ty || (l.ty.is_numeric() && r.ty.is_numeric())) {
                bail!("cannot compare {} with {}; add an explicit CAST", l.ty, r.ty);
            }
            DataType::Bool
        }
        Concat => DataType::Text,
        Add | Sub | Mul | Div | Mod => match (l.ty, r.ty, op) {
            (DataType::Int, DataType::Int, Div) => DataType::Float,
            (DataType::Int, DataType::Int, _) => DataType::Int,
            (a, b, _) if a.is_numeric() && b.is_numeric() => DataType::Float,
            (DataType::Date, DataType::Int, Add | Sub) | (DataType::Int, DataType::Date, Add) => DataType::Date,
            (DataType::Date, DataType::Date, Sub) => DataType::Int,
            (a, b, _) => bail!("operator {op:?} is not defined for {a} and {b}"),
        },
    };
    Ok(Bound::new(BExpr::Binary { op, l: boxed(l), r: boxed(r), ty }, ty))
}

impl<'b, 'q> Binder<'b, 'q> {
    pub fn bind(&self, e: &Expr<'q>) -> Result<Bound> {
        if let Some((_, i)) = self.repl.iter().find(|(x, _)| x == e) {
            return Ok(Bound::new(BExpr::Col(*i), self.scope.cols[*i].dtype));
        }
        match e {
            Expr::Literal(l) => Ok(match l {
                Literal::Null => Bound { e: BExpr::Lit(Value::Null, DataType::Int), ty: DataType::Int, null_lit: true },
                Literal::Bool(b) => Bound::lit(Value::Bool(*b), DataType::Bool),
                Literal::Int(i) => Bound::lit(Value::Int(*i), DataType::Int),
                Literal::Float(f) => Bound::lit(Value::Float(*f), DataType::Float),
                Literal::Str(s) => Bound::lit(Value::Text(s.to_string()), DataType::Text),
            }),
            Expr::Column { table, name } => self.column(*table, name),
            Expr::Unary { op: UnaryOp::Neg, expr } => {
                let b = self.bind(expr)?;
                match &b.e {
                    BExpr::Lit(Value::Int(i), _) => return Ok(Bound::lit(Value::Int(-i), DataType::Int)),
                    BExpr::Lit(Value::Float(f), _) => return Ok(Bound::lit(Value::Float(-f), DataType::Float)),
                    _ => {}
                }
                if !b.ty.is_numeric() {
                    bail!("cannot negate a {} value", b.ty);
                }
                let ty = b.ty;
                Ok(Bound::new(BExpr::Neg(boxed(b)), ty))
            }
            Expr::Unary { op: UnaryOp::Not, expr } => {
                let b = cast_to(self.bind(expr)?, DataType::Bool)?;
                Ok(Bound::new(BExpr::Not(boxed(b)), DataType::Bool))
            }
            Expr::Binary { op, left, right } => make_binary(*op, self.bind(left)?, self.bind(right)?),
            Expr::IsNull { expr, negated } => {
                let b = self.bind(expr)?;
                Ok(Bound::new(BExpr::IsNull { e: boxed(b), neg: *negated }, DataType::Bool))
            }
            Expr::InList { expr, list, negated } => {
                let target = self.bind(expr)?;
                let items = list.iter().map(|x| self.bind(x)).collect::<Result<Vec<_>>>()?;
                if items.iter().all(|b| b.is_lit()) && !target.null_lit {
                    let mut set = HashSet::new();
                    let mut has_null = false;
                    for it in items {
                        let it = if is_text_lit(&it) && target.ty != DataType::Text { cast_to(it, target.ty)? } else { it };
                        match it.e {
                            BExpr::Lit(Value::Null, _) => has_null = true,
                            BExpr::Lit(v, _) => {
                                set.insert(v.key());
                            }
                            _ => unreachable!(),
                        }
                    }
                    let inset = BExpr::InSet { e: boxed(target), set: Arc::new(set), has_null, neg: *negated };
                    return Ok(Bound::new(inset, DataType::Bool));
                }
                let mut acc: Option<Bound> = None;
                for it in items {
                    let eq = make_binary(BinaryOp::Eq, target.clone(), it)?;
                    acc = Some(match acc {
                        None => eq,
                        Some(a) => make_binary(BinaryOp::Or, a, eq)?,
                    });
                }
                let acc = acc.unwrap();
                Ok(if *negated { Bound::new(BExpr::Not(boxed(acc)), DataType::Bool) } else { acc })
            }
            Expr::InSubquery { expr, query, negated } => {
                let target = self.bind(expr)?;
                let rs = crate::select::execute_select(self.ctx, query)?;
                if rs.columns.len() != 1 {
                    bail!("subquery in IN must return exactly one column");
                }
                let mut set = HashSet::new();
                let mut has_null = false;
                let col = &rs.columns[0];
                for i in 0..rs.rows {
                    let v = col.get(i);
                    if v.is_null() { has_null = true } else { set.insert(v.key()); }
                }
                let inset = BExpr::InSet { e: boxed(target), set: Arc::new(set), has_null, neg: *negated };
                Ok(Bound::new(inset, DataType::Bool))
            }
            Expr::Between { expr, low, high, negated } => {
                let v = self.bind(expr)?;
                let ge = make_binary(BinaryOp::Ge, v.clone(), self.bind(low)?)?;
                let le = make_binary(BinaryOp::Le, v, self.bind(high)?)?;
                let both = make_binary(BinaryOp::And, ge, le)?;
                Ok(if *negated { Bound::new(BExpr::Not(boxed(both)), DataType::Bool) } else { both })
            }
            Expr::Like { expr, pattern, negated, case_insensitive } => {
                let v = cast_to(self.bind(expr)?, DataType::Text)?;
                let p = cast_to(self.bind(pattern)?, DataType::Text)?;
                Ok(Bound::new(
                    BExpr::Like { e: boxed(v), pat: boxed(p), neg: *negated, ci: *case_insensitive },
                    DataType::Bool,
                ))
            }
            Expr::Case { operand, branches, else_branch } => {
                let operand = operand.as_ref().map(|o| self.bind(o)).transpose()?;
                let mut conds = Vec::new();
                let mut vals = Vec::new();
                for (w, t) in branches {
                    let w = self.bind(w)?;
                    let c = match &operand {
                        Some(o) => make_binary(BinaryOp::Eq, o.clone(), w)?,
                        None => cast_to(w, DataType::Bool)?,
                    };
                    conds.push(c.e);
                    vals.push(self.bind(t)?);
                }
                let els = else_branch.as_ref().map(|x| self.bind(x)).transpose()?;
                let mut all: Vec<&Bound> = vals.iter().collect();
                if let Some(x) = &els {
                    all.push(x);
                }
                let ty = common_type(&all)?;
                let branches = conds
                    .into_iter()
                    .zip(vals)
                    .map(|(c, v)| Ok((c, cast_to(v, ty)?.e)))
                    .collect::<Result<Vec<_>>>()?;
                let else_ = match els {
                    Some(x) => Some(boxed(cast_to(x, ty)?)),
                    None => None,
                };
                Ok(Bound::new(BExpr::Case { branches, else_, ty }, ty))
            }
            Expr::Cast { expr, ty } => {
                let ty = &crate::cast::to_storage(*ty);
                let b = self.bind(expr)?;
                if b.null_lit {
                    return Ok(Bound::lit(Value::Null, *ty));
                }
                if let BExpr::Lit(v, _) = &b.e {
                    return Ok(Bound::lit(cast_value(v.clone(), *ty)?, *ty));
                }
                Ok(Bound::new(BExpr::Cast { e: boxed(b), to: *ty }, *ty))
            }
            Expr::Subquery(q) => {
                let rs = crate::select::execute_select(self.ctx, q)?;
                if rs.columns.len() != 1 {
                    bail!("scalar subquery must return exactly one column");
                }
                if rs.rows > 1 {
                    bail!("scalar subquery returned more than one row");
                }
                let v = if rs.rows == 0 { Value::Null } else { rs.columns[0].get(0) };
                Ok(Bound::lit(v, rs.types[0]))
            }
            Expr::Exists(q) => {
                let rs = crate::select::execute_select(self.ctx, q)?;
                Ok(Bound::lit(Value::Bool(rs.rows > 0), DataType::Bool))
            }
            Expr::Function(fc) => self.function(fc),
        }
    }

    fn column(&self, table: Option<&str>, name: &str) -> Result<Bound> {
        if let Some((src, map)) = self.src_map {
            if let Ok(s) = src.resolve(table, name) {
                return match map.get(&s) {
                    Some(o) => Ok(Bound::new(BExpr::Col(*o), self.scope.cols[*o].dtype)),
                    None => bail!("column `{name}` must appear in the GROUP BY clause or be used in an aggregate function"),
                };
            }
        }
        let i = self.scope.resolve(table, name)?;
        Ok(Bound::new(BExpr::Col(i), self.scope.cols[i].dtype))
    }

    fn function(&self, fc: &FunctionCall<'q>) -> Result<Bound> {
        if fc.name.eq_ignore_ascii_case(wyvern_ml::SCALAR_FN) {
            bail!("`predict()` is allowed in SELECT, HAVING and ORDER BY; to filter on it, wrap it: \
                   SELECT * FROM (SELECT *, predict(m) AS p FROM t) WHERE p > ..");
        }
        if fc.over.is_some() {
            bail!("window function `{}` is not allowed in this clause", fc.name);
        }
        if AggKind::is_aggregate(fc.name) {
            bail!("aggregate function `{}` is not allowed in this clause", fc.name);
        }
        let Some(f) = ScalarFn::lookup(fc.name) else { bail!("unknown function `{}`", fc.name) };
        if fc.star || fc.distinct {
            bail!("`{}` does not accept * or DISTINCT", fc.name);
        }
        let (lo, hi) = f.arity();
        if fc.args.len() < lo || fc.args.len() > hi {
            bail!("function `{}` takes {} argument(s), got {}", fc.name, if lo == hi { lo.to_string() } else { format!("{lo}..{}", if hi == usize::MAX { "n".into() } else { hi.to_string() }) }, fc.args.len());
        }
        let mut args = fc.args.iter().map(|a| self.bind(a)).collect::<Result<Vec<_>>>()?;
        if let Some(range) = f.unify_args() {
            let ty = {
                let refs: Vec<&Bound> = args[range.start..].iter().collect();
                common_type(&refs)?
            };
            for a in args[range.start..].iter_mut() {
                *a = cast_to(a.clone(), ty)?;
            }
        }
        let tys: Vec<DataType> = args.iter().map(|a| a.ty).collect();
        let ty = f.return_type(&tys)?;
        Ok(Bound::new(BExpr::Func { f, args: args.into_iter().map(|a| a.e).collect(), ty }, ty))
    }
}

