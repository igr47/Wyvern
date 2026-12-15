//! File output with plotters: png / jpg / bmp / svg / animated gif / html.
//! One generic drawing path for every backend; primary + secondary y axes;
//! facets (small multiples) and ANIMATE (one gif frame per distinct value).

use crate::data::{prepare, Data, Prepared, Series};
use crate::error::{PlotError, Result};
use crate::frame::Frame;
use crate::spec::{Draw, Fmt, Legend, PlotSpec, SaveSpec, Tx};
use crate::style::{self, Rgb};
use crate::util::{fmt_num, fmt_sig, fmt_time_span, min_step};
use plotters::coord::Shift;
use plotters::element::{DynElement, IntoDynElement};
use plotters::prelude::*;
use plotters::style::text_anchor::{HPos, Pos, VPos};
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
        Fmt::Html => {
            let keys: Vec<Option<&String>> = if spec.animate.is_some() { plan.frames.iter().map(Some).collect() } else { vec![None] };
            let mut svgs = Vec::new();
            for key in keys {
                let mut svg = String::new();
                {
                    let root = SVGBackend::with_string(&mut svg, size).into_drawing_area();
                    draw_frame(&root, &plan, key)?;
                    d!(root.present());
                }
                svgs.push((key.cloned().unwrap_or_default(), svg));
            }
            std::fs::write(&save.path, html_page(spec, &svgs))?;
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
    /// every series is an HBAR: the axes are swapped
    swap: bool,
    /// font scale (`STYLE (font_size = n)`; 14 = 1.0)
    fs: f64,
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
                Data::Xy { cats, .. } | Data::Range { cats, .. } | Data::Boxes { cats, .. } if !cats.is_empty() => Some(cats.clone()),
                _ => None,
            })
            .unwrap_or_default();
        let step = series
            .iter()
            .filter_map(|s| match &s.data {
                Data::Xy { x, .. } if matches!(s.draw, Draw::Bar | Draw::HBar) => Some(min_step(x)),
                Data::Range { x, .. } if matches!(s.draw, Draw::StackedBar | Draw::Waterfall | Draw::ErrorBar) => Some(min_step(x)),
                Data::Boxes { x, .. } => Some(min_step(x)),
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
            let half = if matches!(s.draw, Draw::Bar | Draw::HBar | Draw::StackedBar | Draw::Waterfall | Draw::Boxplot | Draw::Candles | Draw::Ohlc) { step / 2.0 } else { 0.0 };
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
                Data::Range { x, y, lo, hi, .. } => {
                    let (xl, xh) = fold(x);
                    grow(0, xl - half, xh + half);
                    grow(yi, fold(lo).0.min(fold(y).0), fold(hi).1.max(fold(y).1));
                }
                Data::Boxes { x, stats, out, .. } => {
                    let (xl, xh) = fold(x);
                    grow(0, xl - half, xh + half);
                    let all: Vec<f64> = stats.iter().flat_map(|b| [b[0], b[4]]).chain(out.iter().map(|o| o[1])).collect();
                    let (yl, yh) = fold(&all);
                    grow(yi, yl, yh);
                }
                Data::Pie { .. } | Data::Grid { .. } => {}
            }
            if matches!(s.draw, Draw::Bar | Draw::HBar | Draw::Area | Draw::StackedArea | Draw::StackedBar | Draw::Histogram) {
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
        let swap = !series.is_empty() && series.iter().all(|s| s.draw == Draw::HBar);
        let fs = v.font_size.map_or(1.0, |f| f as f64 / 14.0);
        Plan { spec, has_sec: series.iter().any(|s| s.secondary), series, tx, rg, cats, step, frames, facets, swap, fs }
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
        Data::Range { x, y, lo, hi, cats } => {
            if cats.is_empty() {
                x.iter_mut().for_each(|v| *v = tx[0].fwd(*v));
            }
            for v in [&mut *y, &mut *lo, &mut *hi] {
                v.iter_mut().for_each(|a| *a = ty.fwd(*a));
            }
            let keep: Vec<bool> = (0..x.len()).map(|i| [x[i], y[i], lo[i], hi[i]].iter().all(|a| a.is_finite())).collect();
            for v in [x, y, lo, hi] {
                let mut i = 0;
                v.retain(|_| { i += 1; keep[i - 1] });
            }
        }
        Data::Boxes { x, stats, out: outl, cats } => {
            if cats.is_empty() {
                x.iter_mut().for_each(|v| *v = tx[0].fwd(*v));
            }
            for b in stats.iter_mut() {
                b.iter_mut().for_each(|a| *a = ty.fwd(*a));
            }
            for o in outl.iter_mut() {
                o[1] = ty.fwd(o[1]);
            }
            outl.retain(|o| o[1].is_finite());
            let keep: Vec<bool> = (0..x.len()).map(|i| x[i].is_finite() && stats[i].iter().all(|a| a.is_finite())).collect();
            let mut i = 0;
            x.retain(|_| { i += 1; keep[i - 1] });
            let mut j = 0;
            stats.retain(|_| { j += 1; keep[j - 1] });
        }
        Data::Hist { .. } | Data::Pie { .. } | Data::Grid { .. } => {}
    }
    out
}

// --------------------------------------------------------------------- draw
fn draw_frame<DB: DrawingBackend>(root: &DrawingArea<DB, Shift>, p: &Plan, key: Option<&String>) -> Result<()> {
    let (bg, fg, _) = p.spec.view.colors();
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
    let (bg, fg, gr) = view.colors();
    let (bg, fg, gr) = (rgb(bg), rgb(fg), rgb(gr));
    let fsc = p.fs;
    let font = |sz: u32| ("sans-serif", ((sz as f64 * fsc).round() as u32).max(6)).into_font().color(&fg);
    if !series.is_empty() && series.iter().all(|s| matches!(s.data, Data::Pie { .. })) {
        return draw_pies(area, p, series, title);
    }
    if !series.is_empty() && series.iter().all(|s| matches!(s.data, Data::Grid { .. })) {
        return draw_grids(area, p, series, title);
    }

    let mut cb = ChartBuilder::on(area);
    cb.margin(12).x_label_area_size(42).y_label_area_size(64);
    if p.has_sec {
        cb.right_y_label_area_size(64);
    }
    if !title.is_empty() {
        cb.caption(title, font(24));
    }
    let [xr, yr, y2r] = p.rg;
    let swap = p.swap;
    let (ax, ay) = if swap { (yr, xr) } else { (xr, yr) };
    let mut chart = d!(cb.build_cartesian_2d(ax.0..ax.1, ay.0..ay.1)).set_secondary_coord(ax.0..ax.1, y2r.0..y2r.1);

    let xf = |v: &f64| if swap { fmt_num(p.tx[1].inv(*v)) } else { x_label(p, *v) };
    let yf = |v: &f64| if swap { x_label(p, *v) } else { fmt_num(p.tx[1].inv(*v)) };
    let y2f = |v: &f64| fmt_num(p.tx[2].inv(*v));
    {
        let mut m = chart.configure_mesh();
        m.x_labels(6).label_style(font(14)).axis_desc_style(font(16)).axis_style(fg).x_label_formatter(&xf).y_label_formatter(&yf);
        if view.grid {
            m.light_line_style(gr.mix(0.35)).bold_line_style(gr.mix(0.7));
        } else {
            m.disable_mesh();
        }
        let (xl, yl) = if swap { (&view.y.label, &view.x.label) } else { (&view.x.label, &view.y.label) };
        if let Some(l) = xl {
            m.x_desc(l.as_str());
        }
        if let Some(l) = yl {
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

    let n_bars = series.iter().filter(|s| matches!(s.draw, Draw::Bar | Draw::HBar)).count().max(1);
    let n_boxes = series.iter().filter(|s| s.draw == Draw::Boxplot).count().max(1);
    let (mut bar_slot, mut box_slot) = (0, 0);
    let want_legend = view.legend != Legend::Hidden && (view.legend != Legend::Auto || series.len() > 1);
    for s in series {
        let (slot, n) = match s.draw {
            Draw::Bar | Draw::HBar => { bar_slot += 1; (bar_slot - 1, n_bars) }
            Draw::Boxplot => { box_slot += 1; (box_slot - 1, n_boxes) }
            _ => (0, 1),
        };
        let base = { let r = p.rg[if s.secondary { 2 } else { 1 }]; 0f64.clamp(r.0, r.1) };
        let els = elements::<DB>(s, slot, n, p.step, base, fsc);
        let anno = if s.secondary { d!(chart.draw_secondary_series(els)) } else { d!(chart.draw_series(els)) };
        if want_legend && s.draw != Draw::Labels {
            let c = rgb(s.color);
            anno.label(s.name.clone());
            match s.draw {
                Draw::Bar | Draw::HBar | Draw::Histogram | Draw::Area | Draw::StackedBar | Draw::StackedArea | Draw::Band | Draw::Boxplot => anno.legend(move |(x, y)| Rectangle::new([(x, y - 5), (x + 20, y + 5)], c.mix(0.8).filled()).into_dyn()),
                Draw::Candles | Draw::Ohlc | Draw::Waterfall => anno.legend(move |(x, y)| Rectangle::new([(x, y - 5), (x + 20, y + 5)], rgb(style::GAIN).filled()).into_dyn()),
                _ => anno.legend(move |(x, y)| PathElement::new(vec![(x, y), (x + 20, y)], c.stroke_width(3)).into_dyn()),
            };
        }
    }

    let (x0, x1) = (ax.0, ax.1);
    for (horizontal, value, label) in &view.ref_lines {
        // `horizontal` refers to the data's y axis; with HBAR that is the drawn x axis
        let (pts, c) = match (*horizontal, swap) {
            (true, false) => { let v = p.tx[1].fwd(*value); (vec![(x0, v), (x1, v)], fg.mix(0.7)) }
            (false, false) => { let v = p.tx[0].fwd(*value); (vec![(v, ay.0), (v, ay.1)], fg.mix(0.7)) }
            (true, true) => { let v = p.tx[1].fwd(*value); (vec![(v, ay.0), (v, ay.1)], fg.mix(0.7)) }
            (false, true) => { let v = p.tx[0].fwd(*value); (vec![(x0, v), (x1, v)], fg.mix(0.7)) }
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

fn elements<DB: DrawingBackend>(s: &Series, slot: usize, n_slots: usize, step: f64, base: f64, fs: f64) -> Vec<El<DB>> {
    let c = rgb(s.color);
    let line = c.mix(s.opacity as f64).stroke_width(s.width.round().max(1.0) as u32);
    let op = s.opacity as f64;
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
                        Polygon::new(poly, c.mix(0.25 * op).filled()).into_dyn(),
                        PathElement::new(pts().collect::<Vec<_>>(), line).into_dyn(),
                    ]
                }
                Draw::Scatter => pts().map(|p| Circle::new(p, s.size.round() as i32, c.mix(op).filled()).into_dyn()).collect(),
                Draw::Bubble => {
                    let max = sz.iter().copied().fold(f64::MIN_POSITIVE, f64::max);
                    pts()
                        .enumerate()
                        .map(|(i, p)| {
                            let r = 3.0 + 14.0 * (sz.get(i).copied().unwrap_or(max).max(0.0) / max).sqrt();
                            Circle::new(p, r as i32, c.mix(0.55 * op).filled()).into_dyn()
                        })
                        .collect()
                }
                Draw::Bar => {
                    let w = step * 0.8 / n_slots as f64;
                    let off = (slot as f64 - (n_slots as f64 - 1.0) / 2.0) * w;
                    pts().map(|(a, b)| Rectangle::new([(a + off - w / 2.0, 0.0), (a + off + w / 2.0, b)], c.mix(op).filled()).into_dyn()).collect()
                }
                // the chart's axes are swapped: x = value, y = category position
                Draw::HBar => {
                    let w = step * 0.8 / n_slots as f64;
                    let off = (slot as f64 - (n_slots as f64 - 1.0) / 2.0) * w;
                    pts().map(|(a, b)| Rectangle::new([(0.0, a + off - w / 2.0), (b, a + off + w / 2.0)], c.mix(op).filled()).into_dyn()).collect()
                }
                Draw::Labels => {
                    let style = ("sans-serif", (12.0 * fs).round().max(6.0) as u32).into_font().color(&c).pos(Pos::new(HPos::Center, VPos::Bottom));
                    pts().zip(sz.iter()).map(|(p, v)| Text::new(fmt_sig(*v, 4), (p.0, p.1), style.clone()).into_dyn()).collect()
                }
                _ => vec![],
            }
        }
        Data::Hist { lo, width, counts } => counts
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let a = lo + width * i as f64;
                Rectangle::new([(a, 0.0), (a + width, *n)], c.mix(0.75 * op).filled()).into_dyn()
            })
            .collect(),
        Data::Range { x, y, lo, hi, .. } => {
            let n = x.len();
            let band = || -> Vec<(f64, f64)> { (0..n).map(|i| (x[i], hi[i])).chain((0..n).rev().map(|i| (x[i], lo[i]))).collect() };
            match s.draw {
                Draw::StackedBar => {
                    let w = step * 0.8;
                    (0..n).map(|i| Rectangle::new([(x[i] - w / 2.0, lo[i]), (x[i] + w / 2.0, hi[i])], c.mix(op).filled()).into_dyn()).collect()
                }
                Draw::StackedArea => vec![
                    Polygon::new(band(), c.mix(0.6 * op).filled()).into_dyn(),
                    PathElement::new((0..n).map(|i| (x[i], hi[i])).collect::<Vec<_>>(), line).into_dyn(),
                ],
                Draw::Band => vec![Polygon::new(band(), c.mix(0.2 * op.max(0.2)).filled()).into_dyn()],
                Draw::Waterfall => {
                    let w = step * 0.8;
                    let grey = RGBColor(120, 120, 120);
                    let mut v: Vec<El<DB>> = Vec::with_capacity(n * 2);
                    for i in 0..n {
                        let col = rgb(if y[i] >= 0.0 { style::GAIN } else { style::LOSS });
                        v.push(Rectangle::new([(x[i] - w / 2.0, lo[i]), (x[i] + w / 2.0, hi[i])], col.mix(op).filled()).into_dyn());
                        if i + 1 < n {
                            v.push(PathElement::new(vec![(x[i] + w / 2.0, hi[i]), (x[i + 1] - w / 2.0, hi[i])], grey.stroke_width(1)).into_dyn());
                        }
                    }
                    v
                }
                Draw::ErrorBar => {
                    let cap = step * 0.15;
                    let mut v: Vec<El<DB>> = Vec::with_capacity(n * 4);
                    for i in 0..n {
                        let st = c.mix(op).stroke_width(s.width.round().max(1.0) as u32);
                        v.push(PathElement::new(vec![(x[i], lo[i]), (x[i], hi[i])], st).into_dyn());
                        v.push(PathElement::new(vec![(x[i] - cap, lo[i]), (x[i] + cap, lo[i])], st).into_dyn());
                        v.push(PathElement::new(vec![(x[i] - cap, hi[i]), (x[i] + cap, hi[i])], st).into_dyn());
                        v.push(Circle::new((x[i], y[i]), s.size.round().max(2.0) as i32, c.mix(op).filled()).into_dyn());
                    }
                    v
                }
                _ => vec![],
            }
        }
        Data::Boxes { x, stats, out, .. } => {
            let w = step * 0.6 / n_slots as f64;
            let off = (slot as f64 - (n_slots as f64 - 1.0) / 2.0) * w;
            let cap = w * 0.25;
            let mut v: Vec<El<DB>> = Vec::with_capacity(x.len() * 6 + out.len());
            for (a, b) in x.iter().zip(stats) {
                let a = a + off;
                v.push(PathElement::new(vec![(a, b[0]), (a, b[1])], c.stroke_width(1)).into_dyn());
                v.push(PathElement::new(vec![(a, b[3]), (a, b[4])], c.stroke_width(1)).into_dyn());
                v.push(PathElement::new(vec![(a - cap, b[0]), (a + cap, b[0])], c.stroke_width(1)).into_dyn());
                v.push(PathElement::new(vec![(a - cap, b[4]), (a + cap, b[4])], c.stroke_width(1)).into_dyn());
                v.push(Rectangle::new([(a - w / 2.0, b[1]), (a + w / 2.0, b[3])], c.mix(0.35 * op).filled()).into_dyn());
                v.push(Rectangle::new([(a - w / 2.0, b[1]), (a + w / 2.0, b[3])], c.stroke_width(1)).into_dyn());
                v.push(PathElement::new(vec![(a - w / 2.0, b[2]), (a + w / 2.0, b[2])], c.stroke_width(2)).into_dyn());
            }
            for o in out {
                v.push(Circle::new((o[0] + off, o[1]), 3, c.stroke_width(1)).into_dyn());
            }
            v
        }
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
        Data::Pie { .. } | Data::Grid { .. } => vec![],
    }
}

// ------------------------------------------------------------ pie / grid
fn palette_at(p: &Plan, i: usize) -> RGBColor {
    let pal = &p.spec.view.palette;
    rgb(pal[i % pal.len()])
}

fn draw_pies<DB: DrawingBackend>(area: &DrawingArea<DB, Shift>, p: &Plan, series: &[&Series], title: &str) -> Result<()> {
    let (_, fg, _) = p.spec.view.colors();
    let fg = rgb(fg);
    let fsc = p.fs;
    let font = |sz: u32| ("sans-serif", ((sz as f64 * fsc).round() as u32).max(6)).into_font().color(&fg);
    let area = if title.is_empty() { area.clone() } else { d!(area.titled(title, font(24))) };
    let parts = area.split_evenly((1, series.len()));
    for (a, s) in parts.iter().zip(series) {
        let Data::Pie { labels, values } = &s.data else { continue };
        let keep: Vec<usize> = (0..values.len()).filter(|&i| values[i].is_finite() && values[i] > 0.0).collect();
        if keep.is_empty() {
            continue;
        }
        let a = if series.len() > 1 { d!(a.titled(&s.name, font(18))) } else { a.clone() };
        let (w, h) = a.dim_in_pixel();
        // Pie draws in backend pixels: add this area's origin (matters for facets / titles)
        let (ox, oy) = a.get_base_pixel();
        let center = (ox + (w / 2) as i32, oy + (h / 2) as i32);
        let radius = (w.min(h) as f64) * 0.30;
        let vals: Vec<f64> = keep.iter().map(|&i| values[i]).collect();
        let labs: Vec<String> = keep.iter().map(|&i| labels[i].clone()).collect();
        let cols: Vec<RGBColor> = (0..keep.len()).map(|i| palette_at(p, i)).collect();
        let mut pie = Pie::new(&center, &radius, &vals, &cols, &labs);
        pie.start_angle(-90.0);
        pie.label_style(font(14));
        pie.percentages(("sans-serif", ((12.0 * fsc).round() as u32).max(6)).into_font().color(&WHITE));
        if s.draw == Draw::Donut {
            pie.donut_hole(radius * 0.5);
        }
        d!(a.draw(&pie));
    }
    Ok(())
}

fn lerp_stops(stops: &[(f64, [f64; 3])], t: f64) -> RGBColor {
    let t = t.clamp(0.0, 1.0);
    let i = stops.windows(2).position(|w| t <= w[1].0).unwrap_or(stops.len() - 2);
    let ((t0, a), (t1, b)) = (stops[i], stops[i + 1]);
    let f = if t1 > t0 { (t - t0) / (t1 - t0) } else { 0.0 };
    RGBColor((a[0] + (b[0] - a[0]) * f) as u8, (a[1] + (b[1] - a[1]) * f) as u8, (a[2] + (b[2] - a[2]) * f) as u8)
}

fn color_scale(diverging: bool, t: f64) -> RGBColor {
    const SEQ: [(f64, [f64; 3]); 5] = [(0.0, [68.0, 1.0, 84.0]), (0.25, [59.0, 82.0, 139.0]), (0.5, [33.0, 145.0, 140.0]), (0.75, [94.0, 201.0, 98.0]), (1.0, [253.0, 231.0, 37.0])];
    const DIV: [(f64, [f64; 3]); 3] = [(0.0, [44.0, 102.0, 176.0]), (0.5, [247.0, 247.0, 247.0]), (1.0, [200.0, 50.0, 50.0])];
    lerp_stops(if diverging { &DIV } else { &SEQ }, t)
}

fn draw_grids<DB: DrawingBackend>(area: &DrawingArea<DB, Shift>, p: &Plan, series: &[&Series], title: &str) -> Result<()> {
    let (_, fg, gr) = p.spec.view.colors();
    let (fg, gr) = (rgb(fg), rgb(gr));
    let fsc = p.fs;
    let font = |sz: u32| ("sans-serif", ((sz as f64 * fsc).round() as u32).max(6)).into_font().color(&fg);
    let area = if title.is_empty() { area.clone() } else { d!(area.titled(title, font(24))) };
    let parts = area.split_evenly((1, series.len()));
    for (a, s) in parts.iter().zip(series) {
        let Data::Grid { xs, ys, z, diverging } = &s.data else { continue };
        let (nx, ny) = (xs.len().max(1), ys.len().max(1));
        let (w, _) = a.dim_in_pixel();
        let (main, bar) = if w > 260 { let (m, b) = a.split_horizontally(w as i32 - 110); (m, Some(b)) } else { (a.clone(), None) };
        let (zlo, zhi) = if *diverging {
            (-1.0, 1.0)
        } else {
            let (l, h) = z.iter().copied().filter(|v| v.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY), |(l, h), v| (l.min(v), h.max(v)));
            if l.is_finite() && h > l { (l, h) } else if l.is_finite() { (l - 0.5, l + 0.5) } else { (0.0, 1.0) }
        };
        let t_of = |v: f64| (v - zlo) / (zhi - zlo);

        let mut cb = ChartBuilder::on(&main);
        cb.margin(12).x_label_area_size(42).y_label_area_size(64);
        if series.len() > 1 {
            cb.caption(&s.name, font(18));
        }
        let mut chart = d!(cb.build_cartesian_2d(-0.5f64..nx as f64 - 0.5, -0.5f64..ny as f64 - 0.5));
        let (xl, yl) = (xs.clone(), ys.clone());
        let xf = move |v: &f64| { let r = v.round(); if (v - r).abs() < 0.05 && r >= 0.0 { xl.get(r as usize).cloned().unwrap_or_default() } else { String::new() } };
        let yf = move |v: &f64| { let r = v.round(); if (v - r).abs() < 0.05 && r >= 0.0 && (r as usize) < ny { yl.get(ny - 1 - r as usize).cloned().unwrap_or_default() } else { String::new() } };
        {
            let mut m = chart.configure_mesh();
            m.disable_mesh().x_labels(nx.min(12)).y_labels(ny.min(12)).label_style(font(14)).axis_desc_style(font(16)).axis_style(fg).x_label_formatter(&xf).y_label_formatter(&yf);
            if let Some(l) = &p.spec.view.x.label { m.x_desc(l.as_str()); }
            if let Some(l) = &p.spec.view.y.label { m.y_desc(l.as_str()); }
            d!(m.draw());
        }
        let cell = |k: usize| ((k % nx) as f64, (ny - 1 - k / nx) as f64);
        d!(chart.draw_series((0..z.len()).map(|k| {
            let (cx, cy) = cell(k);
            let col = if z[k].is_finite() { color_scale(*diverging, t_of(z[k])) } else { gr };
            Rectangle::new([(cx - 0.5, cy - 0.5), (cx + 0.5, cy + 0.5)], col.filled())
        })));
        if nx * ny <= 144 {
            let sz = if nx * ny <= 36 { 14 } else { 11 };
            d!(chart.draw_series((0..z.len()).filter(|&k| z[k].is_finite()).map(|k| {
                let (cx, cy) = cell(k);
                let c = color_scale(*diverging, t_of(z[k]));
                let lum = 0.299 * c.0 as f64 + 0.587 * c.1 as f64 + 0.114 * c.2 as f64;
                let txt = if lum < 140.0 { WHITE } else { BLACK };
                let label = if *diverging { format!("{:.2}", z[k]) } else { fmt_sig(z[k], 3) };
                let st = ("sans-serif", ((sz as f64 * fsc).round() as u32).max(6)).into_font().color(&txt).pos(Pos::new(HPos::Center, VPos::Center));
                Text::new(label, (cx, cy), st)
            })));
        }

        if let Some(bar) = bar {
            let mut cb = ChartBuilder::on(&bar);
            cb.margin(12).x_label_area_size(42).y_label_area_size(52);
            let mut c2 = d!(cb.build_cartesian_2d(0f64..1f64, zlo..zhi));
            {
                let mut m = c2.configure_mesh();
                m.disable_mesh().x_labels(0).y_labels(6).label_style(font(13)).axis_style(fg).y_label_formatter(&|v: &f64| fmt_sig(*v, 3));
                d!(m.draw());
            }
            let steps = 64;
            d!(c2.draw_series((0..steps).map(|i| {
                let (a0, a1) = (zlo + (zhi - zlo) * i as f64 / steps as f64, zlo + (zhi - zlo) * (i + 1) as f64 / steps as f64);
                Rectangle::new([(0.0, a0), (1.0, a1)], color_scale(*diverging, t_of((a0 + a1) / 2.0)).filled())
            })));
        }
    }
    Ok(())
}

fn html_page(spec: &PlotSpec, svgs: &[(String, String)]) -> String {
    let (bg, fg, _) = spec.view.colors();
    let hex = |c: [u8; 3]| format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2]);
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
    let title = if spec.view.title.is_empty() { "WyvernQL plot".to_string() } else { spec.view.title.clone() };
    let mut h = format!("<!doctype html><html><head><meta charset=\"utf-8\"><title>{}</title></head><body style=\"margin:0;background:{};color:{};font-family:sans-serif\">", esc(&title), hex(bg), hex(fg));
    for (i, (key, svg)) in svgs.iter().enumerate() {
        h.push_str(&format!("<div class=\"fr\" data-label=\"{}\" style=\"display:{}\">{}</div>", esc(key), if i == 0 { "block" } else { "none" }, svg));
    }
    if svgs.len() > 1 {
        h.push_str(&format!(
            "<div style=\"padding:8px\"><button id=pp>pause</button> <input type=range id=sl min=0 max={} value=0 style=\"width:50%;vertical-align:middle\"> <span id=lab></span></div>\
<script>const fr=[...document.querySelectorAll('.fr')];let i=0,play=true;const sl=document.getElementById('sl'),lab=document.getElementById('lab'),pp=document.getElementById('pp');\
function show(k){{fr.forEach((e,j)=>e.style.display=j==k?'block':'none');sl.value=k;lab.textContent=fr[k].dataset.label;i=k}}\
sl.oninput=()=>show(+sl.value);pp.onclick=()=>{{play=!play;pp.textContent=play?'pause':'play'}};show(0);\
setInterval(()=>{{if(play)show((i+1)%fr.length)}},{});</script>",
            svgs.len() - 1,
            1000 / spec.fps.max(1)
        ));
    }
    h.push_str("</body></html>");
    h
}

