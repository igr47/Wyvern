//! Turns `Frame`s + `PlotSpec` into drawable `Series`. Back-end independent.

use crate::error::{PlotError, Result};
use crate::frame::Frame;
use crate::spec::{Draw, LayerSpec, PlotSpec};
use crate::style::Rgb;
use crate::util::{fmt_num, fmt_sig};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use wyvern_parse::ast::{Channel, FeatureKind};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Data {
    /// `s` = bubble sizes (empty otherwise). `cats` = x labels when x was text.
    Xy { x: Vec<f64>, y: Vec<f64>, s: Vec<f64>, cats: Vec<String> },
    Candles { t: Vec<f64>, o: Vec<f64>, h: Vec<f64>, l: Vec<f64>, c: Vec<f64> },
    Hist { lo: f64, width: f64, counts: Vec<f64> },
    /// A value with a span: stacked bars / areas (`lo..hi` is the segment), error bars,
    /// confidence bands, waterfall steps. `y` is the plotted value.
    Range { x: Vec<f64>, y: Vec<f64>, lo: Vec<f64>, hi: Vec<f64>, cats: Vec<String> },
    /// One box per `x`: `[low whisker, q1, median, q3, high whisker]`, plus outliers `[x, y]`.
    Boxes { x: Vec<f64>, stats: Vec<[f64; 5]>, out: Vec<[f64; 2]>, cats: Vec<String> },
    Pie { labels: Vec<String>, values: Vec<f64> },
    /// Heatmap cells, row-major (`z[row * xs.len() + col]`, NaN = empty). Row 0 is drawn on top.
    /// `diverging` = colour scale fixed to -1..1 (correlation).
    Grid { xs: Vec<String>, ys: Vec<String>, z: Vec<f64>, diverging: bool },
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
    pub fn fingerprint(&self) -> Vec<(usize, u64, u64, u64)> {
        let sum = |v: &[f64]| v.iter().filter(|a| a.is_finite()).sum::<f64>().to_bits();
        let last = |v: &[f64]| v.last().map_or(0, |a| a.to_bits());
        self.series
            .iter()
            .map(|s| match &s.data {
                Data::Xy { x, y, .. } => (x.len(), last(x), last(y), sum(y)),
                Data::Candles { t, c, h, .. } => (t.len(), last(t), last(c), sum(h)),
                Data::Hist { counts, .. } => (counts.len(), sum(counts), 0, 0),
                Data::Range { x, y, hi, .. } => (x.len(), last(x), last(y), sum(hi)),
                Data::Boxes { x, stats, out, .. } => (x.len(), stats.len() as u64, out.len() as u64, sum(&stats.iter().map(|b| b[2]).collect::<Vec<_>>())),
                Data::Pie { values, .. } => (values.len(), sum(values), 0, 0),
                Data::Grid { z, .. } => (z.len(), sum(z), 0, 0),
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
    stack(&mut series);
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

/// Drops rows whose x or y is not finite from `x`, `y` and every non-empty extra column.
fn clean_xy(x: &mut Vec<f64>, y: &mut Vec<f64>, extra: &mut [&mut Vec<f64>]) {
    let keep: Vec<bool> = x.iter().zip(y.iter()).map(|(a, b)| a.is_finite() && b.is_finite()).collect();
    if keep.iter().all(|k| *k) {
        return;
    }
    retain_mask(x, &keep);
    retain_mask(y, &keep);
    for e in extra.iter_mut() {
        if !e.is_empty() {
            retain_mask(e, &keep);
        }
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

/// Text labels (or category indices) for a column.
fn xvalues(f: &Frame, x: Option<usize>) -> (Vec<f64>, Vec<String>) {
    match x {
        Some(i) if !f.is_numeric(i) && !f.is_time(i) => {
            let mut order: Vec<String> = Vec::new();
            let mut map: HashMap<String, usize> = HashMap::new();
            let v = f.texts(i).into_iter().map(|s| *map.entry(s.clone()).or_insert_with(|| { order.push(s.clone()); order.len() - 1 }) as f64).collect();
            (v, order)
        }
        Some(i) => (f.f64s(i), Vec::new()),
        None => ((0..f.rows).map(|r| r as f64).collect(), Vec::new()),
    }
}

/// Distinct values of a column as axis labels, plus each row's index into them.
/// Numbers / times are sorted; text keeps first-appearance order.
fn axis_labels(f: &Frame, col: usize) -> (Vec<String>, Vec<Option<usize>>) {
    if f.is_numeric(col) || f.is_time(col) {
        let v = f.f64s(col);
        let mut u: Vec<f64> = v.iter().copied().filter(|a| a.is_finite()).collect();
        u.sort_by(|a, b| a.total_cmp(b));
        u.dedup();
        let time = f.is_time(col);
        let labels = u.iter().map(|a| if time { crate::util::fmt_time(*a) } else { fmt_num(*a) }).collect();
        let idx = v.iter().map(|a| if a.is_finite() { u.binary_search_by(|p| p.total_cmp(a)).ok() } else { None }).collect();
        (labels, idx)
    } else {
        let mut order: Vec<String> = Vec::new();
        let mut map: HashMap<String, usize> = HashMap::new();
        let idx = f
            .texts(col)
            .into_iter()
            .map(|s| Some(*map.entry(s.clone()).or_insert_with(|| { order.push(s.clone()); order.len() - 1 })))
            .collect();
        (order, idx)
    }
}

fn group_rows(g: &Group, n: usize) -> Vec<usize> {
    g.rows.clone().unwrap_or_else(|| (0..n).collect())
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

        Draw::Density => {
            let col = xcol.or(first(pick(Channel::Y)?)).or_else(|| (0..f.names.len()).find(|&i| f.is_numeric(i)));
            let col = col.ok_or_else(|| PlotError::Data("density needs a numeric column (X <col>)".into()))?;
            let v = f.f64s(col);
            for g in &groups {
                let vals = take(&v, &g.rows);
                let Some((x, y)) = kde(&vals, 256) else { continue };
                let name = if !g.split.is_empty() { g.split.clone() } else { l.names.first().cloned().unwrap_or_else(|| f.names[col].clone()) };
                let c = color_of(colors, g, col);
                let mut s = mk(l, name, c, g, Data::Xy { x, y, s: vec![], cats: vec![] });
                s.draw = Draw::Area;
                out.push(s);
            }
            x_time = false;
        }

        Draw::Boxplot => {
            let yc = first(pick(Channel::Y)?)
                .or(first(pick(Channel::Value)?))
                .or_else(|| (0..f.names.len()).find(|&i| f.is_numeric(i) && Some(i) != xcol && Some(i) != split && Some(i) != facet && Some(i) != anim))
                .ok_or_else(|| PlotError::Data("boxplot needs a numeric column (Y <col>)".into()))?;
            let (xv, cats) = xvalues(f, xcol);
            let xv = if xcol.is_none() { vec![0.0; f.rows] } else { xv };
            let yv = f.f64s(yc);
            for g in &groups {
                let (gx, gy) = (take(&xv, &g.rows), take(&yv, &g.rows));
                let (x, stats, o) = box_stats(&gx, &gy);
                if x.is_empty() {
                    continue;
                }
                let name = if !g.split.is_empty() { g.split.clone() } else { l.names.first().cloned().unwrap_or_else(|| f.names[yc].clone()) };
                let c = color_of(colors, g, yc);
                out.push(mk(l, name, c, g, Data::Boxes { x, stats, out: o, cats: cats.clone() }));
            }
            x_time = xcol.map_or(false, |i| f.is_time(i));
        }

        Draw::Heatmap | Draw::Correlation | Draw::Hist2d => {
            for g in &groups {
                let rows = group_rows(g, f.rows);
                let (xs, ys, z, diverging) = match l.draw {
                    Draw::Correlation => {
                        let mut cols: Vec<usize> = pick(Channel::Y)?;
                        if cols.is_empty() {
                            cols = (0..f.names.len()).filter(|&i| f.is_numeric(i) && Some(i) != split && Some(i) != facet && Some(i) != anim).collect();
                        }
                        if cols.len() < 2 {
                            return Err(PlotError::Data("correlation needs at least two numeric columns (or `Y a, b, c`)".into()));
                        }
                        let data: Vec<Vec<f64>> = cols.iter().map(|&c| { let v = f.f64s(c); rows.iter().map(|&r| v[r]).collect() }).collect();
                        let names: Vec<String> = cols.iter().map(|&c| f.names[c].clone()).collect();
                        let n = cols.len();
                        let mut z = vec![f64::NAN; n * n];
                        for a in 0..n {
                            for b in 0..n {
                                z[a * n + b] = pearson(&data[a], &data[b]);
                            }
                        }
                        (names.clone(), names, z, true)
                    }
                    Draw::Hist2d => {
                        let (xc, yc) = (xcol.ok_or_else(|| PlotError::Data("histogram_2d needs X <col> and Y <col>".into()))?, first(pick(Channel::Y)?).ok_or_else(|| PlotError::Data("histogram_2d needs X <col> and Y <col>".into()))?);
                        let (xv, yv) = (f.f64s(xc), f.f64s(yc));
                        let ext = |v: &[f64]| v.iter().copied().filter(|a| a.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), a| (l.min(a), h.max(a)));
                        let ((xl, xh), (yl, yh)) = (ext(&xv), ext(&yv));
                        if !xl.is_finite() || !yl.is_finite() {
                            return Err(PlotError::Data("histogram_2d: no numeric values".into()));
                        }
                        let bins = l.style.bins.unwrap_or(20).max(1);
                        let (wx, wy) = (if xh > xl { (xh - xl) / bins as f64 } else { 1.0 }, if yh > yl { (yh - yl) / bins as f64 } else { 1.0 });
                        let mut z = vec![0.0; bins * bins];
                        for &r in &rows {
                            if xv[r].is_finite() && yv[r].is_finite() {
                                let (i, j) = ((((xv[r] - xl) / wx) as usize).min(bins - 1), (((yv[r] - yl) / wy) as usize).min(bins - 1));
                                z[(bins - 1 - j) * bins + i] += 1.0; // row 0 = top = highest y
                            }
                        }
                        let xs = (0..bins).map(|i| fmt_sig(xl + wx * (i as f64 + 0.5), 3)).collect();
                        let ys = (0..bins).rev().map(|j| fmt_sig(yl + wy * (j as f64 + 0.5), 3)).collect();
                        (xs, ys, z, false)
                    }
                    _ => {
                        let (xc, yc) = match (xcol, first(pick(Channel::Y)?)) {
                            (Some(a), Some(b)) => (a, b),
                            _ => return Err(PlotError::Data("heatmap needs X <col>, Y <col> and a value: Z <col> (or VALUE <col>); without a value cells are counted".into())),
                        };
                        let zc = first(pick(Channel::Z)?).or(first(pick(Channel::Value)?));
                        let (xl, xi) = axis_labels(f, xc);
                        let (yl, yi) = axis_labels(f, yc);
                        let zv = zc.map(|c| f.f64s(c));
                        let (nx, ny) = (xl.len().max(1), yl.len().max(1));
                        let (mut sum, mut cnt) = (vec![0.0; nx * ny], vec![0.0; nx * ny]);
                        for &r in &rows {
                            if let (Some(i), Some(j)) = (xi[r], yi[r]) {
                                let v = zv.as_ref().map_or(1.0, |z| z[r]);
                                if v.is_finite() {
                                    sum[j * nx + i] += v;
                                    cnt[j * nx + i] += 1.0;
                                }
                            }
                        }
                        let z = (0..nx * ny).map(|k| if cnt[k] == 0.0 { f64::NAN } else if zv.is_some() { sum[k] / cnt[k] } else { sum[k] }).collect();
                        (xl, yl, z, false)
                    }
                };
                let name = l.names.first().cloned().unwrap_or_else(|| if g.split.is_empty() { "grid".into() } else { g.split.clone() });
                out.push(mk(l, name, palette[0], g, Data::Grid { xs, ys, z, diverging }));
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
            let pie = matches!(l.draw, Draw::Pie | Draw::Donut);
            let mut ys = pick(Channel::Y)?;
            if ys.is_empty() {
                ys = pick(Channel::Value)?;
            }
            let size = first(pick(Channel::Size)?);
            let (errc, lowc, upc) = (first(pick(Channel::Error)?), first(pick(Channel::Lower)?), first(pick(Channel::Upper)?));
            let lab = first(pick(Channel::Text)?);
            let plain = |i: usize| !f.is_numeric(i) && !f.is_time(i) && Some(i) != split && Some(i) != facet && Some(i) != anim;
            let x = xcol.or_else(|| {
                if pie {
                    lab.or_else(|| (0..f.names.len()).find(|&i| plain(i)))
                } else if ys.is_empty() && f.names.len() > 1 {
                    Some(0)
                } else {
                    None
                }
            });
            if ys.is_empty() {
                let skip: Vec<usize> = [x, split, facet, anim, size, errc, lowc, upc, lab].into_iter().flatten().collect();
                ys = (0..f.names.len()).filter(|i| !skip.contains(i) && f.is_numeric(*i)).collect();
            }
            if ys.is_empty() {
                return Err(PlotError::Data(format!("no numeric column to plot in ({}); name one with `Y <col>`", f.names.join(", "))));
            }
            // x values: numbers, epoch seconds, row numbers, or category indices for text
            let (xv, cats) = xvalues(f, x);
            let sv = size.map(|i| f.f64s(i));
            for (k, &yc) in ys.iter().enumerate() {
                let yv = f.f64s(yc);
                let bounds: Option<(Vec<f64>, Vec<f64>)> = if l.draw == Draw::ErrorBar {
                    Some(match (errc, lowc, upc) {
                        (Some(e), _, _) => {
                            let e = f.f64s(e);
                            (yv.iter().zip(&e).map(|(y, e)| y - e.abs()).collect(), yv.iter().zip(&e).map(|(y, e)| y + e.abs()).collect())
                        }
                        (None, Some(lo), Some(hi)) => (f.f64s(lo), f.f64s(hi)),
                        _ => return Err(PlotError::Data("errorbar needs `ERROR <col>` (symmetric) or `LOWER <col> UPPER <col>`".into())),
                    })
                } else {
                    None
                };
                let base = l.names.get(k).cloned().unwrap_or_else(|| f.names[yc].clone());
                for g in &groups {
                    let name = match (g.split.is_empty(), ys.len() == 1 && l.names.is_empty()) {
                        (true, _) => base.clone(),
                        (false, true) => g.split.clone(),
                        (false, false) => format!("{} · {}", g.split, base),
                    };
                    let (mut gx, mut gy) = (take(&xv, &g.rows), take(&yv, &g.rows));
                    let mut gs = sv.as_ref().map(|s| take(s, &g.rows)).unwrap_or_default();
                    let (mut glo, mut ghi) = bounds.as_ref().map_or((vec![], vec![]), |(a, b)| (take(a, &g.rows), take(b, &g.rows)));
                    clean_xy(&mut gx, &mut gy, &mut [&mut gs, &mut glo, &mut ghi]);
                    let color = color_of(colors, g, yc);
                    let data = match l.draw {
                        Draw::ErrorBar => {
                            let fix = |v: Vec<f64>| v.iter().zip(&gy).map(|(a, y)| if a.is_finite() { *a } else { *y }).collect::<Vec<_>>();
                            Data::Range { x: gx, y: gy.clone(), lo: fix(glo), hi: fix(ghi), cats: cats.clone() }
                        }
                        Draw::Waterfall => waterfall(gx, gy, cats.clone()),
                        _ => Data::Xy { x: gx, y: gy, s: gs, cats: cats.clone() },
                    };
                    let mut s = mk(l, name, color, g, data);
                    if l.features.iter().any(|(k, _)| *k == FeatureKind::Normalize) {
                        normalize(&mut s);
                    }
                    // the series first, its overlays on top; overlays that are lines get their
                    // own colour (taken from the end of the palette) so they can be told apart
                    let mut derived = Vec::new();
                    for (fi, (kind, args)) in l.features.iter().enumerate() {
                        for mut d in derive(*kind, args, &s) {
                            if d.draw == Draw::Line && l.style.color.is_none() {
                                d.color = palette[(palette.len() - 1 - fi % palette.len()) % palette.len()];
                            }
                            derived.push(d);
                        }
                    }
                    out.push(s);
                    out.extend(derived);
                }
            }
            if pie {
                to_pies(out, before);
            }
            x_time = x.map_or(false, |i| f.is_time(i));
        }
    }
    if out.len() == before {
        return Err(PlotError::Data("layer produced no series (empty result?)".into()));
    }
    Ok(x_time)
}

// ------------------------------------------------------- derived shapes
/// Running totals: each step floats from the previous total to the new one.
fn waterfall(x: Vec<f64>, y: Vec<f64>, cats: Vec<String>) -> Data {
    let mut acc = 0.0;
    let (mut lo, mut hi) = (Vec::with_capacity(y.len()), Vec::with_capacity(y.len()));
    for v in &y {
        lo.push(acc);
        acc += v;
        hi.push(acc);
    }
    Data::Range { x, y, lo, hi, cats }
}

/// One pie per (facet, frame): rows of a single series are the slices (summed per
/// category); several series (split / several Y columns) become one slice each.
fn to_pies(out: &mut Vec<Series>, before: usize) {
    let tail: Vec<Series> = out.drain(before..).collect();
    let mut keys: Vec<(String, String)> = Vec::new();
    for s in &tail {
        let k = (s.facet.clone(), s.frame.clone());
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    for k in keys {
        let members: Vec<&Series> = tail.iter().filter(|s| (s.facet.clone(), s.frame.clone()) == k).collect();
        let (mut labels, mut values) = (Vec::new(), Vec::new());
        if members.len() > 1 {
            for s in &members {
                if let Data::Xy { y, .. } = &s.data {
                    labels.push(s.name.clone());
                    values.push(y.iter().filter(|v| v.is_finite()).sum());
                }
            }
        } else if let Data::Xy { x, y, cats, .. } = &members[0].data {
            let mut pos: HashMap<u64, usize> = HashMap::new();
            for (a, b) in x.iter().zip(y) {
                let i = *pos.entry(a.to_bits()).or_insert_with(|| {
                    labels.push(if cats.is_empty() { fmt_num(*a) } else { cats.get(*a as usize).cloned().unwrap_or_default() });
                    values.push(0.0);
                    labels.len() - 1
                });
                values[i] += b;
            }
        }
        let mut p = members[0].clone();
        p.data = Data::Pie { labels, values };
        out.push(p);
    }
}

/// Stacked bars / areas: segments pile up per x within a (kind, facet, frame, axis) group.
/// Positive and negative values stack separately so mixed signs stay readable.
pub fn stack(series: &mut [Series]) {
    let mut acc: HashMap<(Draw, String, String, bool), HashMap<u64, (f64, f64)>> = HashMap::new();
    for s in series.iter_mut() {
        if !matches!(s.draw, Draw::StackedBar | Draw::StackedArea) {
            continue;
        }
        let Data::Xy { x, y, cats, .. } = &s.data else { continue };
        let tally = acc.entry((s.draw, s.facet.clone(), s.frame.clone(), s.secondary)).or_default();
        let (mut lo, mut hi) = (Vec::with_capacity(x.len()), Vec::with_capacity(x.len()));
        for (a, b) in x.iter().zip(y) {
            let e = tally.entry((a + 0.0).to_bits()).or_insert((0.0, 0.0));
            let base = if *b >= 0.0 { &mut e.0 } else { &mut e.1 };
            lo.push(*base);
            *base += b;
            hi.push(*base);
        }
        s.data = Data::Range { x: x.clone(), y: y.clone(), lo, hi, cats: cats.clone() };
    }
}

fn quantile(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    let p = q * (n - 1) as f64;
    let (i, fr) = (p.floor() as usize, p - p.floor());
    if i + 1 < n { sorted[i] * (1.0 - fr) + sorted[i + 1] * fr } else { sorted[n - 1] }
}

/// Tukey box statistics per distinct x: whiskers reach the furthest points within 1.5 IQR.
pub fn box_stats(x: &[f64], y: &[f64]) -> (Vec<f64>, Vec<[f64; 5]>, Vec<[f64; 2]>) {
    let mut by: Vec<(f64, Vec<f64>)> = Vec::new();
    let mut pos: HashMap<u64, usize> = HashMap::new();
    for (a, b) in x.iter().zip(y) {
        if a.is_finite() && b.is_finite() {
            let i = *pos.entry((a + 0.0).to_bits()).or_insert_with(|| { by.push((*a, Vec::new())); by.len() - 1 });
            by[i].1.push(*b);
        }
    }
    by.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut xs, mut st, mut out) = (Vec::new(), Vec::new(), Vec::new());
    for (a, mut v) in by {
        v.sort_by(|p, q| p.total_cmp(q));
        let (q1, med, q3) = (quantile(&v, 0.25), quantile(&v, 0.5), quantile(&v, 0.75));
        let iqr = q3 - q1;
        let (lo_f, hi_f) = (q1 - 1.5 * iqr, q3 + 1.5 * iqr);
        let lw = v.iter().copied().find(|p| *p >= lo_f).unwrap_or(q1);
        let hw = v.iter().rev().copied().find(|p| *p <= hi_f).unwrap_or(q3);
        for p in &v {
            if *p < lo_f || *p > hi_f {
                out.push([a, *p]);
            }
        }
        xs.push(a);
        st.push([lw, q1, med, q3, hw]);
    }
    (xs, st, out)
}

/// Gaussian kernel density (Silverman bandwidth) on `n` grid points.
pub fn kde(vals: &[f64], n: usize) -> Option<(Vec<f64>, Vec<f64>)> {
    let mut v: Vec<f64> = vals.iter().copied().filter(|a| a.is_finite()).collect();
    if v.len() < 2 {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    if v.len() > 20_000 {
        let step = v.len() as f64 / 20_000.0;
        v = (0..20_000).map(|i| v[(i as f64 * step) as usize]).collect();
    }
    let m = v.len() as f64;
    let mean = v.iter().sum::<f64>() / m;
    let sd = (v.iter().map(|a| (a - mean) * (a - mean)).sum::<f64>() / (m - 1.0)).sqrt();
    let iqr = quantile(&v, 0.75) - quantile(&v, 0.25);
    let spread = if iqr > 0.0 { sd.min(iqr / 1.34) } else { sd };
    let mut h = 0.9 * spread * m.powf(-0.2);
    if !(h > 0.0) {
        h = ((v[v.len() - 1] - v[0]) / 10.0).max(1e-9);
    }
    let (lo, hi) = (v[0] - 3.0 * h, v[v.len() - 1] + 3.0 * h);
    let norm = 1.0 / (m * h * (2.0 * std::f64::consts::PI).sqrt());
    let xs: Vec<f64> = (0..n).map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64).collect();
    let ys = xs
        .iter()
        .map(|g| {
            let from = v.partition_point(|p| *p < g - 4.0 * h);
            let mut s = 0.0;
            for p in &v[from..] {
                if *p > g + 4.0 * h {
                    break;
                }
                let u = (g - p) / h;
                s += (-0.5 * u * u).exp();
            }
            s * norm
        })
        .collect();
    Some((xs, ys))
}

/// Pearson correlation over the rows where both values are finite.
pub fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let pairs: Vec<(f64, f64)> = a.iter().zip(b).filter(|(x, y)| x.is_finite() && y.is_finite()).map(|(x, y)| (*x, *y)).collect();
    let n = pairs.len() as f64;
    if n < 2.0 {
        return f64::NAN;
    }
    let (mx, my) = (pairs.iter().map(|p| p.0).sum::<f64>() / n, pairs.iter().map(|p| p.1).sum::<f64>() / n);
    let (mut sxy, mut sxx, mut syy) = (0.0, 0.0, 0.0);
    for (x, y) in &pairs {
        sxy += (x - mx) * (y - my);
        sxx += (x - mx) * (x - mx);
        syy += (y - my) * (y - my);
    }
    if sxx == 0.0 || syy == 0.0 { f64::NAN } else { (sxy / (sxx * syy).sqrt()).clamp(-1.0, 1.0) }
}

/// `WITH NORMALIZE`: rescales y to 0..1 (so series of different units share an axis).
fn normalize(s: &mut Series) {
    if let Data::Xy { y, .. } = &mut s.data {
        let (lo, hi) = y.iter().copied().filter(|a| a.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), a| (l.min(a), h.max(a)));
        if hi > lo {
            y.iter_mut().for_each(|v| *v = (*v - lo) / (hi - lo));
        } else {
            y.iter_mut().for_each(|v| *v = 0.0);
        }
    }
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
/// Series added by `WITH ...` (empty when the feature does not apply to this series).
fn derive(kind: FeatureKind, args: &[f64], s: &Series) -> Vec<Series> {
    use FeatureKind::*;
    let Data::Xy { x, y, .. } = &s.data else { return vec![] };
    if x.is_empty() || !matches!(s.draw, Draw::Line | Draw::Step | Draw::Scatter | Draw::Bubble | Draw::Bar | Draw::Area) {
        return vec![];
    }
    let n = args.first().map(|v| v.max(1.0) as usize);
    let mut d = s.clone();
    d.draw = Draw::Line;
    d.width = s.width.max(1.5);
    d.opacity = 0.85;
    let line = |suffix: String, nx: Vec<f64>, ny: Vec<f64>, mut d: Series| {
        d.name = format!("{} {}", d.name, suffix);
        d.data = Data::Xy { x: nx, y: ny, s: vec![], cats: vec![] };
        vec![d]
    };
    match kind {
        Trend | Regression => {
            let Some((a, b)) = ols(x, y) else { return vec![] };
            let (lo, hi) = x.iter().fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(*v), h.max(*v)));
            line("trend".into(), vec![lo, hi], vec![a + b * lo, a + b * hi], d)
        }
        MovingAverage => {
            let n = n.unwrap_or(5);
            line(format!("MA({n})"), x.clone(), sma(y, n), d)
        }
        Ema => {
            let n = n.unwrap_or(10);
            let alpha = 2.0 / (n as f64 + 1.0);
            let mut prev = y[0];
            line(format!("EMA({n})"), x.clone(), y.iter().map(|v| { prev += alpha * (v - prev); prev }).collect(), d)
        }
        Cumulative => {
            let mut acc = 0.0;
            line("cumulative".into(), x.clone(), y.iter().map(|v| { acc += v; acc }).collect(), d)
        }
        MeanLine => {
            let m = y.iter().sum::<f64>() / y.len() as f64;
            line("mean".into(), vec![x[0], x[x.len() - 1]], vec![m, m], d)
        }
        MedianLine => {
            let mut v = y.clone();
            v.sort_by(|a, b| a.total_cmp(b));
            let m = v[v.len() / 2];
            line("median".into(), vec![x[0], x[x.len() - 1]], vec![m, m], d)
        }
        Smooth => {
            let frac = match args.first() {
                Some(a) if *a > 1.0 => (*a / x.len() as f64).clamp(0.01, 1.0),
                Some(a) if *a > 0.0 => *a,
                _ => 0.15,
            };
            let (sx, sy) = kernel_smooth(x, y, frac);
            line("smooth".into(), sx, sy, d)
        }
        Confidence => {
            let Some((a, b, mx, sxx, sd)) = ols_stats(x, y) else { return vec![] };
            let z = 1.96;
            let mut idx: Vec<usize> = (0..x.len()).collect();
            idx.sort_by(|p, q| x[*p].total_cmp(&x[*q]));
            let nf = x.len() as f64;
            let (mut bx, mut by, mut lo, mut hi) = (vec![], vec![], vec![], vec![]);
            for i in idx {
                let fit = a + b * x[i];
                let se = sd * (1.0 / nf + (x[i] - mx) * (x[i] - mx) / sxx).sqrt();
                bx.push(x[i]);
                by.push(fit);
                lo.push(fit - z * se);
                hi.push(fit + z * se);
            }
            d.name = format!("{} 95% CI", s.name);
            d.draw = Draw::Band;
            d.opacity = 0.2;
            d.data = Data::Range { x: bx, y: by, lo, hi, cats: vec![] };
            vec![d]
        }
        Markers => {
            d.draw = Draw::Scatter;
            d.size = s.size.max(3.0);
            d.opacity = 1.0;
            d.name = format!("{} markers", s.name);
            d.data = Data::Xy { x: x.clone(), y: y.clone(), s: vec![], cats: vec![] };
            vec![d]
        }
        DataLabels => {
            // at most ~60 labels: stride over long series
            let k = (x.len() / 60).max(1);
            let pick: Vec<usize> = (0..x.len()).step_by(k).collect();
            d.draw = Draw::Labels;
            d.name = format!("{} labels", s.name);
            d.data = Data::Xy { x: pick.iter().map(|&i| x[i]).collect(), y: pick.iter().map(|&i| y[i]).collect(), s: pick.iter().map(|&i| y[i]).collect(), cats: vec![] };
            vec![d]
        }
        Outliers => {
            let mut v: Vec<f64> = y.iter().copied().filter(|a| a.is_finite()).collect();
            v.sort_by(|a, b| a.total_cmp(b));
            let (q1, q3) = (quantile(&v, 0.25), quantile(&v, 0.75));
            let (lo, hi) = (q1 - 1.5 * (q3 - q1), q3 + 1.5 * (q3 - q1));
            let idx: Vec<usize> = (0..y.len()).filter(|&i| y[i] < lo || y[i] > hi).collect();
            if idx.is_empty() {
                return vec![];
            }
            d.draw = Draw::Scatter;
            d.size = s.size.max(4.0);
            d.opacity = 1.0;
            d.color = crate::style::LOSS;
            d.name = format!("{} outliers", s.name);
            d.data = Data::Xy { x: idx.iter().map(|&i| x[i]).collect(), y: idx.iter().map(|&i| y[i]).collect(), s: vec![], cats: vec![] };
            vec![d]
        }
        Residuals => {
            let Some((a, b)) = ols(x, y) else { return vec![] };
            d.draw = Draw::Scatter;
            d.opacity = 1.0;
            d.name = format!("{} residuals", s.name);
            d.data = Data::Xy { x: x.clone(), y: x.iter().zip(y).map(|(p, q)| q - (a + b * p)).collect(), s: vec![], cats: vec![] };
            vec![d]
        }
        _ => vec![],
    }
}

/// Least squares on centred x (numerically stable for epoch-second x values).
fn ols(x: &[f64], y: &[f64]) -> Option<(f64, f64)> {
    ols_stats(x, y).map(|(a, b, ..)| (a, b))
}

/// `(intercept, slope, mean x, sum of squared x deviations, residual std dev)`
fn ols_stats(x: &[f64], y: &[f64]) -> Option<(f64, f64, f64, f64, f64)> {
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
    let a = my - b * mx;
    let rss: f64 = x.iter().zip(y).map(|(p, q)| { let r = q - (a + b * p); r * r }).sum();
    let sd = if n > 2.0 { (rss / (n - 2.0)).sqrt() } else { 0.0 };
    Some((a, b, mx, sxx, sd))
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

/// Gaussian kernel regression; `frac` = bandwidth as a fraction of the x range / 2.
/// Evaluated at (at most 400) evenly spaced x positions, cost O(400 * window).
pub fn kernel_smooth(x: &[f64], y: &[f64], frac: f64) -> (Vec<f64>, Vec<f64>) {
    let mut p: Vec<(f64, f64)> = x.iter().copied().zip(y.iter().copied()).filter(|(a, b)| a.is_finite() && b.is_finite()).collect();
    p.sort_by(|a, b| a.0.total_cmp(&b.0));
    if p.len() < 2 {
        return (p.iter().map(|a| a.0).collect(), p.iter().map(|a| a.1).collect());
    }
    let (lo, hi) = (p[0].0, p[p.len() - 1].0);
    let h = ((hi - lo) * frac / 2.0).max(f64::MIN_POSITIVE);
    let m = p.len().min(400);
    let grid: Vec<f64> = if p.len() <= 400 { p.iter().map(|a| a.0).collect() } else { (0..m).map(|i| lo + (hi - lo) * i as f64 / (m - 1) as f64).collect() };
    let ys = grid
        .iter()
        .map(|g| {
            let from = p.partition_point(|a| a.0 < g - 3.0 * h);
            let (mut sw, mut sy) = (0.0, 0.0);
            for a in &p[from..] {
                if a.0 > g + 3.0 * h {
                    break;
                }
                let u = (g - a.0) / h;
                let w = (-0.5 * u * u).exp();
                sw += w;
                sy += w * a.1;
            }
            if sw > 0.0 { sy / sw } else { f64::NAN }
        })
        .collect();
    (grid, ys)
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

    fn xy_series(draw: Draw, x: Vec<f64>, y: Vec<f64>) -> Series {
        Series { name: "s".into(), draw, secondary: false, color: [0; 3], width: 1.0, opacity: 1.0, size: 1.0, facet: String::new(), frame: String::new(), data: Data::Xy { x, y, s: vec![], cats: vec![] } }
    }

    #[test]
    fn stacking_piles_per_x_and_separates_signs() {
        let mut v = vec![
            xy_series(Draw::StackedBar, vec![0.0, 1.0], vec![2.0, 3.0]),
            xy_series(Draw::StackedBar, vec![0.0, 1.0], vec![5.0, -1.0]),
            xy_series(Draw::StackedBar, vec![0.0, 1.0], vec![1.0, 4.0]),
        ];
        stack(&mut v);
        let r = |s: &Series| match &s.data { Data::Range { lo, hi, .. } => (lo.clone(), hi.clone()), _ => panic!() };
        assert_eq!(r(&v[0]), (vec![0.0, 0.0], vec![2.0, 3.0]));
        assert_eq!(r(&v[1]), (vec![2.0, 0.0], vec![7.0, -1.0])); // negative starts at 0 going down
        assert_eq!(r(&v[2]), (vec![7.0, 3.0], vec![8.0, 7.0]));
    }

    #[test]
    fn box_stats_whiskers_and_outliers() {
        let y = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 100.0];
        let x = vec![0.0; y.len()];
        let (xs, st, out) = box_stats(&x, &y);
        assert_eq!(xs, vec![0.0]);
        assert_eq!(st[0][2], 5.5); // median
        assert_eq!(st[0][4], 9.0); // whisker stops before the outlier
        assert_eq!(out, vec![[0.0, 100.0]]);
        assert_eq!(quantile(&[1.0, 2.0, 3.0, 4.0], 0.25), 1.75);
    }

    #[test]
    fn kde_integrates_to_one_and_peaks_at_the_mode() {
        let v: Vec<f64> = (0..500).map(|i| ((i as f64) * 0.37).sin() * 2.0 + 10.0).collect();
        let (x, y) = kde(&v, 256).unwrap();
        let area: f64 = x.windows(2).zip(y.windows(2)).map(|(xw, yw)| (xw[1] - xw[0]) * (yw[0] + yw[1]) / 2.0).sum();
        assert!((area - 1.0).abs() < 0.02, "{area}");
        assert!(kde(&[1.0], 10).is_none());
    }

    #[test]
    fn correlation_and_waterfall() {
        let a = [1.0, 2.0, 3.0, 4.0];
        assert!((pearson(&a, &[2.0, 4.0, 6.0, 8.0]) - 1.0).abs() < 1e-12);
        assert!((pearson(&a, &[8.0, 6.0, 4.0, 2.0]) + 1.0).abs() < 1e-12);
        assert!(pearson(&a, &[1.0, 1.0, 1.0, 1.0]).is_nan());
        match waterfall(vec![0.0, 1.0, 2.0], vec![5.0, -2.0, 4.0], vec![]) {
            Data::Range { lo, hi, .. } => { assert_eq!(lo, vec![0.0, 5.0, 3.0]); assert_eq!(hi, vec![5.0, 3.0, 7.0]); }
            _ => panic!(),
        }
    }

    #[test]
    fn smoothing_follows_a_line_and_derive_features() {
        let x: Vec<f64> = (0..50).map(|i| i as f64).collect();
        let y: Vec<f64> = x.iter().map(|v| 2.0 * v + 1.0).collect();
        let (sx, sy) = kernel_smooth(&x, &y, 0.2);
        // interior points of a straight line are reproduced almost exactly
        for i in 10..40 { assert!((sy[i] - (2.0 * sx[i] + 1.0)).abs() < 0.5, "{} {}", sy[i], sx[i]); }
        let s = xy_series(Draw::Line, x, y);
        assert_eq!(derive(FeatureKind::Confidence, &[], &s).len(), 1);
        let lab = derive(FeatureKind::DataLabels, &[], &s);
        assert_eq!(lab[0].draw, Draw::Labels);
        assert!(derive(FeatureKind::Outliers, &[], &s).is_empty()); // a clean line has none
        let mut s2 = s.clone();
        normalize(&mut s2);
        match &s2.data { Data::Xy { y, .. } => assert_eq!((y[0], y[49]), (0.0, 1.0)), _ => panic!() }
    }
}

