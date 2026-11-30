//! Aggregate functions and the hash table that assigns rows to groups.

use crate::bail;
use crate::error::{EngineError, Result};
use crate::eval::BExpr;
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
use wyvern_storage::{Column, DataType, Key, Value};

#[derive(Debug, Clone, PartialEq)]
pub enum AggKind {
    CountStar,
    Count,
    Sum,
    Avg,
    Min,
    Max,
    VarSamp,
    VarPop,
    StddevSamp,
    StddevPop,
    Median,
    Quantile(f64),
    First,
    Last,
    StringAgg(String),
    Corr,
    CovarSamp,
    CovarPop,
}

impl AggKind {
    /// Name lookup; parameters of `quantile` / `string_agg` are filled in by the binder.
    pub fn lookup(name: &str) -> Option<AggKind> {
        Some(match name.to_ascii_lowercase().as_str() {
            "count" => AggKind::Count,
            "sum" => AggKind::Sum,
            "avg" | "mean" => AggKind::Avg,
            "min" => AggKind::Min,
            "max" => AggKind::Max,
            "var_samp" | "variance" | "var" => AggKind::VarSamp,
            "var_pop" => AggKind::VarPop,
            "stddev" | "stddev_samp" | "std" => AggKind::StddevSamp,
            "stddev_pop" => AggKind::StddevPop,
            "median" => AggKind::Median,
            "quantile" | "percentile" => AggKind::Quantile(0.5),
            "first" | "any_value" | "arbitrary" => AggKind::First,
            "last" => AggKind::Last,
            "string_agg" | "group_concat" | "listagg" => AggKind::StringAgg(",".into()),
            "corr" => AggKind::Corr,
            "covar_samp" => AggKind::CovarSamp,
            "covar_pop" => AggKind::CovarPop,
            _ => return None,
        })
    }

    pub fn is_aggregate(name: &str) -> bool {
        AggKind::lookup(name).is_some()
    }

    /// Number of value arguments (excluding constant parameters).
    pub fn arity(&self) -> usize {
        match self {
            AggKind::CountStar => 0,
            AggKind::Corr | AggKind::CovarSamp | AggKind::CovarPop => 2,
            _ => 1,
        }
    }

    pub fn result_type(&self, arg: Option<DataType>) -> Result<DataType> {
        let numeric = |t: Option<DataType>| -> Result<DataType> {
            match t {
                Some(t) if t.is_numeric() => Ok(t.canonical()),
                Some(t) => bail!("{self:?} expects a numeric argument, got {t}"),
                None => Ok(DataType::Int),
            }
        };
        Ok(match self {
            AggKind::CountStar | AggKind::Count => DataType::Int,
            AggKind::Sum => numeric(arg)?,
            AggKind::Avg | AggKind::VarSamp | AggKind::VarPop | AggKind::StddevSamp | AggKind::StddevPop
            | AggKind::Median | AggKind::Quantile(_) | AggKind::Corr | AggKind::CovarSamp | AggKind::CovarPop => {
                numeric(arg)?;
                DataType::Float
            }
            AggKind::Min | AggKind::Max | AggKind::First | AggKind::Last => arg.unwrap_or(DataType::Int),
            AggKind::StringAgg(_) => DataType::Text,
        })
    }
}

#[derive(Debug, Clone)]
pub struct AggSpec {
    pub kind: AggKind,
    pub distinct: bool,
    pub args: Vec<BExpr>,
    pub ty: DataType,
}

#[derive(Clone)]
enum St {
    Count(i64),
    SumI(i64, bool),
    SumF(f64, bool),
    Avg { sum: f64, n: u64 },
    Moments { n: u64, mean: f64, m2: f64 },
    Pick(Option<Value>),
    Vals(Vec<f64>),
    Str(Option<String>),
    Cov { n: u64, mx: f64, my: f64, c: f64, m2x: f64, m2y: f64 },
}

pub struct Aggregator {
    pub spec: AggSpec,
    states: Vec<St>,
    seen: Vec<HashSet<Key>>,
}

impl Aggregator {
    pub fn new(spec: AggSpec) -> Aggregator {
        Aggregator { spec, states: Vec::new(), seen: Vec::new() }
    }

    pub fn groups(&self) -> usize {
        self.states.len()
    }

    pub fn add_group(&mut self) {
        let st = match &self.spec.kind {
            AggKind::CountStar | AggKind::Count => St::Count(0),
            AggKind::Sum => {
                if self.spec.ty == DataType::Int { St::SumI(0, false) } else { St::SumF(0.0, false) }
            }
            AggKind::Avg => St::Avg { sum: 0.0, n: 0 },
            AggKind::VarSamp | AggKind::VarPop | AggKind::StddevSamp | AggKind::StddevPop => {
                St::Moments { n: 0, mean: 0.0, m2: 0.0 }
            }
            AggKind::Median | AggKind::Quantile(_) => St::Vals(Vec::new()),
            AggKind::Min | AggKind::Max | AggKind::First | AggKind::Last => St::Pick(None),
            AggKind::StringAgg(_) => St::Str(None),
            AggKind::Corr | AggKind::CovarSamp | AggKind::CovarPop => {
                St::Cov { n: 0, mx: 0.0, my: 0.0, c: 0.0, m2x: 0.0, m2y: 0.0 }
            }
        };
        self.states.push(st);
        if self.spec.distinct {
            self.seen.push(HashSet::new());
        }
    }

    /// Folds row `i` of the evaluated argument columns into group `g`.
    pub fn update_row(&mut self, g: usize, args: &[Arc<Column>], i: usize) -> Result<()> {
        let kind = &self.spec.kind;
        if *kind != AggKind::CountStar {
            if args[0].is_null(i) {
                return Ok(());
            }
            if kind.arity() == 2 && args[1].is_null(i) {
                return Ok(());
            }
            if self.spec.distinct && !self.seen[g].insert(args[0].get(i).key()) {
                return Ok(());
            }
        }
        match &mut self.states[g] {
            St::Count(n) => *n += 1,
            St::SumI(s, any) => {
                if let Value::Int(x) = args[0].get(i) {
                    *s = s.checked_add(x).ok_or_else(|| EngineError::msg("integer overflow in SUM"))?;
                    *any = true;
                }
            }
            St::SumF(s, any) => {
                *s += args[0].f64_at(i).unwrap_or(0.0);
                *any = true;
            }
            St::Avg { sum, n } => {
                *sum += args[0].f64_at(i).unwrap_or(0.0);
                *n += 1;
            }
            St::Moments { n, mean, m2 } => {
                let x = args[0].f64_at(i).unwrap_or(0.0);
                *n += 1;
                let d = x - *mean;
                *mean += d / *n as f64;
                *m2 += d * (x - *mean);
            }
            St::Vals(v) => v.push(args[0].f64_at(i).unwrap_or(0.0)),
            St::Pick(cur) => {
                let v = args[0].get(i);
                let replace = match (&self.spec.kind, cur.as_ref()) {
                    (_, None) | (AggKind::Last, _) => true,
                    (AggKind::Min, Some(c)) => v.total_cmp(c).is_lt(),
                    (AggKind::Max, Some(c)) => v.total_cmp(c).is_gt(),
                    _ => false,
                };
                if replace {
                    *cur = Some(v);
                }
            }
            St::Str(cur) => {
                let sep = match &self.spec.kind {
                    AggKind::StringAgg(s) => s.as_str(),
                    _ => ",",
                };
                let piece = args[0].get(i).to_string();
                match cur {
                    Some(s) => {
                        s.push_str(sep);
                        s.push_str(&piece);
                    }
                    None => *cur = Some(piece),
                }
            }
            St::Cov { n, mx, my, c, m2x, m2y } => {
                let x = args[0].f64_at(i).unwrap_or(0.0);
                let y = args[1].f64_at(i).unwrap_or(0.0);
                *n += 1;
                let dx = x - *mx;
                *mx += dx / *n as f64;
                let dy = y - *my;
                *my += dy / *n as f64;
                *c += dx * (y - *my);
                *m2x += dx * (x - *mx);
                *m2y += dy * (y - *my);
            }
        }
        Ok(())
    }

    pub fn value(&self, g: usize) -> Value {
        let f = |x: f64| if x.is_finite() { Value::Float(x) } else { Value::Null };
        match (&self.states[g], &self.spec.kind) {
            (St::Count(n), _) => Value::Int(*n),
            (St::SumI(s, any), _) => if *any { Value::Int(*s) } else { Value::Null },
            (St::SumF(s, any), _) => if *any { Value::Float(*s) } else { Value::Null },
            (St::Avg { sum, n }, _) => if *n == 0 { Value::Null } else { f(sum / *n as f64) },
            (St::Moments { n, m2, .. }, k) => {
                let (sample, sd) = match k {
                    AggKind::VarSamp => (true, false),
                    AggKind::VarPop => (false, false),
                    AggKind::StddevSamp => (true, true),
                    _ => (false, true),
                };
                let denom = if sample { n.saturating_sub(1) } else { *n };
                if denom == 0 {
                    return Value::Null;
                }
                let var = m2 / denom as f64;
                f(if sd { var.sqrt() } else { var })
            }
            (St::Vals(v), k) => {
                if v.is_empty() {
                    return Value::Null;
                }
                let p = match k {
                    AggKind::Quantile(p) => *p,
                    _ => 0.5,
                };
                let mut s = v.clone();
                s.sort_by(|a, b| a.total_cmp(b));
                let pos = p.clamp(0.0, 1.0) * (s.len() - 1) as f64;
                let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
                f(s[lo] + (s[hi] - s[lo]) * (pos - lo as f64))
            }
            (St::Pick(v), _) => v.clone().unwrap_or(Value::Null),
            (St::Str(s), _) => s.clone().map_or(Value::Null, Value::Text),
            (St::Cov { n, c, m2x, m2y, .. }, k) => match k {
                AggKind::Corr => if *n < 2 || *m2x == 0.0 || *m2y == 0.0 { Value::Null } else { f(c / (m2x * m2y).sqrt()) },
                AggKind::CovarSamp => if *n < 2 { Value::Null } else { f(c / (*n - 1) as f64) },
                _ => if *n < 1 { Value::Null } else { f(c / *n as f64) },
            },
        }
    }

    pub fn finish(&self) -> Result<Column> {
        let vals: Vec<Value> = (0..self.groups()).map(|g| self.value(g)).collect();
        Column::from_values(self.spec.ty, vals).map_err(EngineError::msg)
    }
}

// ----------------------------------------------------------------- group table
#[derive(Default)]
pub struct IdHasher(u64);

impl Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = self.0.rotate_left(8) ^ *b as u64;
        }
    }
    fn write_u64(&mut self, v: u64) {
        let x = v ^ (v >> 29);
        self.0 = x.wrapping_mul(0xbf58_476d_1ce4_e5b9) ^ (x >> 32);
    }
}

pub type IdMap<V> = HashMap<u64, V, BuildHasherDefault<IdHasher>>;

pub const NONE: usize = usize::MAX;

pub fn hash_rows(cols: &[Arc<Column>], rows: usize) -> Vec<u64> {
    let mut h = vec![0xcbf2_9ce4_8422_2325u64; rows];
    for c in cols {
        c.hash_into(&mut h);
    }
    h
}

/// Maps each distinct key tuple to a dense group id (first-seen order).
pub struct GroupTable {
    pub keys: Vec<Column>,
    heads: IdMap<usize>,
    chain: Vec<usize>,
    pub groups: usize,
}

impl GroupTable {
    pub fn new(types: &[DataType]) -> GroupTable {
        GroupTable {
            keys: types.iter().map(|t| Column::new(*t)).collect(),
            heads: IdMap::default(),
            chain: Vec::new(),
            groups: 0,
        }
    }

    /// Returns the group id of each row; new groups are appended to `self.keys`.
    pub fn assign(&mut self, cols: &[Arc<Column>], rows: usize) -> Result<Vec<usize>> {
        if cols.is_empty() {
            self.groups = self.groups.max(1);
            return Ok(vec![0; rows]);
        }
        let hashes = hash_rows(cols, rows);
        let mut gids = Vec::with_capacity(rows);
        for i in 0..rows {
            let h = hashes[i];
            let mut g = self.heads.get(&h).copied().unwrap_or(NONE);
            while g != NONE && !cols.iter().zip(&self.keys).all(|(c, k)| c.eq_at(i, k, g)) {
                g = self.chain[g];
            }
            if g == NONE {
                g = self.groups;
                self.groups += 1;
                for (c, k) in cols.iter().zip(self.keys.iter_mut()) {
                    k.push(c.get(i)).map_err(EngineError::msg)?;
                }
                let old = self.heads.insert(h, g);
                self.chain.push(old.unwrap_or(NONE));
            }
            gids.push(g);
        }
        Ok(gids)
    }
}

