//! File output with plotters: png / jpg / bmp / svg / animated gif.
//! One generic drawing path for every backend; primary + secondary y axes;
//! facets (small multiples) and ANIMATE (one gif frame per distinct value).

use crate::data::{prepare, Data, Prepared, Series};
use crate::error::{PlotError, Result};
use crate::frame::Frame;
use crate::spec::{Draw, Fmt, Legend, PlotSpec, SaveSpec, Tx};
use crate::style::{self, Rgb};
use crate::util::{fmt_num, fmt_time_span, min_step};
use plotters::coord::Shift;
use plotters::element::{DynElement, IntoDynElement};
use plotters::prelude::*;
use std::path::PathBuf;

macro_rules! d {
    ($e:expr) => {
        $e.map_err(|e| PlotError::Render(e.to_string()))?
    };
}

fn rgb(c: Rgb) -> RGBColor {
    RGBColor(c[0], c[1], c[2])
}

/// Runs the whole static pipeline: data -> series -> every `SAVE` target.
/// Without a `SAVE` clause the chart goes to `plot.png`.
pub fn render_static(spec: &PlotSpec, frames: &[Frame]) -> Result<Vec<PathBuf>> {
    let saves = if spec.saves.is_empty() {
        vec![SaveSpec { path: "plot.png".into(), fmt: Fmt::Png, dpi: None, every: None }]
    } else {
        spec.saves.clone()
    };
    let prep = prepare(spec, frames, spec.view.size.0 as usize * 2)?;
    let mut out = Vec::new();
    for s in &saves {
        render(spec, &prep, s)?;
        out.push(s.path.clone());
    }
    Ok(out)
}

/// Draws already-prepared series (also used for real-time snapshots).
pub fn render(spec: &PlotSpec, prep: &Prepared, save: &SaveSpec) -> Result<()> {
    let k = save.dpi.map_or(1.0, |d| d as f64 / 96.0);
    let size = ((spec.view.size.0 as f64 * k) as u32, (spec.view.size.1 as f64 * k) as u32);
    let plan = Plan::new(spec, prep);
    match save.fmt {
        Fmt::Svg => {
            let root = SVGBackend::new(&save.path, size).into_drawing_area();
            draw_frame(&root, &plan, None)?;
            d!(root.present());
        }
        Fmt::Gif => {
            let delay = 1000 / spec.fps.max(1);
            let root = d!(BitMapBackend::gif(&save.path, size, delay)).into_drawing_area();
            for key in &plan.frames {
                draw_frame(&root, &plan, Some(key))?;
                d!(root.present());
            }
        }
        Fmt::Png | Fmt::Jpg | Fmt::Bmp => {
            let root = BitMapBackend::new(&save.path, size).into_drawing_area();
            draw_frame(&root, &plan, None)?;
            d!(root.present());
        }
    }
    Ok(())
}

// --------------------------------------------------------------------- plan
/// Everything computed once per render: transformed series, shared axis ranges
/// (so facets and animation frames line up), categories, bar/candle widths.
struct Plan<'a> {
    spec: &'a PlotSpec,
    series: Vec<Series>,
    tx: [Tx; 3],
    rg: [(f64, f64); 3],
    cats: Vec<String>,
    step: f64,
    has_sec: bool,
    frames: Vec<String>,
    facets: Vec<String>,
}

fn unique(it: impl Iterator<Item = String>) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for s in it {
        if !v.contains(&s) {
            v.push(s);
        }
    }
    v
}

impl<'a> Plan<'a> {
    fn new(spec: &'a PlotSpec, prep: &Prepared) -> Plan<'a> {
        let v = &spec.view;
        let ytx = v.y.tx.unwrap_or(Tx::Linear);
        let tx = [v.x.tx.unwrap_or(if prep.x_time { Tx::Time } else { Tx::Linear }), ytx, v.y2.tx.unwrap_or(ytx)];
        let series: Vec<Series> = prep.series.iter().map(|s| transform(s, tx)).collect();
        let cats = series
            .iter()
            .find_map(|s| match &s.data {
                Data::Xy { cats, .. } if !cats.is_empty() => Some(cats.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let step = series
            .iter()
            .filter_map(|s| match &s.data {
                Data::Xy { x, .. } if matches!(s.draw, Draw::Bar) => Some(min_step(x)),
                Data::Candles { t, .. } => Some(min_step(t)),
                _ => None,
            })
            .fold(f64::INFINITY, f64::min);
        let step = if step.is_finite() { step } else { 1.0 };

        // extents: [x, y, y2]
        let mut ext: [Option<(f64, f64)>; 3] = [None; 3];
        let mut grow = |i: usize, lo: f64, hi: f64| {
            if lo.is_finite() && hi.is_finite() {
                ext[i] = Some(ext[i].map_or((lo, hi), |(a, b)| (a.min(lo), b.max(hi))));
            }
        };
        for s in &series {
            let yi = if s.secondary { 2 } else { 1 };
            let half = if matches!(s.draw, Draw::Bar | Draw::Candles | Draw::Ohlc) { step / 2.0 } else { 0.0 };
            let fold = |v: &[f64]| v.iter().copied().filter(|a| a.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), a| (l.min(a), h.max(a)));
            match &s.data {
                Data::Xy { x, y, .. } => {
                    let (xl, xh) = fold(x);
                    let (yl, yh) = fold(y);
                    grow(0, xl - half, xh + half);
                    grow(yi, yl, yh);
                }
                Data::Candles { t, h, l, .. } => {
                    let (xl, xh) = fold(t);
                    grow(0, xl - half, xh + half);
                    grow(yi, fold(l).0, fold(h).1);
                }
                Data::Hist { lo, width, counts } => {
                    grow(0, *lo, lo + width * counts.len() as f64);
                    grow(yi, 0.0, counts.iter().copied().fold(0.0, f64::max));
                }
            }
            if matches!(s.draw, Draw::Bar | Draw::Area | Draw::Histogram) {
                grow(yi, 0.0, 0.0);
            }
        }
        let pad = |(lo, hi): (f64, f64), frac: f64| if hi > lo { (lo - (hi - lo) * frac, hi + (hi - lo) * frac) } else { (lo - 1.0, hi + 1.0) };
        let xr = pad(ext[0].unwrap_or((0.0, 1.0)), 0.02);
        let yr = pad(ext[1].unwrap_or((0.0, 1.0)), 0.05);
        let y2r = ext[2].map_or(yr, |e| pad(e, 0.05));
        let user = |r: (f64, f64), a: &crate::spec::AxisView, t: Tx| (a.lo.map_or(r.0, |v| t.fwd(v)), a.hi.map_or(r.1, |v| t.fwd(v)));
        let rg = [user(xr, &v.x, tx[0]), user(yr, &v.y, tx[1]), user(y2r, &v.y2, tx[2])];
        let frames = unique(series.iter().map(|s| s.frame.clone()));
        let facets = unique(series.iter().map(|s| s.facet.clone()));
        Plan { spec, has_sec: series.iter().any(|s| s.secondary), series, tx, rg, cats, step, frames, facets }
    }
}

fn transform(s: &Series, tx: [Tx; 3]) -> Series {
    let ty = if s.secondary { tx[2] } else { tx[1] };
    if tx[0].is_identity() && ty.is_identity() {
        return s.clone();
    }
    let mut out = s.clone();
    match &mut out.data {
        Data::Xy { x, y, s: sz, cats } => {
            if cats.is_empty() {
                x.iter_mut().for_each(|v| *v = tx[0].fwd(*v));
            }
            y.iter_mut().for_each(|v| *v = ty.fwd(*v));
            let keep: Vec<bool> = x.iter().zip(y.iter()).map(|(a, b)| a.is_finite() && b.is_finite()).collect();
            let f = |v: &mut Vec<f64>| {
                let mut i = 0;
                v.retain(|_| {
                    i += 1;
                    keep[i - 1]
                })
            };
            f(x);
            f(y);
            if !sz.is_empty() {
                f(sz);
            }
        }
        Data::Candles { o, h, l, c, .. } => {
            for v in [o, h, l, c] {
                v.iter_mut().for_each(|a| *a = ty.fwd(*a));
            }
        }
        Data::Hist { .. } => {}
    }
    out
}

// --------------------------------------------------------------------- draw
fn draw_frame<DB: DrawingBackend>(root: &DrawingArea<DB, Shift>, p: &Plan, key: Option<&String>) -> Result<()> {
    let (bg, fg, _) = style::theme(p.spec.view.dark);
    d!(root.fill(&rgb(bg)));
    let sub: Vec<&Series> = p.series.iter().filter(|s| key.map_or(true, |k| &s.frame == k)).collect();
    let v = &p.spec.view;
    let mut title = v.title.clone();
    if !v.subtitle.is_empty() {
        title = if title.is_empty() { v.subtitle.clone() } else { format!("{title} — {}", v.subtitle) };
    }
    if let Some(k) = key.filter(|k| !k.is_empty()) {
        title = if title.is_empty() { k.clone() } else { format!("{title} — {k}") };
    }
    if p.facets.len() <= 1 {
        return draw_chart(root, p, &sub, &title);
    }
    let root = if title.is_empty() { root.clone() } else { d!(root.titled(&title, ("sans-serif", 26).into_font().color(&rgb(fg)))) };
    let n = p.facets.len() as u32;
    let (rows, cols) = v.layout.unwrap_or_else(|| {
        let c = p.spec.facet_cols.unwrap_or((n as f64).sqrt().ceil() as u32).max(1);
        (n.div_ceil(c), c)
    });
    for (area, facet) in root.split_evenly((rows as usize, cols as usize)).iter().zip(&p.facets) {
        let ss: Vec<&Series> = sub.iter().copied().filter(|s| &s.facet == facet).collect();
        draw_chart(area, p, &ss, facet)?;
    }
    Ok(())
}

fn x_label(p: &Plan, v: f64) -> String {
    if !p.cats.is_empty() {
        let r = v.round();
        return if (v - r).abs() < 0.05 && r >= 0.0 { p.cats.get(r as usize).cloned().unwrap_or_default() } else { String::new() };
    }
    if p.tx[0] == Tx::Time { fmt_time_span(v, p.rg[0].1 - p.rg[0].0) } else { fmt_num(p.tx[0].inv(v)) }
}

fn draw_chart<DB: DrawingBackend>(area: &DrawingArea<DB, Shift>, p: &Plan, series: &[&Series], title: &str) -> Result<()> {
    let view = &p.spec.view;
    let (bg, fg, gr) = style::theme(view.dark);
    let (bg, fg, gr) = (rgb(bg), rgb(fg), rgb(gr));
    let font = |sz: u32| ("sans-serif", sz).into_font().color(&fg);

    let mut cb = ChartBuilder::on(area);
    cb.margin(12).x_label_area_size(42).y_label_area_size(64);
    if p.has_sec {
        cb.right_y_label_area_size(64);
    }
    if !title.is_empty() {
        cb.caption(title, font(24));
    }
    let [xr, yr, y2r] = p.rg;
    let mut chart = d!(cb.build_cartesian_2d(xr.0..xr.1, yr.0..yr.1)).set_secondary_coord(xr.0..xr.1, y2r.0..y2r.1);

    let xf = |v: &f64| x_label(p, *v);
    let yf = |v: &f64| fmt_num(p.tx[1].inv(*v));
    let y2f = |v: &f64| fmt_num(p.tx[2].inv(*v));
    {
        let mut m = chart.configure_mesh();
        m.x_labels(6).label_style(font(14)).axis_desc_style(font(16)).axis_style(fg).x_label_formatter(&xf).y_label_formatter(&yf);
        if view.grid {
            m.light_line_style(gr.mix(0.35)).bold_line_style(gr.mix(0.7));
        } else {
            m.disable_mesh();
        }
        if let Some(l) = &view.x.label {
            m.x_desc(l.as_str());
        }
        if let Some(l) = &view.y.label {
            m.y_desc(l.as_str());
        }
        d!(m.draw());
    }
    if p.has_sec {
        let mut m = chart.configure_secondary_axes();
        m.label_style(font(14)).axis_desc_style(font(16)).axis_style(fg).y_label_formatter(&y2f);
        if let Some(l) = &view.y2.label {
            m.y_desc(l.as_str());
        }
        d!(m.draw());
    }

    let n_bars = series.iter().filter(|s| s.draw == Draw::Bar).count().max(1);
    let mut bar_slot = 0;
    let want_legend = view.legend != Legend::Hidden && (view.legend != Legend::Auto || series.len() > 1);
    for s in series {
        let slot = if s.draw == Draw::Bar { bar_slot += 1; bar_slot - 1 } else { 0 };
        let els = elements::<DB>(s, slot, n_bars, p.step, { let r = p.rg[if s.secondary { 2 } else { 1 }]; 0f64.clamp(r.0, r.1) });
        let anno = if s.secondary { d!(chart.draw_secondary_series(els)) } else { d!(chart.draw_series(els)) };
        if want_legend {
            let c = rgb(s.color);
            anno.label(s.name.clone());
            match s.draw {
                Draw::Bar | Draw::Histogram | Draw::Area => anno.legend(move |(x, y)| Rectangle::new([(x, y - 5), (x + 20, y + 5)], c.mix(0.8).filled()).into_dyn()),
                Draw::Candles | Draw::Ohlc => anno.legend(move |(x, y)| Rectangle::new([(x, y - 5), (x + 20, y + 5)], rgb(style::GAIN).filled()).into_dyn()),
                _ => anno.legend(move |(x, y)| PathElement::new(vec![(x, y), (x + 20, y)], c.stroke_width(3)).into_dyn()),
            };
        }
    }

    let (x0, x1) = (xr.0, xr.1);
    for (horizontal, value, label) in &view.ref_lines {
        let (pts, c) = if *horizontal {
            let v = p.tx[1].fwd(*value);
            (vec![(x0, v), (x1, v)], fg.mix(0.7))
        } else {
            let v = p.tx[0].fwd(*value);
            (vec![(v, yr.0), (v, yr.1)], fg.mix(0.7))
        };
        let anno = d!(chart.draw_series(std::iter::once(PathElement::new(pts, c.stroke_width(1)))));
        if !label.is_empty() && want_legend {
            anno.label(label.clone()).legend(move |(x, y)| PathElement::new(vec![(x, y), (x + 20, y)], c.stroke_width(1)));
        }
    }

    if want_legend {
        let pos = match view.legend {
            Legend::Top => SeriesLabelPosition::UpperMiddle,
            Legend::Bottom => SeriesLabelPosition::LowerMiddle,
            Legend::Left => SeriesLabelPosition::MiddleLeft,
            Legend::Right => SeriesLabelPosition::MiddleRight,
            Legend::TopLeft => SeriesLabelPosition::UpperLeft,
            Legend::BottomLeft => SeriesLabelPosition::LowerLeft,
            Legend::BottomRight => SeriesLabelPosition::LowerRight,
            Legend::TopRight | Legend::Auto | Legend::Hidden => SeriesLabelPosition::UpperRight,
        };
        d!(chart.configure_series_labels().position(pos).background_style(bg.mix(0.8)).border_style(fg).label_font(font(13)).draw());
    }
    Ok(())
}

type El<DB> = DynElement<'static, DB, (f64, f64)>;

fn elements<DB: DrawingBackend>(s: &Series, slot: usize, n_bars: usize, step: f64, base: f64) -> Vec<El<DB>> {
    let c = rgb(s.color);
    let line = c.mix(s.opacity as f64).stroke_width(s.width.round().max(1.0) as u32);
    match &s.data {
        Data::Xy { x, y, s: sz, .. } => {
            let pts = || x.iter().copied().zip(y.iter().copied());
            match s.draw {
                Draw::Line => vec![PathElement::new(pts().collect::<Vec<_>>(), line).into_dyn()],
                Draw::Step => {
                    let mut v: Vec<(f64, f64)> = Vec::with_capacity(x.len() * 2);
                    for (i, (a, b)) in pts().enumerate() {
                        if i > 0 {
                            v.push((a, y[i - 1]));
                        }
                        v.push((a, b));
                    }
                    vec![PathElement::new(v, line).into_dyn()]
                }
                Draw::Area => {
                    let mut poly: Vec<(f64, f64)> = pts().collect();
                    if let (Some(f), Some(l)) = (x.first(), x.last()) {
                        poly.push((*l, base));
                        poly.push((*f, base));
                    }
                    vec![
                        Polygon::new(poly, c.mix(0.25 * s.opacity as f64).filled()).into_dyn(),
                        PathElement::new(pts().collect::<Vec<_>>(), line).into_dyn(),
                    ]
                }
                Draw::Scatter => pts().map(|p| Circle::new(p, s.size.round() as i32, c.mix(s.opacity as f64).filled()).into_dyn()).collect(),
                Draw::Bubble => {
                    let max = sz.iter().copied().fold(f64::MIN_POSITIVE, f64::max);
                    pts()
                        .enumerate()
                        .map(|(i, p)| {
                            let r = 3.0 + 14.0 * (sz.get(i).copied().unwrap_or(max).max(0.0) / max).sqrt();
                            Circle::new(p, r as i32, c.mix(0.55 * s.opacity as f64).filled()).into_dyn()
                        })
                        .collect()
                }
                Draw::Bar => {
                    let w = step * 0.8 / n_bars as f64;
                    let off = (slot as f64 - (n_bars as f64 - 1.0) / 2.0) * w;
                    pts().map(|(a, b)| Rectangle::new([(a + off - w / 2.0, 0.0), (a + off + w / 2.0, b)], c.mix(s.opacity as f64).filled()).into_dyn()).collect()
                }
                _ => vec![],
            }
        }
        Data::Hist { lo, width, counts } => counts
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let a = lo + width * i as f64;
                Rectangle::new([(a, 0.0), (a + width, *n)], c.mix(0.75 * s.opacity as f64).filled()).into_dyn()
            })
            .collect(),
        Data::Candles { t, o, h, l, c: cl } => {
            let dx = step * 0.35;
            let mut v: Vec<El<DB>> = Vec::with_capacity(t.len() * 2);
            for i in 0..t.len() {
                let col = rgb(if cl[i] >= o[i] { style::GAIN } else { style::LOSS });
                v.push(PathElement::new(vec![(t[i], l[i]), (t[i], h[i])], col.stroke_width(1)).into_dyn());
                if s.draw == Draw::Candles {
                    v.push(Rectangle::new([(t[i] - dx, o[i]), (t[i] + dx, cl[i])], col.filled()).into_dyn());
                } else {
                    v.push(PathElement::new(vec![(t[i] - dx, o[i]), (t[i], o[i])], col.stroke_width(1)).into_dyn());
                    v.push(PathElement::new(vec![(t[i], cl[i]), (t[i] + dx, cl[i])], col.stroke_width(1)).into_dyn());
                }
            }
            v
        }
    }
}


