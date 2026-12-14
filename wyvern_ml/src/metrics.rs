//! Metrics: regression, classification (from probabilities) and clustering.

use crate::error::*;
use crate::learner::Pred;
use crate::mat::Mat;
use crate::model::TaskKind;
use crate::target::Truth;
use crate::util::argmax;
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use wyvern_parse::ml::Metric;

pub fn defaults(task: TaskKind) -> Vec<Metric> {
    match task {
        TaskKind::Regression => vec![Metric::Rmse, Metric::Mae, Metric::R2],
        TaskKind::Binary => vec![Metric::LogLoss, Metric::Auc, Metric::Accuracy, Metric::F1],
        TaskKind::Multiclass => vec![Metric::LogLoss, Metric::Accuracy, Metric::F1],
    }
}

/// Named metric values for a supervised prediction.
pub fn evaluate_supervised(pred: &Pred, truth: &Truth, list: &[Metric]) -> Result<Vec<(String, f64)>> {
    list.iter()
        .map(|&m| {
            let v = match (pred, truth) {
                (Pred::Values(p), Truth::Reg(y)) => regression(m, y, p)?,
                (Pred::Proba { k, p }, Truth::Cls(y)) => classification(m, y, p, *k)?,
                _ => return invalid("prediction type does not match the target type"),
            };
            Ok((m.as_str().to_string(), v))
        })
        .collect()
}

fn regression(m: Metric, y: &[f64], p: &[f64]) -> Result<f64> {
    if y.is_empty() {
        return invalid("no rows to evaluate");
    }
    let n = y.len() as f64;
    let pairs = || y.iter().zip(p);
    Ok(match m {
        Metric::Mae => pairs().map(|(a, b)| (a - b).abs()).sum::<f64>() / n,
        Metric::Mse => pairs().map(|(a, b)| (a - b).powi(2)).sum::<f64>() / n,
        Metric::Rmse => (pairs().map(|(a, b)| (a - b).powi(2)).sum::<f64>() / n).sqrt(),
        Metric::R2 => {
            let mean = y.iter().sum::<f64>() / n;
            let tot: f64 = y.iter().map(|a| (a - mean).powi(2)).sum();
            if tot == 0.0 { 0.0 } else { 1.0 - pairs().map(|(a, b)| (a - b).powi(2)).sum::<f64>() / tot }
        }
        Metric::Mape => pairs().map(|(a, b)| (a - b).abs() / a.abs().max(1e-9)).sum::<f64>() / n,
        Metric::Smape => {
            pairs().map(|(a, b)| { let d = a.abs() + b.abs(); if d == 0.0 { 0.0 } else { 2.0 * (a - b).abs() / d } }).sum::<f64>() / n
        }
        o => return invalid(format!("metric `{}` is not defined for regression", o.as_str())),
    })
}

fn classification(m: Metric, y: &[usize], proba: &[f64], k: usize) -> Result<f64> {
    let n = y.len();
    if n == 0 {
        return invalid("no rows to evaluate");
    }
    let pred: Vec<usize> = (0..n).map(|i| argmax(&proba[i * k..(i + 1) * k])).collect();
    Ok(match m {
        Metric::Accuracy => y.iter().zip(&pred).filter(|(a, b)| a == b).count() as f64 / n as f64,
        Metric::Precision | Metric::Recall | Metric::F1 => prf(m, y, &pred, k),
        Metric::LogLoss => -(0..n).map(|i| proba[i * k + y[i]].max(1e-15).ln()).sum::<f64>() / n as f64,
        Metric::Auc | Metric::AucPr => {
            if k != 2 {
                return unsupported("AUC for multiclass targets");
            }
            let s: Vec<f64> = (0..n).map(|i| proba[i * 2 + 1]).collect();
            if m == Metric::Auc { auc(y, &s)? } else { average_precision(y, &s)? }
        }
        o => return invalid(format!("metric `{}` is not defined for classification", o.as_str())),
    })
}

/// Binary: positive class = 1. Multiclass: macro average.
fn prf(m: Metric, y: &[usize], pred: &[usize], k: usize) -> f64 {
    let one = |c: usize| {
        let (mut tp, mut fp, mut fneg) = (0.0, 0.0, 0.0);
        for (&a, &b) in y.iter().zip(pred) {
            match (a == c, b == c) {
                (true, true) => tp += 1.0,
                (false, true) => fp += 1.0,
                (true, false) => fneg += 1.0,
                _ => {}
            }
        }
        let p = if tp + fp > 0.0 { tp / (tp + fp) } else { 0.0 };
        let r = if tp + fneg > 0.0 { tp / (tp + fneg) } else { 0.0 };
        match m {
            Metric::Precision => p,
            Metric::Recall => r,
            _ => if p + r > 0.0 { 2.0 * p * r / (p + r) } else { 0.0 },
        }
    };
    if k == 2 {
        return one(1);
    }
    let present: Vec<usize> = (0..k).filter(|c| y.contains(c)).collect();
    present.iter().map(|&c| one(c)).sum::<f64>() / present.len().max(1) as f64
}

/// Mann-Whitney AUC with tie-averaged ranks, O(n log n).
fn auc(y: &[usize], s: &[f64]) -> Result<f64> {
    let (np, nn) = (y.iter().filter(|&&c| c == 1).count() as f64, y.iter().filter(|&&c| c == 0).count() as f64);
    if np == 0.0 || nn == 0.0 {
        return invalid("AUC needs both classes in the evaluation data");
    }
    let mut idx: Vec<usize> = (0..y.len()).collect();
    idx.sort_by(|&a, &b| s[a].total_cmp(&s[b]));
    let mut rank_sum = 0.0;
    let mut i = 0;
    while i < idx.len() {
        let mut j = i;
        while j + 1 < idx.len() && s[idx[j + 1]] == s[idx[i]] {
            j += 1;
        }
        let avg = (i + j) as f64 / 2.0 + 1.0;
        rank_sum += idx[i..=j].iter().filter(|&&r| y[r] == 1).count() as f64 * avg;
        i = j + 1;
    }
    Ok((rank_sum - np * (np + 1.0) / 2.0) / (np * nn))
}

fn average_precision(y: &[usize], s: &[f64]) -> Result<f64> {
    let np = y.iter().filter(|&&c| c == 1).count() as f64;
    if np == 0.0 {
        return invalid("AUC-PR needs positive rows in the evaluation data");
    }
    let mut idx: Vec<usize> = (0..y.len()).collect();
    idx.sort_by(|&a, &b| s[b].total_cmp(&s[a]));
    let (mut tp, mut ap) = (0.0, 0.0);
    for (rank, &i) in idx.iter().enumerate() {
        if y[i] == 1 {
            tp += 1.0;
            ap += tp / (rank + 1) as f64;
        }
    }
    Ok(ap / np)
}

// ------------------------------------------------------------------ clustering
/// `labels < 0` = noise (ignored).
pub fn cluster(m: Metric, x: &Mat, labels: &[i64]) -> Result<f64> {
    match m {
        Metric::Silhouette => silhouette(x, labels),
        Metric::Inertia => inertia(x, labels),
        Metric::DaviesBouldin => davies_bouldin(x, labels),
        o => invalid(format!("metric `{}` is not defined for clustering", o.as_str())),
    }
}

fn centroids(x: &Mat, labels: &[i64]) -> BTreeMap<i64, (Vec<f64>, usize)> {
    let d = x.cols();
    let mut m: BTreeMap<i64, (Vec<f64>, usize)> = BTreeMap::new();
    for (i, &l) in labels.iter().enumerate() {
        if l < 0 {
            continue;
        }
        let e = m.entry(l).or_insert_with(|| (vec![0.0; d], 0));
        for j in 0..d {
            e.0[j] += x.col(j)[i];
        }
        e.1 += 1;
    }
    for (c, n) in m.values_mut() {
        c.iter_mut().for_each(|v| *v /= *n as f64);
    }
    m
}

fn euclid(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(p, q)| (p - q) * (p - q)).sum::<f64>().sqrt()
}

fn row(x: &Mat, i: usize) -> Vec<f64> {
    (0..x.cols()).map(|j| x.col(j)[i]).collect()
}

fn inertia(x: &Mat, labels: &[i64]) -> Result<f64> {
    let cents = centroids(x, labels);
    Ok((0..x.rows)
        .filter(|&i| labels[i] >= 0)
        .map(|i| euclid(&row(x, i), &cents[&labels[i]].0).powi(2))
        .sum())
}

fn davies_bouldin(x: &Mat, labels: &[i64]) -> Result<f64> {
    let cents = centroids(x, labels);
    if cents.len() < 2 {
        return invalid("Davies-Bouldin needs at least 2 clusters");
    }
    let mut scatter: BTreeMap<i64, f64> = BTreeMap::new();
    for i in (0..x.rows).filter(|&i| labels[i] >= 0) {
        *scatter.entry(labels[i]).or_default() += euclid(&row(x, i), &cents[&labels[i]].0);
    }
    for (c, s) in scatter.iter_mut() {
        *s /= cents[c].1 as f64;
    }
    let keys: Vec<i64> = cents.keys().copied().collect();
    let total: f64 = keys
        .iter()
        .map(|a| {
            keys.iter()
                .filter(|b| *b != a)
                .map(|b| (scatter[a] + scatter[b]) / euclid(&cents[a].0, &cents[b].0).max(1e-12))
                .fold(0.0, f64::max)
        })
        .sum();
    Ok(total / keys.len() as f64)
}

/// O(s^2) on a deterministic sample of at most 3000 rows, parallel over rows.
fn silhouette(x: &Mat, labels: &[i64]) -> Result<f64> {
    let valid: Vec<usize> = (0..x.rows).filter(|&i| labels[i] >= 0).collect();
    let step = (valid.len() / 3000).max(1);
    let sample: Vec<usize> = valid.into_iter().step_by(step).collect();
    let (m, d) = (sample.len(), x.cols());
    let ks: Vec<i64> = sample.iter().map(|&i| labels[i]).collect::<BTreeSet<_>>().into_iter().collect();
    if ks.len() < 2 {
        return invalid("silhouette needs at least 2 clusters");
    }
    let kpos: HashMap<i64, usize> = ks.iter().enumerate().map(|(p, &k)| (k, p)).collect();
    let mut rows = Vec::with_capacity(m * d);
    for &i in &sample {
        for j in 0..d {
            rows.push(x.col(j)[i]);
        }
    }
    let lab: Vec<usize> = sample.iter().map(|&i| kpos[&labels[i]]).collect();
    let total: f64 = (0..m)
        .into_par_iter()
        .map(|i| {
            let (mut sum, mut cnt) = (vec![0.0; ks.len()], vec![0usize; ks.len()]);
            for j in (0..m).filter(|&j| j != i) {
                sum[lab[j]] += euclid(&rows[i * d..(i + 1) * d], &rows[j * d..(j + 1) * d]);
                cnt[lab[j]] += 1;
            }
            let own = lab[i];
            if cnt[own] == 0 {
                return 0.0;
            }
            let a = sum[own] / cnt[own] as f64;
            let b = (0..ks.len()).filter(|&c| c != own && cnt[c] > 0).map(|c| sum[c] / cnt[c] as f64).fold(f64::INFINITY, f64::min);
            (b - a) / a.max(b).max(1e-12)
        })
        .sum();
    Ok(total / m as f64)
}

