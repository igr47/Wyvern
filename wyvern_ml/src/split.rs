//! Train / validation / test index sets for random, stratified, time and group strategies.

use crate::error::*;
use crate::util::rng;
use rand::seq::SliceRandom;
use std::collections::BTreeMap;
use wyvern_parse::ml::{Split, SplitStrategy};

pub struct Indices {
    pub train: Vec<usize>,
    pub valid: Vec<usize>,
    pub test: Vec<usize>,
}

pub struct SplitInput<'a> {
    pub n: usize,
    /// class index per row (stratified)
    pub strat: Option<&'a [usize]>,
    /// group hash per row (group)
    pub group: Option<&'a [u64]>,
    /// row order for `time` (defaults to the source order)
    pub order: Option<&'a [usize]>,
}

pub fn make(spec: &Split<'_>, inp: &SplitInput<'_>, seed: u64) -> Result<Indices> {
    let n = inp.n;
    let n_test = (n as f64 * spec.test).round() as usize;
    let n_valid = ((n as f64 * spec.validation).round() as usize).min(n.saturating_sub(n_test));
    if n_test + n_valid >= n {
        return invalid(format!("SPLIT leaves no training rows ({n} rows available)"));
    }
    let mut r = rng(seed);
    let cut = |mut idx: Vec<usize>| {
        let test = idx.drain(..n_test).collect();
        let valid = idx.drain(..n_valid).collect();
        Indices { train: idx, valid, test }
    };
    Ok(match spec.strategy {
        SplitStrategy::Random => {
            let mut idx: Vec<usize> = (0..n).collect();
            idx.shuffle(&mut r);
            cut(idx)
        }
        SplitStrategy::Time => {
            // chronological: the LAST rows are test, the ones before them validation
            let order: Vec<usize> = inp.order.map(<[usize]>::to_vec).unwrap_or_else(|| (0..n).collect());
            let (t, v) = (n - n_test, n - n_test - n_valid);
            Indices { train: order[..v].to_vec(), valid: order[v..t].to_vec(), test: order[t..].to_vec() }
        }
        SplitStrategy::Stratified => {
            let strat = inp.strat.ok_or_else(|| MlError::Invalid("stratified split needs a classification target".into()))?;
            let mut by: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
            for (i, &c) in strat.iter().enumerate() {
                by.entry(c).or_default().push(i);
            }
            let (mut train, mut valid, mut test) = (vec![], vec![], vec![]);
            for (_, mut rows) in by {
                rows.shuffle(&mut r);
                let t = (rows.len() as f64 * spec.test).round() as usize;
                let v = ((rows.len() as f64 * spec.validation).round() as usize).min(rows.len() - t);
                test.extend(rows.drain(..t));
                valid.extend(rows.drain(..v));
                train.extend(rows);
            }
            train.shuffle(&mut r);
            Indices { train, valid, test }
        }
        SplitStrategy::Group => {
            let g = inp.group.ok_or_else(|| MlError::Invalid("group split needs `group = <column>`".into()))?;
            let mut by: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
            for (i, &h) in g.iter().enumerate() {
                by.entry(h).or_default().push(i);
            }
            let mut groups: Vec<Vec<usize>> = by.into_values().collect();
            groups.shuffle(&mut r);
            let (mut train, mut valid, mut test) = (vec![], vec![], vec![]);
            for rows in groups {
                if test.len() < n_test {
                    test.extend(rows)
                } else if valid.len() < n_valid {
                    valid.extend(rows)
                } else {
                    train.extend(rows)
                }
            }
            if train.is_empty() {
                return invalid("group split left no training rows (too few distinct groups)");
            }
            Indices { train, valid, test }
        }
    })
}

