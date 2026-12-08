//! Turns `Frame`s + `PlotSpec` into drawable `Series`. Back-end independent.

use crate::error::{PlotError, Result};
use crate::frame::Frame;
use crate::spec::{Draw, LayerSpec, PlotSpec};
use crate::style::Rgb;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use wyvern_parse::ast::{Channel, FeatureKind};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Data {
    /// `s` = bubble sizes (empty otherwise). `cats` = x labels when x was text.
    Xy { x: Vec<f64>, y: Vec<f64>, s: Vec<f64>, cats: Vec<String> },
    Candles { t: Vec<f64>, o: Vec<f64>, h: Vec<f64>, l: Vec<f64>, c: Vec<f64> },
    Hist { lo: f64, width: f64, counts: Vec<f64> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Series {
    pub name: String,
    pub draw: Draw,
    pub secondary: bool,
    pub color: Rgb,
    pub width: f32,
    pub opacity: f32,
    pub size: f32,
    /// Panel (FACET) and frame (ANIMATE) keys; empty when unused.
    pub facet: String,
    pub frame: String,
    pub data: Data,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Prepared {
    pub series: Vec<Series>,
    pub x_time: bool,
}

impl Prepared {
    /// Cheap change detector for real-time polling: one tuple per series.
    pub fn fingerprint(&self) -> Vec<(usize, u64, u64)> {
        self.series
            .iter()
            .map(|s| match &s.data {
                Data::Xy { x, y, .. } => (x.len(), x.last().map_or(0, |v| v.to_bits()), y.last().map_or(0, |v| v.to_bits())),
                Data::Candles { t, c, .. } => (t.len(), t.last().map_or(0, |v| v.to_bits()), c.last().map_or(0, |v| v.to_bits())),
                Data::Hist { counts, .. } => (counts.len(), counts.iter().sum::<f64>().to_bits(), 0),
            })
            .collect()
    }

    /// Min/max decimation of long sorted lines down to about `target` points.
    /// Keeps every spike (unlike stride sampling) and is O(n).
    pub fn decimate(&mut self, target: usize) {
        for s in &mut self.series {
            if !matches!(s.draw, Draw::Line | Draw::Step | Draw::Area) {
                continue;
            }
            if let Data::Xy { x, y, s: sz, .. } = &mut s.data {
                if sz.is_empty() && x.len() > target && x.windows(2).all(|w| w[0] <= w[1]) {
                    let (nx, ny) = minmax_decimate(x, y, target);
                    *x = nx;
                    *y = ny;
                }
            }
        }
    }
}

pub fn minmax_decimate(x: &[f64], y: &[f64], target: usize) -> (Vec<f64>, Vec<f64>) {
    let n = x.len();
    if n <= target || target < 8 {
        return (x.to_vec(), y.to_vec());
    }
    let buckets = target / 2 - 1;
    let inner = n - 2;
    let (mut ox, mut oy) = (Vec::with_capacity(target + 2), Vec::with_capacity(target + 2));
    ox.push(x[0]);
    oy.push(y[0]);
    for b in 0..buckets {
        let (s, e) = (1 + b * inner / buckets, 1 + (b + 1) * inner / buckets);
        if s >= e {
            continue;
        }
        let (mut lo, mut hi) = (s, s);
        for i in s..e {
            if y[i] < y[lo] {
                lo = i;
            }
            if y[i] > y[hi] {
                hi = i;
            }
        }
        let (a, c) = if lo < hi { (lo, hi) } else { (hi, lo) };
        ox.push(x[a]);
        oy.push(y[a]);
        if c != a {
            ox.push(x[c]);
            oy.push(y[c]);
        }
    }
    ox.push(x[n - 1]);
    oy.push(y[n - 1]);
    (ox, oy)
}

pub fn prepare(spec: &PlotSpec, frames: &[Frame], decimate_to: usize) -> Result<Prepared> {
    let mut series = Vec::new();
    let mut colors = ColorBook::default();
    let mut x_time = false;
    for (li, l) in spec.layers.iter().enumerate() {
        let f = frames.get(l.source).ok_or_else(|| PlotError::Data(format!("missing data for source {}", l.source)))?;
        x_time |= build_layer(spec, li, l, f, &mut colors, &mut series)?;
    }
    if spec.realtime {
        crate::rt::postprocess(&spec.rt, &mut series);
    }
    let mut p = Prepared { series, x_time };
    p.decimate(decimate_to);
    Ok(p)
}

// ------------------------------------------------------------------ layers
#[derive(Default)]
struct ColorBook {
    seen: Vec<((usize, String, usize), Rgb)>,
    next: usize,
}
impl ColorBook {
    fn get(&mut self, palette: &[Rgb], key: (usize, String, usize)) -> Rgb {
        if let Some((_, c)) = self.seen.iter().find(|(k, _)| *k == key) {
            return *c;
        }
        let c = palette[self.next % palette.len()];
        self.next += 1;
        self.seen.push((key, c));
        c
    }
}

struct Group {
    split: String,
    facet: String,
    frame: String,
    rows: Option<Vec<usize>>, // None = every row (no index copy on the common path)
}

fn partition(f: &Frame, split: Option<usize>, facet: Option<usize>, anim: Option<usize>) -> Vec<Group> {
    if split.is_none() && facet.is_none() && anim.is_none() {
        return vec![Group { split: String::new(), facet: String::new(), frame: String::new(), rows: None }];
    }
    let t = |c: Option<usize>| c.map(|i| f.texts(i));
    let (ts, tf, ta) = (t(split), t(facet), t(anim));
    let mut index: HashMap<(String, String, String), usize> = HashMap::new();
    let mut groups: Vec<Group> = Vec::new();
    for r in 0..f.rows {
        let key = (
            ts.as_ref().map_or(String::new(), |v| v[r].clone()),
            tf.as_ref().map_or(String::new(), |v| v[r].clone()),
            ta.as_ref().map_or(String::new(), |v| v[r].clone()),
        );
        let i = *index.entry(key.clone()).or_insert_with(|| {
            groups.push(Group { split: key.0.clone(), facet: key.1.clone(), frame: key.2.clone(), rows: Some(Vec::new()) });
            groups.len() - 1
        });
        if let Some(rows) = &mut groups[i].rows {
            rows.push(r);
        }
    }
    groups
}

fn take(v: &[f64], rows: &Option<Vec<usize>>) -> Vec<f64> {
    match rows {
        None => v.to_vec(),
        Some(r) => r.iter().map(|&i| v[i]).collect(),
    }
}

fn retain_mask(v: &mut Vec<f64>, keep: &[bool]) {
    let mut i = 0;
    v.retain(|_| {
        let k = keep[i];
        i += 1;
        k
    });
}

fn clean_xy(x: &mut Vec<f64>, y: &mut Vec<f64>, s: &mut Vec<f64>) {
    let keep: Vec<bool> = x.iter().zip(y.iter()).map(|(a, b)| a.is_finite() && b.is_finite()).collect();
    if keep.iter().all(|k| *k) {
        return;
    }
    retain_mask(x, &keep);
    retain_mask(y, &keep);
    if !s.is_empty() {
        retain_mask(s, &keep);
    }
}

fn mk(l: &LayerSpec, name: String, color: Rgb, g: &Group, data: Data) -> Series {
    Series {
        name,
        draw: l.draw,
        secondary: l.secondary,
        color,
        width: l.style.width,
        opacity: l.style.opacity,
        size: l.style.size,
        facet: g.facet.clone(),
        frame: g.frame.clone(),
        data,
    }
}

/// Returns whether the x axis is a time axis.
fn build_layer(spec: &PlotSpec, li: usize, l: &LayerSpec, f: &Frame, colors: &mut ColorBook, out: &mut Vec<Series>) -> Result<bool> {
    let pick = |ch: Channel| -> Result<Vec<usize>> { l.cols(ch).map(|s| f.resolve(s)).collect() };
    let first = |v: Vec<usize>| v.first().copied();
    let split = first(pick(Channel::Split)?).or(first(pick(Channel::Color)?));
    let facet = spec.facet.as_ref().map(|s| f.resolve(s)).transpose()?;
    let anim = spec.animate.as_ref().map(|s| f.resolve(s)).transpose()?;
    let groups = partition(f, split, facet, anim);
    let palette = &spec.view.palette;
    let color_of = |colors: &mut ColorBook, g: &Group, yc: usize| l.style.color.unwrap_or_else(|| colors.get(palette, (li, g.split.clone(), yc)));
    let xcol = first(pick(Channel::X)?).or(first(pick(Channel::Time)?));
    let before = out.len();
    let x_time;

    match l.draw {
        Draw::Histogram => {
            let col = xcol.or(first(pick(Channel::Y)?)).or_else(|| (0..f.names.len()).find(|&i| f.is_numeric(i)));
            let col = col.ok_or_else(|| PlotError::Data("histogram needs a numeric column (X <col>)".into()))?;
            let v = f.f64s(col);
            let finite = || v.iter().copied().filter(|a| a.is_finite());
            let (lo, hi) = finite().fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| (a.min(x), b.max(x)));
            if !lo.is_finite() {
                return Err(PlotError::Data(format!("column `{}` has no numeric values", f.names[col])));
            }
            let n = finite().count();
            let bins = l.style.bins.unwrap_or(((n as f64).log2().ceil() as usize + 1).clamp(5, 100));
            let width = if hi > lo { (hi - lo) / bins as f64 } else { 1.0 };
            for g in &groups {
                let mut counts = vec![0.0; bins];
                let mut add = |x: f64| {
                    if x.is_finite() {
                        counts[(((x - lo) / width) as usize).min(bins - 1)] += 1.0;
                    }
                };
                match &g.rows {
                    None => v.iter().for_each(|x| add(*x)),
                    Some(r) => r.iter().for_each(|&i| add(v[i])),
                }
                let name = if !g.split.is_empty() { g.split.clone() } else { l.names.first().cloned().unwrap_or_else(|| f.names[col].clone()) };
                let c = color_of(colors, g, col);
                out.push(mk(l, name, c, g, Data::Hist { lo, width, counts }));
            }
            x_time = false;
        }

        Draw::Candles | Draw::Ohlc => {
            let (o, h, lw, c) = (first(pick(Channel::Open)?), first(pick(Channel::High)?), first(pick(Channel::Low)?), first(pick(Channel::Close)?));
            let tcol = xcol.ok_or_else(|| PlotError::Data("candles need a time column: TIME <col> (or X <col>)".into()))?;
            let tick = first(pick(Channel::Y)?);
            let (ov, hv, lv, cv) = match (o, h, lw, c, tick) {
                (Some(o), Some(h), Some(l2), Some(c), _) => (f.f64s(o), f.f64s(h), f.f64s(l2), f.f64s(c)),
                (_, _, _, _, Some(y)) if spec.rt.bucket.is_some() => {
                    let v = f.f64s(y);
                    (v.clone(), v.clone(), v.clone(), v)
                }
                _ => return Err(PlotError::Data("candles need OPEN, HIGH, LOW and CLOSE columns (or, in PLOT REALTIME, `Y price` plus `INTERVAL <duration>` to build them from ticks)".into())),
            };
            let tv = f.f64s(tcol);
            for g in &groups {
                let (mut t, mut o2, mut h2, mut l2, mut c2) = (take(&tv, &g.rows), take(&ov, &g.rows), take(&hv, &g.rows), take(&lv, &g.rows), take(&cv, &g.rows));
                let keep: Vec<bool> = (0..t.len()).map(|i| [t[i], o2[i], h2[i], l2[i], c2[i]].iter().all(|v| v.is_finite())).collect();
                for v in [&mut t, &mut o2, &mut h2, &mut l2, &mut c2] {
                    retain_mask(v, &keep);
                }
                if spec.realtime {
                    if let Some(b) = spec.rt.bucket {
                        (t, o2, h2, l2, c2) = bucket_ohlc(&t, &o2, &h2, &l2, &c2, b);
                    }
                }
                let name = l.names.first().cloned().unwrap_or_else(|| if g.split.is_empty() { "price".into() } else { g.split.clone() });
                out.push(mk(l, name, crate::style::GAIN, g, Data::Candles { t, o: o2, h: h2, l: l2, c: c2 }));
            }
            x_time = f.is_time(tcol);
        }

        _ => {
            let mut ys = pick(Channel::Y)?;
            if ys.is_empty() {
                ys = pick(Channel::Value)?;
            }
            let size = first(pick(Channel::Size)?);
            let x = xcol.or_else(|| if ys.is_empty() && f.names.len() > 1 { Some(0) } else { None });
            if ys.is_empty() {
                let skip: Vec<usize> = [x, split, facet, anim, size].into_iter().flatten().collect();
                ys = (0..f.names.len()).filter(|i| !skip.contains(i) && f.is_numeric(*i)).collect();
            }
            if ys.is_empty() {
                return Err(PlotError::Data(format!("no numeric column to plot in ({}); name one with `Y <col>`", f.names.join(", "))));
            }
            // x values: numbers, epoch seconds, row numbers, or category indices for text
            let (xv, cats): (Vec<f64>, Vec<String>) = match x {
                Some(i) if !f.is_numeric(i) && !f.is_time(i) => {
                    let mut order: Vec<String> = Vec::new();
                    let mut map: HashMap<String, usize> = HashMap::new();
                    let v = f.texts(i).into_iter().map(|s| *map.entry(s.clone()).or_insert_with(|| { order.push(s.clone()); order.len() - 1 }) as f64).collect();
                    (v, order)
                }
                Some(i) => (f.f64s(i), Vec::new()),
                None => ((0..f.rows).map(|r| r as f64).collect(), Vec::new()),
            };
            let sv = size.map(|i| f.f64s(i));
            for (k, &yc) in ys.iter().enumerate() {
                let yv = f.f64s(yc);
                let base = l.names.get(k).cloned().unwrap_or_else(|| f.names[yc].clone());
                for g in &groups {
                    let name = match (g.split.is_empty(), ys.len() == 1 && l.names.is_empty()) {
                        (true, _) => base.clone(),
                        (false, true) => g.split.clone(),
                        (false, false) => format!("{} · {}", g.split, base),
                    };
                    let (mut gx, mut gy) = (take(&xv, &g.rows), take(&yv, &g.rows));
                    let mut gs = sv.as_ref().map(|s| take(s, &g.rows)).unwrap_or_default();
                    clean_xy(&mut gx, &mut gy, &mut gs);
                    let color = color_of(colors, g, yc);
                    let s = mk(l, name, color, g, Data::Xy { x: gx, y: gy, s: gs, cats: cats.clone() });
                    for (kind, args) in &l.features {
                        if let Some(d) = derive(*kind, args, &s) {
                            out.push(d);
                        }
                    }
                    out.push(s);
                }
            }
            x_time = x.map_or(false, |i| f.is_time(i));
        }
    }
    if out.len() == before {
        return Err(PlotError::Data("layer produced no series (empty result?)".into()));
    }
    Ok(x_time)
}

// ---------------------------------------------------------------- candles
/// Aggregates (sorted-by-time) rows into fixed-width candles: first open, max high,
/// min low, last close. Ticks are the special case o = h = l = c.
pub fn bucket_ohlc(t: &[f64], o: &[f64], h: &[f64], l: &[f64], c: &[f64], width: f64) -> (Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>, Vec<f64>) {
    let (mut ot, mut oo, mut oh, mut ol, mut oc) = (vec![], vec![], vec![], vec![], vec![]);
    let key = |i: usize| (t[i] / width).floor() as i64;
    let mut i = 0;
    while i < t.len() {
        let k = key(i);
        let (mut hi, mut lo, mut j) = (h[i], l[i], i + 1);
        while j < t.len() && key(j) == k {
            hi = hi.max(h[j]);
            lo = lo.min(l[j]);
            j += 1;
        }
        ot.push((k as f64 + 0.5) * width);
        oo.push(o[i]);
        oh.push(hi);
        ol.push(lo);
        oc.push(c[j - 1]);
        i = j;
    }
    (ot, oo, oh, ol, oc)
}

// --------------------------------------------------------------- features
fn derive(kind: FeatureKind, args: &[f64], s: &Series) -> Option<Series> {
    use FeatureKind::*;
    let Data::Xy { x, y, .. } = &s.data else { return None };
    if x.is_empty() || !matches!(s.draw, Draw::Line | Draw::Step | Draw::Scatter | Draw::Bubble | Draw::Bar | Draw::Area) {
        return None;
    }
    let n = args.first().map(|v| v.max(1.0) as usize);
    let (suffix, nx, ny): (String, Vec<f64>, Vec<f64>) = match kind {
        Trend | Regression => {
            let (a, b) = ols(x, y)?;
            let (lo, hi) = x.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(*v), h.max(*v)));
            ("trend".into(), vec![lo, hi], vec![a + b * lo, a + b * hi])
        }
        MovingAverage => {
            let n = n.unwrap_or(5);
            (format!("MA({n})"), x.clone(), sma(y, n))
        }
        Ema => {
            let n = n.unwrap_or(10);
            let alpha = 2.0 / (n as f64 + 1.0);
            let mut prev = y[0];
            (format!("EMA({n})"), x.clone(), y.iter().map(|v| { prev += alpha * (v - prev); prev }).collect())
        }
        Cumulative => {
            let mut acc = 0.0;
            ("cumulative".into(), x.clone(), y.iter().map(|v| { acc += v; acc }).collect())
        }
        MeanLine => {
            let m = y.iter().sum::<f64>() / y.len() as f64;
            ("mean".into(), vec![x[0], x[x.len() - 1]], vec![m, m])
        }
        MedianLine => {
            let mut v = y.clone();
            v.sort_by(|a, b| a.total_cmp(b));
            let m = v[v.len() / 2];
            ("median".into(), vec![x[0], x[x.len() - 1]], vec![m, m])
        }
        _ => return None,
    };
    let mut d = s.clone();
    d.name = format!("{} {}", s.name, suffix);
    d.draw = Draw::Line;
    d.width = s.width.max(1.5);
    d.opacity = 0.85;
    d.data = Data::Xy { x: nx, y: ny, s: vec![], cats: vec![] };
    Some(d)
}

/// Least squares on centred x (numerically stable for epoch-second x values).
fn ols(x: &[f64], y: &[f64]) -> Option<(f64, f64)> {
    let n = x.len() as f64;
    if x.len() < 2 {
        return None;
    }
    let (mx, my) = (x.iter().sum::<f64>() / n, y.iter().sum::<f64>() / n);
    let (mut sxx, mut sxy) = (0.0, 0.0);
    for (a, b) in x.iter().zip(y) {
        sxx += (a - mx) * (a - mx);
        sxy += (a - mx) * (b - my);
    }
    if sxx == 0.0 {
        return None;
    }
    let b = sxy / sxx;
    Some((my - b * mx, b))
}

fn sma(y: &[f64], n: usize) -> Vec<f64> {
    let mut sum = 0.0;
    (0..y.len())
        .map(|i| {
            sum += y[i];
            if i >= n {
                sum -= y[i - n];
            }
            sum / (i + 1).min(n) as f64
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimate_keeps_spikes_and_bounds() {
        let n = 100_000;
        let x: Vec<f64> = (0..n).map(|i| i as f64).collect();
        let mut y: Vec<f64> = (0..n).map(|i| (i as f64 / 50.0).sin()).collect();
        y[54_321] = 99.0; // a lone spike must survive
        let (dx, dy) = minmax_decimate(&x, &y, 2000);
        assert!(dx.len() <= 2002 && dx.len() > 1000, "{}", dx.len());
        assert_eq!((dx[0], dx[dx.len() - 1]), (0.0, (n - 1) as f64));
        assert!(dy.contains(&99.0));
        assert!(dx.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn ticks_bucket_into_candles() {
        // 6 ticks, 10 s buckets: [0..10) has 3, [10..20) has 2, [20..30) has 1
        let t = [1.0, 4.0, 9.0, 11.0, 15.0, 25.0];
        let p = [10.0, 14.0, 9.0, 9.5, 12.0, 20.0];
        let (bt, o, h, l, c) = bucket_ohlc(&t, &p, &p, &p, &p, 10.0);
        assert_eq!(bt, vec![5.0, 15.0, 25.0]);
        assert_eq!(o, vec![10.0, 9.5, 20.0]);
        assert_eq!(h, vec![14.0, 12.0, 20.0]);
        assert_eq!(l, vec![9.0, 9.5, 20.0]);
        assert_eq!(c, vec![9.0, 12.0, 20.0]);
    }

    #[test]
    fn regression_and_moving_average() {
        let x: Vec<f64> = (0..10).map(|i| 1.7e9 + i as f64).collect(); // epoch-sized x: needs centring
        let y: Vec<f64> = x.iter().map(|v| 3.0 + 2.0 * (v - 1.7e9)).collect();
        let (a, b) = ols(&x, &y).unwrap();
        assert!((b - 2.0).abs() < 1e-6 && (a + b * x[0] - 3.0).abs() < 1e-3);
        assert_eq!(sma(&[1.0, 2.0, 3.0, 4.0], 2), vec![1.0, 1.5, 2.5, 3.5]);
    }
}


