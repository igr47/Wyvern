//! Hash join: the right side is materialised and indexed, the left side streams.

use crate::agg::{hash_rows, IdMap, NONE};
use crate::batch::{Batch, BatchStream};
use crate::error::Result;
use crate::eval::{eval, BExpr};
use std::sync::Arc;
use wyvern_parse::ast::JoinKind;
use wyvern_storage::{Column, DataType};

pub struct JoinSpec {
    pub kind: JoinKind,
    /// Equi-join keys, each expressed over its own side's scope.
    pub left_keys: Vec<BExpr>,
    pub right_keys: Vec<BExpr>,
    /// Remaining ON conditions, expressed over the combined (left ++ right) scope.
    pub residual: Option<BExpr>,
}

pub struct HashJoin {
    left: BatchStream,
    right: Batch,
    ltypes: Vec<DataType>,
    rtypes: Vec<DataType>,
    spec: JoinSpec,
    rkeys: Vec<Arc<Column>>,
    heads: IdMap<usize>,
    chain: Vec<usize>,
    matched_right: Vec<bool>,
    left_done: bool,
    tail_done: bool,
}

const MAX_PAIRS: usize = 1 << 20;

pub fn hash_join(
    left: BatchStream,
    ltypes: Vec<DataType>,
    right: Batch,
    rtypes: Vec<DataType>,
    spec: JoinSpec,
) -> Result<BatchStream> {
    let rkeys = spec.right_keys.iter().map(|k| eval(k, &right)).collect::<Result<Vec<_>>>()?;
    let mut heads = IdMap::default();
    let mut chain = vec![NONE; right.rows];
    if !rkeys.is_empty() {
        let hashes = hash_rows(&rkeys, right.rows);
        for r in 0..right.rows {
            if rkeys.iter().any(|k| k.is_null(r)) {
                continue;
            }
            if let Some(old) = heads.insert(hashes[r], r) {
                chain[r] = old;
            }
        }
    }
    let n = right.rows;
    Ok(Box::new(HashJoin {
        left,
        right,
        ltypes,
        rtypes,
        spec,
        rkeys,
        heads,
        chain,
        matched_right: vec![false; n],
        left_done: false,
        tail_done: false,
    }))
}

impl HashJoin {
    fn types(&self) -> Vec<DataType> {
        self.ltypes.iter().chain(&self.rtypes).copied().collect()
    }

    fn keeps_left(&self) -> bool {
        matches!(self.spec.kind, JoinKind::Left | JoinKind::Full)
    }

    fn probe(&mut self, lb: &Batch) -> Result<Batch> {
        let nl = lb.rows;
        let nr = self.right.rows;
        let mut matched_left = vec![false; nl];
        let mut parts: Vec<Batch> = Vec::new();

        let lkeys = self.spec.left_keys.iter().map(|k| eval(k, lb)).collect::<Result<Vec<_>>>()?;
        let hashes = if lkeys.is_empty() { Vec::new() } else { hash_rows(&lkeys, nl) };
        let step = if lkeys.is_empty() { (MAX_PAIRS / nr.max(1)).max(1) } else { nl.max(1) };

        let mut start = 0;
        while start < nl {
            let end = (start + step).min(nl);
            let (mut li, mut ri) = (Vec::new(), Vec::new());
            for l in start..end {
                if lkeys.is_empty() {
                    for r in 0..nr {
                        li.push(l);
                        ri.push(r);
                    }
                    continue;
                }
                if lkeys.iter().any(|k| k.is_null(l)) {
                    continue;
                }
                let mut r = self.heads.get(&hashes[l]).copied().unwrap_or(NONE);
                while r != NONE {
                    if lkeys.iter().zip(&self.rkeys).all(|(a, b)| a.eq_at(l, b, r)) {
                        li.push(l);
                        ri.push(r);
                    }
                    r = self.chain[r];
                }
            }
            let mut pairs = Batch {
                cols: lb.cols.iter().map(|c| Arc::new(c.take(&li))).chain(self.right.cols.iter().map(|c| Arc::new(c.take(&ri)))).collect(),
                rows: li.len(),
            };
            if let Some(res) = &self.spec.residual {
                let mask = eval(res, &pairs)?.truth_mask();
                let mut k = 0;
                for (l, r) in li.iter().zip(&ri) {
                    if mask[k] {
                        matched_left[*l] = true;
                        self.matched_right[*r] = true;
                    }
                    k += 1;
                }
                pairs = pairs.filter(&mask);
            } else {
                for (l, r) in li.iter().zip(&ri) {
                    matched_left[*l] = true;
                    self.matched_right[*r] = true;
                }
            }
            parts.push(pairs);
            start = end;
        }

        if self.keeps_left() {
            let miss: Vec<usize> = (0..nl).filter(|i| !matched_left[*i]).collect();
            if !miss.is_empty() {
                let nulls = vec![None; miss.len()];
                parts.push(Batch {
                    cols: lb
                        .cols
                        .iter()
                        .map(|c| Arc::new(c.take(&miss)))
                        .chain(self.right.cols.iter().map(|c| Arc::new(c.take_opt(&nulls))))
                        .collect(),
                    rows: miss.len(),
                });
            }
        }
        Ok(Batch::concat(&self.types(), parts))
    }

    fn unmatched_right(&self) -> Batch {
        let miss: Vec<usize> = (0..self.right.rows).filter(|i| !self.matched_right[*i]).collect();
        let nulls = vec![None; miss.len()];
        Batch {
            cols: self
                .ltypes
                .iter()
                .map(|t| Arc::new(Column::new(*t).take_opt(&nulls)))
                .chain(self.right.cols.iter().map(|c| Arc::new(c.take(&miss))))
                .collect(),
            rows: miss.len(),
        }
    }
}

impl Iterator for HashJoin {
    type Item = Result<Batch>;
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if !self.left_done {
                match self.left.next() {
                    Some(Err(e)) => return Some(Err(e)),
                    Some(Ok(lb)) => match self.probe(&lb) {
                        Ok(b) if b.rows > 0 => return Some(Ok(b)),
                        Ok(_) => continue,
                        Err(e) => return Some(Err(e)),
                    },
                    None => self.left_done = true,
                }
            } else if !self.tail_done {
                self.tail_done = true;
                if matches!(self.spec.kind, JoinKind::Right | JoinKind::Full) {
                    let b = self.unmatched_right();
                    if b.rows > 0 {
                        return Some(Ok(b));
                    }
                }
            } else {
                return None;
            }
        }
    }
}

