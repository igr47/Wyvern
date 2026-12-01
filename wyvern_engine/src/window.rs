//! Window functions: `f(..) OVER (PARTITION BY .. ORDER BY ..)`.

use crate::agg::{AggSpec, Aggregator};
use crate::error::{EngineError, Result};
use std::cmp::Ordering;
use std::sync::Arc;
use wyvern_storage::{Column, DataType, Value};

#[derive(Debug, Clone)]
pub enum WinKind {
    RowNumber,
    Rank,
    DenseRank,
    Lag { offset: i64, default: Value },
    Lead { offset: i64, default: Value },
    FirstValue,
    LastValue,
    /// Aggregate over the frame: whole partition, or running (peers included) with ORDER BY.
    Agg(AggSpec),
}

pub fn lookup(name: &str) -> Option<WinKind> {
    Some(match name.to_ascii_lowercase().as_str() {
        "row_number" => WinKind::RowNumber,
        "rank" => WinKind::Rank,
        "dense_rank" => WinKind::DenseRank,
        "lag" => WinKind::Lag { offset: 1, default: Value::Null },
        "lead" => WinKind::Lead { offset: 1, default: Value::Null },
        "first_value" => WinKind::FirstValue,
        "last_value" => WinKind::LastValue,
        _ => return None,
    })
}

pub fn compute(
    kind: &WinKind,
    part: &[Arc<Column>],
    order: &[(Arc<Column>, bool)],
    args: &[Arc<Column>],
    rows: usize,
    ty: DataType,
) -> Result<Column> {
    let mut idx: Vec<usize> = (0..rows).collect();
    idx.sort_by(|&a, &b| {
        for c in part {
            let o = c.cmp_at(a, b);
            if o != Ordering::Equal {
                return o;
            }
        }
        for (c, desc) in order {
            let o = c.cmp_at(a, b);
            let o = if *desc { o.reverse() } else { o };
            if o != Ordering::Equal {
                return o;
            }
        }
        Ordering::Equal
    });
    let same_order = |a: usize, b: usize| order.iter().all(|(c, _)| c.cmp_at(a, b) == Ordering::Equal);

    let mut out = vec![Value::Null; rows];
    let mut s = 0;
    while s < rows {
        let mut e = s + 1;
        while e < rows && part.iter().all(|c| c.cmp_at(idx[s], idx[e]) == Ordering::Equal) {
            e += 1;
        }
        let p = &idx[s..e];
        let n = p.len();
        // peer groups: [starts[g], starts[g+1])
        let mut starts = vec![0usize];
        for k in 1..n {
            if order.is_empty() || !same_order(p[k - 1], p[k]) {
                if !order.is_empty() {
                    starts.push(k);
                }
            }
        }
        starts.push(n);
        let group_of = |k: usize| starts.partition_point(|st| *st <= k) - 1;

        match kind {
            WinKind::RowNumber => p.iter().enumerate().for_each(|(k, r)| out[*r] = Value::Int(k as i64 + 1)),
            WinKind::Rank => {
                for k in 0..n {
                    out[p[k]] = Value::Int(starts[group_of(k)] as i64 + 1);
                }
            }
            WinKind::DenseRank => {
                for k in 0..n {
                    out[p[k]] = Value::Int(group_of(k) as i64 + 1);
                }
            }
            WinKind::Lag { offset, default } | WinKind::Lead { offset, default } => {
                let back = matches!(kind, WinKind::Lag { .. });
                for k in 0..n {
                    let j = if back { k as i64 - offset } else { k as i64 + offset };
                    out[p[k]] = if j >= 0 && (j as usize) < n { args[0].get(p[j as usize]) } else { default.clone() };
                }
            }
            WinKind::FirstValue => {
                let v = args[0].get(p[0]);
                p.iter().for_each(|r| out[*r] = v.clone());
            }
            WinKind::LastValue => {
                for k in 0..n {
                    let end = starts[group_of(k) + 1];
                    out[p[k]] = args[0].get(p[end - 1]);
                }
            }
            WinKind::Agg(spec) => {
                let mut ag = Aggregator::new(spec.clone());
                ag.add_group();
                for g in 0..starts.len() - 1 {
                    for k in starts[g]..starts[g + 1] {
                        ag.update_row(0, args, p[k])?;
                    }
                    if order.is_empty() && g + 1 < starts.len() - 1 {
                        continue;
                    }
                    let v = ag.value(0);
                    for k in starts[g]..starts[g + 1] {
                        out[p[k]] = v.clone();
                    }
                }
            }
        }
        s = e;
    }
    Column::from_values(ty, out).map_err(EngineError::msg)
}

