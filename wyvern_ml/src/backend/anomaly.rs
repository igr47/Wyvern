//! Anomaly detection implemented in-crate (no ready-made linfa version):
//! isolation forest (rayon-parallel build + score) and z-score / robust MAD.
//! Scores are normalised to [0, 1], higher = more anomalous.
//! LOF and one-class SVM are registered but not implemented yet.

use crate::error::*;
use crate::mat::Mat;
use crate::model::AnomalyCfg;
use crate::params::Params;
use crate::util::{mean, quantile, rng, sorted_finite, std_dev};
use rand::Rng;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use wyvern_parse::ml::{Algorithm, AnomalySpec};

// ------------------------------------------------------------------ z-score
#[derive(Serialize, Deserialize)]
pub struct ZScore {
    center: Vec<f64>,
    spread: Vec<f64>,
    threshold: f64,
}

pub fn fit_zscore(x: &Mat, p: &Params) -> Result<ZScore> {
    let robust = p.bool(&["robust"], false)?;
    let threshold = p.f64(&["threshold"], if robust { 3.5 } else { 3.0 })?;
    let (mut center, mut spread) = (vec![], vec![]);
    for j in 0..x.cols() {
        let s = sorted_finite(x.col(j));
        let (c, sp) = if robust {
            let med = quantile(&s, 0.5);
            let mut dev: Vec<f64> = s.iter().map(|v| (v - med).abs()).collect();
            dev.sort_by(f64::total_cmp);
            (med, quantile(&dev, 0.5) * 1.4826)
        } else {
            (mean(&s), std_dev(&s))
        };
        center.push(if c.is_nan() { 0.0 } else { c });
        spread.push(if sp.is_finite() && sp > 0.0 { sp } else { 1.0 });
    }
    Ok(ZScore { center, spread, threshold })
}

impl ZScore {
    /// `z / (z + threshold)`: exactly 0.5 at the threshold.
    pub fn score(&self, x: &Mat) -> Vec<f64> {
        let mut z = vec![0.0f64; x.rows];
        for j in 0..x.cols() {
            let (c, s) = (self.center[j], self.spread[j]);
            for (acc, &v) in z.iter_mut().zip(x.col(j)) {
                let a = ((v - c) / s).abs();
                if a.is_finite() && a > *acc {
                    *acc = a;
                }
            }
        }
        z.into_iter().map(|v| v / (v + self.threshold)).collect()
    }
}

// --------------------------------------------------------- isolation forest
#[derive(Serialize, Deserialize, Clone, Copy)]
struct Node {
    feat: u32,
    split: f64,
    /// 0 = leaf (the root is never a child)
    left: u32,
    right: u32,
    size: u32,
}

#[derive(Serialize, Deserialize)]
struct Tree {
    nodes: Vec<Node>,
}

#[derive(Serialize, Deserialize)]
pub struct Forest {
    trees: Vec<Tree>,
    psi: usize,
}

fn c_factor(n: f64) -> f64 {
    if n <= 1.0 { 0.0 } else if n <= 2.0 { 1.0 } else { 2.0 * ((n - 1.0).ln() + 0.577_215_664_9) - 2.0 * (n - 1.0) / n }
}

fn partition(idx: &mut [usize], pred: impl Fn(usize) -> bool) -> usize {
    let mut m = 0;
    for i in 0..idx.len() {
        if pred(idx[i]) {
            idx.swap(i, m);
            m += 1;
        }
    }
    m
}

fn grow(nodes: &mut Vec<Node>, x: &Mat, idx: &mut [usize], depth: usize, max_depth: usize, r: &mut impl Rng) -> u32 {
    let id = nodes.len();
    nodes.push(Node { feat: 0, split: 0.0, left: 0, right: 0, size: idx.len() as u32 });
    if depth >= max_depth || idx.len() <= 1 {
        return id as u32;
    }
    for _ in 0..x.cols() {
        let f = r.gen_range(0..x.cols());
        let col = x.col(f);
        let (lo, hi) = idx.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), &i| (l.min(col[i]), h.max(col[i])));
        if hi > lo {
            let s = r.gen_range(lo..hi);
            let mid = partition(idx, |i| col[i] < s);
            if mid == 0 || mid == idx.len() {
                continue;
            }
            let size = idx.len() as u32;
            let (l, rt) = idx.split_at_mut(mid);
            let left = grow(nodes, x, l, depth + 1, max_depth, r);
            let right = grow(nodes, x, rt, depth + 1, max_depth, r);
            nodes[id] = Node { feat: f as u32, split: s, left, right, size };
            break;
        }
    }
    id as u32
}

pub fn fit_forest(x: &Mat, p: &Params, seed: u64) -> Result<Forest> {
    x.ensure_finite()?;
    if x.rows < 2 {
        return invalid("isolation forest needs at least 2 rows");
    }
    let trees = p.usize(&["trees", "n_estimators"], 100)?;
    let psi = p.usize(&["sample_size"], 256)?.clamp(2, x.rows);
    let max_depth = p.usize(&["max_depth"], (psi as f64).log2().ceil() as usize)?;
    let built: Vec<Tree> = (0..trees)
        .into_par_iter()
        .map(|t| {
            let mut r = rng(seed.wrapping_add(t as u64));
            let mut idx = rand::seq::index::sample(&mut r, x.rows, psi).into_vec();
            let mut nodes = Vec::new();
            grow(&mut nodes, x, &mut idx, 0, max_depth, &mut r);
            Tree { nodes }
        })
        .collect();
    Ok(Forest { trees: built, psi })
}

impl Tree {
    fn path(&self, x: &Mat, i: usize) -> f64 {
        let (mut id, mut depth) = (0usize, 0.0);
        loop {
            let n = &self.nodes[id];
            if n.left == 0 {
                return depth + c_factor(n.size as f64);
            }
            id = if x.col(n.feat as usize)[i] < n.split { n.left as usize } else { n.right as usize };
            depth += 1.0;
        }
    }
}

impl Forest {
    pub fn score(&self, x: &Mat) -> Vec<f64> {
        let norm = c_factor(self.psi as f64);
        let t = self.trees.len() as f64;
        (0..x.rows)
            .into_par_iter()
            .map(|i| 2f64.powf(-(self.trees.iter().map(|tr| tr.path(x, i)).sum::<f64>() / t) / norm))
            .collect()
    }
}

// ------------------------------------------------------------------- cutoff
/// Flag threshold: the `1 - contamination` quantile of the training scores
/// (default 5%; z-score defaults to its natural 0.5 = "beyond the threshold").
pub fn make_cfg(algo: Algorithm, scores: &[f64], spec: &AnomalySpec<'_>, p: &Params) -> Result<AnomalyCfg> {
    let contamination = spec.contamination.or(p.opt_f64(&["contamination"])?);
    let sorted = sorted_finite(scores);
    let cutoff = match (contamination, algo) {
        (Some(c), _) => quantile(&sorted, 1.0 - c),
        (None, Algorithm::ZScore) => 0.5,
        (None, _) => quantile(&sorted, 0.95),
    };
    Ok(AnomalyCfg {
        cutoff,
        tag: spec.tag.as_ref().map(|t| t.to_string()),
        severity: spec.severity.iter().map(|(n, t)| (n.to_string(), *t)).collect(),
    })
}

