//! The interactive window (eframe + egui_plot). Only draws; all data work happens on
//! the polling thread, so the UI stays at display refresh rate.
//!
//! * FACET / LAYOUT: one plot per facet value in a grid (axes linked and shared).
//! * ANIMATE: a play / pause button and a frame slider step through the frame values.
//! * CONTROLS: sliders, dropdowns, checkboxes and buttons in a panel; changes go back to
//!   the polling thread through `UiTx`.
//! * SECONDARY: egui_plot has one value scale per plot, so secondary series are mapped
//!   linearly onto the primary scale and the right-hand axis labels undo the mapping.
//! * BUBBLE: radius follows the SIZE column (bucketed into a few radii, one item each).

use crate::data::{Data, Prepared, Series};
use crate::error::{PlotError, Result};
use crate::params::{ControlSpec, CtlKind, ParamValue};
use crate::realtime::{read_msg, write_msg, Msg, UiMsg, HOOK_INSTALLED, VIEWER_ARG};
use crate::spec::{AxisView, Draw, Legend, Tx, ViewSpec};
use crate::style::{GAIN, LOSS};
use crate::util::{fmt_num, fmt_sig, fmt_time_span, min_step};
use eframe::egui::{self, Color32};
use egui_plot::{
    AxisHints, Bar, BarChart, BoxElem, BoxPlot, BoxSpread, Corner, HLine, HPlacement, Legend as PlotLegend, Line, Plot, PlotPoint, PlotUi, Points, Polygon, Text, VLine,
};
use std::io::BufReader;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Lets the polling thread wake the UI as soon as data arrives (no idle repaint loop).
pub type Waker = Arc<OnceLock<egui::Context>>;

/// Sends a control change to the polling thread.
pub type UiTx = Box<dyn Fn(UiMsg) + Send>;

pub fn wake(w: &Waker) {
    if let Some(c) = w.get() {
        c.request_repaint();
    }
}

/// Call first thing in `main()`. In the host it returns `false` immediately (and
/// enables the process back end). When the process was started as a plot viewer it
/// opens the window on the main thread and exits when the window is closed.
pub fn maybe_run_viewer() -> bool {
    HOOK_INSTALLED.store(true, Relaxed);
    if std::env::args().nth(1).as_deref() != Some(VIEWER_ARG) {
        return false;
    }
    let mut stdin = BufReader::new(std::io::stdin());
    let Ok(Msg::Init { view, title }) = read_msg::<Msg>(&mut stdin) else { std::process::exit(2) };
    let (tx, rx) = mpsc::channel();
    let waker: Waker = Waker::default();
    let w2 = waker.clone();
    std::thread::spawn(move || {
        loop {
            match read_msg::<Msg>(&mut stdin) {
                Ok(m) => {
                    if tx.send(m).is_err() {
                        return;
                    }
                    wake(&w2);
                }
                Err(_) => {
                    // host went away: close the window
                    if let Some(c) = w2.get() {
                        c.send_viewport_cmd(egui::ViewportCommand::Close);
                        c.request_repaint();
                    }
                    return;
                }
            }
        }
    });
    // control changes travel back on stdout (the host reads the child's stdout)
    let out = Mutex::new(std::io::BufWriter::new(std::io::stdout()));
    let ui_tx: UiTx = Box::new(move |m| {
        if let Ok(mut o) = out.lock() {
            let _ = write_msg(&mut *o, &m);
        }
    });
    let size = view.size;
    let code = match run(rx, waker, view, title, size, false, ui_tx) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("wyvern plot viewer: {e}");
            1
        }
    };
    std::process::exit(code)
}

pub(crate) fn run(rx: mpsc::Receiver<Msg>, waker: Waker, view: ViewSpec, title: String, size: (u32, u32), any_thread: bool, ui_tx: UiTx) -> Result<()> {
    let mut opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([size.0 as f32, size.1 as f32]).with_title(title.clone()),
        ..Default::default()
    };
    if any_thread {
        opts.event_loop_builder = Some(Box::new(|b| allow_any_thread(b)));
    }
    eframe::run_native(
        &title,
        opts,
        Box::new(move |cc| {
            let _ = waker.set(cc.egui_ctx.clone());
            let mut vis = if view.dark { egui::Visuals::dark() } else { egui::Visuals::light() };
            if let Some(bg) = view.background {
                vis.panel_fill = Color32::from_rgb(bg[0], bg[1], bg[2]);
            }
            cc.egui_ctx.set_visuals(vis);
            let controls = view.controls.iter().map(|c| (c.clone(), c.default.clone())).collect();
            Ok(Box::new(App { rx, view, prep: Prepared::default(), status: String::new(), paused: false, reset: false, ui_tx, controls, frame_idx: 0, playing: true, last_step: Instant::now() }))
        }),
    )
    .map_err(|e| PlotError::Render(e.to_string()))
}

#[allow(unused_variables)]
fn allow_any_thread(b: &mut eframe::EventLoopBuilder<eframe::UserEvent>) {
    #[cfg(target_os = "windows")]
    {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        b.with_any_thread(true);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use winit::platform::{wayland::EventLoopBuilderExtWayland, x11::EventLoopBuilderExtX11};
        EventLoopBuilderExtX11::with_any_thread(b, true);
        EventLoopBuilderExtWayland::with_any_thread(b, true);
    }
}

struct App {
    rx: mpsc::Receiver<Msg>,
    view: ViewSpec,
    prep: Prepared,
    status: String,
    paused: bool,
    reset: bool,
    ui_tx: UiTx,
    /// each control with the value the window currently shows
    controls: Vec<(ControlSpec, ParamValue)>,
    frame_idx: usize,
    playing: bool,
    last_step: Instant,
}

fn col(c: [u8; 3], opacity: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], (opacity.clamp(0.0, 1.0) * 255.0) as u8)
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

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        // Drain everything queued; only the newest data matters.
        let mut latest = None;
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Data(p) => latest = Some(p),
                Msg::Status(s) => self.status = s,
                Msg::Close => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
                Msg::Init { .. } | Msg::Tick => {}
            }
        }
        if let (Some(p), false) = (latest, self.paused) {
            self.prep = p;
            self.status.clear();
        }

        // animation frames (ANIMATE): distinct frame keys in data order
        let frames = if self.view.animate_fps.is_some() { unique(self.prep.series.iter().map(|s| s.frame.clone())) } else { vec![] };
        let nframes = frames.len();
        if nframes > 0 {
            self.frame_idx = self.frame_idx.min(nframes - 1);
        }
        if let (Some(fps), true, true) = (self.view.animate_fps, self.playing, nframes > 1) {
            let dt = Duration::from_secs_f64(1.0 / fps.max(1) as f64);
            if self.last_step.elapsed() >= dt {
                self.frame_idx = (self.frame_idx + 1) % nframes;
                self.last_step = Instant::now();
            }
            ctx.request_repaint_after(dt);
        }

        egui::TopBottomPanel::top("bar").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut self.paused, "Pause");
                self.reset |= ui.button("Reset view").clicked();
                let n: usize = self.prep.series.len();
                ui.label(format!("{n} series"));
                if nframes > 1 {
                    ui.separator();
                    if ui.button(if self.playing { "⏸" } else { "▶" }).clicked() {
                        self.playing = !self.playing;
                        self.last_step = Instant::now();
                    }
                    let mut i = self.frame_idx;
                    if ui.add(egui::Slider::new(&mut i, 0..=nframes - 1).show_value(false)).changed() {
                        self.frame_idx = i;
                        self.playing = false;
                    }
                    ui.label(&frames[self.frame_idx]);
                }
                if !self.status.is_empty() {
                    ui.colored_label(Color32::LIGHT_RED, &self.status);
                }
            });
            if !self.controls.is_empty() {
                ui.separator();
                let App { controls, ui_tx, .. } = self;
                controls_ui(ui, controls, ui_tx);
            }
        });
        egui::CentralPanel::default().show(ctx, |ui| self.plots(ui, &frames));
    }
}

/// Draws the CONTROLS widgets; a change is sent when a slider is released (not on every
/// drag step), at once for the other kinds.
fn controls_ui(ui: &mut egui::Ui, controls: &mut [(ControlSpec, ParamValue)], tx: &UiTx) {
    ui.horizontal_wrapped(|ui| {
        for (c, v) in controls.iter_mut() {
            match c.kind {
                CtlKind::Slider => {
                    ui.label(&c.label);
                    let mut n = v.as_f64();
                    let mut sl = egui::Slider::new(&mut n, c.min..=c.max);
                    if c.step > 0.0 {
                        sl = sl.step_by(c.step);
                    }
                    let r = ui.add(sl);
                    if r.changed() {
                        *v = ParamValue::Num(n);
                    }
                    if r.drag_stopped() || (r.changed() && !r.dragged()) {
                        tx(UiMsg::Set(c.name.clone(), ParamValue::Num(n)));
                    }
                }
                CtlKind::Dropdown => {
                    ui.label(&c.label);
                    let mut sel = v.as_text();
                    let before = sel.clone();
                    egui::ComboBox::from_id_salt(&c.name).selected_text(sel.clone()).show_ui(ui, |ui| {
                        for o in &c.options {
                            ui.selectable_value(&mut sel, o.clone(), o);
                        }
                    });
                    if sel != before {
                        *v = ParamValue::Str(sel.clone());
                        tx(UiMsg::Set(c.name.clone(), ParamValue::Str(sel)));
                    }
                }
                CtlKind::Checkbox => {
                    let mut b = v.as_bool();
                    if ui.checkbox(&mut b, &c.label).changed() {
                        *v = ParamValue::Bool(b);
                        tx(UiMsg::Set(c.name.clone(), ParamValue::Bool(b)));
                    }
                }
                CtlKind::Button => {
                    if ui.button(&c.label).clicked() {
                        tx(UiMsg::Press(c.name.clone()));
                    }
                }
            }
            ui.add_space(8.0);
        }
    });
}

// ------------------------------------------------------------------- geometry
/// `y2' = a + b * y2`: where a secondary value lands on the primary scale.
#[derive(Clone, Copy)]
struct Lin {
    a: f64,
    b: f64,
}
impl Lin {
    fn fwd(self, v: f64) -> f64 {
        self.a + self.b * v
    }
    fn inv(self, v: f64) -> f64 {
        (v - self.a) / self.b
    }
}

/// Everything a plot needs that spans all series / facets / frames.
struct Globals<'a> {
    view: &'a ViewSpec,
    xtx: Tx,
    ytx: Tx,
    y2tx: Tx,
    y2: Option<Lin>,
    step: f64,
    hbar: bool,
    /// shared axis extents `[x, y]` (drawn units) so facets / frames line up
    ext: [Option<(f64, f64)>; 2],
    stable: bool,
}

fn has_cats(s: &Series) -> bool {
    match &s.data {
        Data::Xy { cats, .. } | Data::Range { cats, .. } | Data::Boxes { cats, .. } => !cats.is_empty(),
        _ => false,
    }
}

fn pad((lo, hi): (f64, f64)) -> (f64, f64) {
    if hi > lo { (lo - (hi - lo) * 0.05, hi + (hi - lo) * 0.05) } else { (lo - 1.0, hi + 1.0) }
}

impl<'a> Globals<'a> {
    fn new(view: &'a ViewSpec, series: &[Series], x_time: bool, stable: bool) -> Globals<'a> {
        let ytx = view.y.tx.unwrap_or(Tx::Linear);
        let xtx = view.x.tx.unwrap_or(if x_time { Tx::Time } else { Tx::Linear });
        let y2tx = view.y2.tx.unwrap_or(ytx);
        let hbar = !series.is_empty() && series.iter().all(|s| s.draw == Draw::HBar);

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

        // extents in drawn units: [x, y, y2] (the secondary one in its own scale)
        let mut e: [Option<(f64, f64)>; 3] = [None; 3];
        let mut grow = |i: usize, vals: &mut dyn Iterator<Item = f64>| {
            for v in vals.filter(|v| v.is_finite()) {
                e[i] = Some(e[i].map_or((v, v), |(a, b)| (a.min(v), b.max(v))));
            }
        };
        for s in series {
            let ty = if s.secondary { y2tx } else { ytx };
            let yi = if s.secondary { 2 } else { 1 };
            let xf = |v: &f64| if has_cats(s) { *v } else { xtx.fwd(*v) };
            match &s.data {
                Data::Xy { x, y, .. } => {
                    grow(0, &mut x.iter().map(xf));
                    grow(yi, &mut y.iter().map(|v| ty.fwd(*v)));
                }
                Data::Candles { t, h, l, .. } => {
                    grow(0, &mut t.iter().map(|v| xtx.fwd(*v)));
                    grow(yi, &mut h.iter().chain(l.iter()).map(|v| ty.fwd(*v)));
                }
                Data::Hist { lo, width, counts } => {
                    grow(0, &mut [*lo, lo + width * counts.len() as f64].into_iter());
                    grow(yi, &mut [0.0, counts.iter().copied().fold(0.0, f64::max)].into_iter());
                }
                Data::Range { x, y, lo, hi, .. } => {
                    grow(0, &mut x.iter().map(xf));
                    grow(yi, &mut lo.iter().chain(hi.iter()).chain(y.iter()).map(|v| ty.fwd(*v)));
                }
                Data::Boxes { x, stats, out, .. } => {
                    grow(0, &mut x.iter().map(xf));
                    grow(yi, &mut stats.iter().flat_map(|b| [b[0], b[4]]).chain(out.iter().map(|o| o[1])).map(|v| ty.fwd(v)));
                }
                Data::Pie { .. } | Data::Grid { .. } => {}
            }
        }
        // secondary -> primary mapping (user Y2RANGE wins over the data extent)
        let user = |a: &AxisView, t: Tx, r: (f64, f64)| (a.lo.map_or(r.0, |v| t.fwd(v)), a.hi.map_or(r.1, |v| t.fwd(v)));
        let y2 = match (e[1], e[2]) {
            (p, Some(s)) => {
                let (pl, ph) = pad(user(&view.y, ytx, p.unwrap_or(s)));
                let (sl, sh) = pad(user(&view.y2, y2tx, s));
                let b = (ph - pl) / (sh - sl);
                let lin = Lin { a: pl - b * sl, b };
                e[1] = Some((pl, ph));
                Some(lin)
            }
            _ => None,
        };
        // with HBAR the value axis is horizontal
        let ext = if hbar { [e[1], e[0]] } else { [e[0], e[1]] };
        Globals { view, xtx, ytx, y2tx, y2, step, hbar, ext, stable }
    }
}

// ------------------------------------------------------------------- plots
impl App {
    fn plots(&mut self, ui: &mut egui::Ui, frames: &[String]) {
        let reset = std::mem::take(&mut self.reset);
        let v = &self.view;
        let animating = frames.len() > 1;
        let cur_frame = frames.get(self.frame_idx).cloned().unwrap_or_default();
        let facets = unique(self.prep.series.iter().map(|s| s.facet.clone()));
        let g = Globals::new(v, &self.prep.series, self.prep.x_time, animating || facets.len() > 1);

        let mut title = v.title.clone();
        if animating {
            title = if title.is_empty() { cur_frame.clone() } else { format!("{title} — {cur_frame}") };
        }
        if !title.is_empty() {
            ui.label(egui::RichText::new(&title).heading());
        }
        if !v.subtitle.is_empty() {
            ui.label(egui::RichText::new(&v.subtitle).weak());
        }

        let visible = |facet: Option<&String>| -> Vec<&Series> {
            self.prep.series.iter().filter(|s| (!animating || s.frame == cur_frame) && facet.map_or(true, |f| &s.facet == f)).collect()
        };
        let total = self.prep.series.len();
        if facets.len() <= 1 {
            plot_one(ui, ("wyvern_plot", 0usize), &visible(None), &g, total, None, reset);
            return;
        }
        let n = facets.len();
        let (rows, cols) = v.layout.map(|(r, c)| (r as usize, c as usize)).unwrap_or_else(|| {
            let c = v.facet_cols.map(|c| c as usize).unwrap_or((n as f64).sqrt().ceil() as usize).max(1);
            (n.div_ceil(c), c)
        });
        let cols = cols.max(1);
        let rows = rows.max(1).max(n.div_ceil(cols));
        let avail = ui.available_rect_before_wrap();
        let (cw, ch) = (avail.width() / cols as f32, avail.height() / rows as f32);
        for (i, f) in facets.iter().enumerate() {
            let rect = egui::Rect::from_min_size(avail.min + egui::vec2((i % cols) as f32 * cw, (i / cols) as f32 * ch), egui::vec2(cw, ch));
            ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                ui.vertical_centered(|ui| ui.strong(if f.is_empty() { "(none)" } else { f }));
                let size = egui::vec2((cw - 8.0).max(60.0), (ch - 30.0).max(60.0));
                let vis = visible(Some(f));
                let n_vis = vis.len();
                plot_one(ui, ("wyvern_plot", i), &vis, &g, n_vis, Some(size), reset);
            });
        }
    }
}

fn plot_one(ui: &mut egui::Ui, id: (&str, usize), series: &[&Series], g: &Globals, total: usize, size: Option<egui::Vec2>, reset: bool) {
    let v = g.view;
    let (xtx, ytx, hbar) = (g.xtx, g.ytx, g.hbar);
    let cats: Vec<String> = series
        .iter()
        .find_map(|s| match &s.data {
            Data::Xy { cats, .. } | Data::Range { cats, .. } | Data::Boxes { cats, .. } if !cats.is_empty() => Some(cats.clone()),
            _ => None,
        })
        .unwrap_or_default();

    let mut plot = Plot::new(id).show_grid(v.grid);
    if let Some(s) = size {
        plot = plot.width(s.x).height(s.y);
    }
    if v.legend != Legend::Hidden && (v.legend != Legend::Auto || total > 1) {
        let corner = match v.legend {
            Legend::TopLeft | Legend::Left | Legend::Top => Corner::LeftTop,
            Legend::BottomLeft => Corner::LeftBottom,
            Legend::BottomRight | Legend::Bottom => Corner::RightBottom,
            _ => Corner::RightTop,
        };
        plot = plot.legend(PlotLegend::default().position(corner));
    }
    if g.stable {
        plot = plot.link_axis(egui::Id::new("wyvern_linked"), egui::Vec2b::new(true, true));
        if let Some((lo, hi)) = g.ext[0] {
            plot = plot.include_x(lo).include_x(hi);
        }
        if let Some((lo, hi)) = g.ext[1] {
            plot = plot.include_y(lo).include_y(hi);
        }
    } else if let Some((lo, hi)) = g.ext[1].filter(|_| g.y2.is_some()) {
        plot = plot.include_y(lo).include_y(hi);
    }
    // user XRANGE / YRANGE (a half-open range only extends the view)
    let (xr, yr, xt, yt) = if hbar { (&v.y, &v.x, ytx, xtx) } else { (&v.x, &v.y, xtx, ytx) };
    plot = apply_range(plot, xr, xt, true);
    if g.y2.is_none() {
        plot = apply_range(plot, yr, yt, false);
    }

    let (xl, yl) = if hbar { (&v.y.label, &v.x.label) } else { (&v.x.label, &v.y.label) };
    if let Some(l) = xl {
        plot = plot.x_axis_label(l.clone());
    }
    {
        let cats = cats.clone();
        plot = plot.x_axis_formatter(move |mark, range| {
            if hbar {
                return fmt_num(ytx.inv(mark.value));
            }
            if !cats.is_empty() {
                return cat_label(&cats, mark.value);
            }
            if xtx == Tx::Time { fmt_time_span(mark.value, range.end() - range.start()) } else { fmt_num(xtx.inv(mark.value)) }
        });
    }
    match g.y2 {
        Some(lin) => {
            let y2tx = g.y2tx;
            let mut left = AxisHints::new_y().placement(HPlacement::Left).formatter(move |m, _| fmt_num(ytx.inv(m.value)));
            let mut right = AxisHints::new_y().placement(HPlacement::Right).formatter(move |m, _| fmt_sig(y2tx.inv(lin.inv(m.value)), 4));
            if let Some(l) = yl {
                left = left.label(l.clone());
            }
            if let Some(l) = &v.y2.label {
                right = right.label(l.clone());
            }
            plot = plot.custom_y_axes(vec![left, right]);
        }
        None => {
            if let Some(l) = yl {
                plot = plot.y_axis_label(l.clone());
            }
            let cats = cats.clone();
            plot = plot.y_axis_formatter(move |mark, _| if hbar { cat_label(&cats, mark.value) } else { fmt_num(ytx.inv(mark.value)) });
        }
    }
    if reset {
        plot = plot.reset();
    }

    let n_bars = series.iter().filter(|s| matches!(s.draw, Draw::Bar | Draw::HBar)).count().max(1);
    let n_boxes = series.iter().filter(|s| s.draw == Draw::Boxplot).count().max(1);
    plot.show(ui, |p| {
        let (mut bar_slot, mut box_slot) = (0usize, 0usize);
        for s in series {
            let (slot, n) = match s.draw {
                Draw::Bar | Draw::HBar => {
                    bar_slot += 1;
                    (bar_slot - 1, n_bars)
                }
                Draw::Boxplot => {
                    box_slot += 1;
                    (box_slot - 1, n_boxes)
                }
                _ => (0, 1),
            };
            draw_series(p, s, g, slot, n);
        }
        let fg = col(v.colors().1, 0.6);
        for (horizontal, value, label) in &v.ref_lines {
            // `horizontal` refers to the data's y axis; with HBAR that is the drawn x axis
            match (*horizontal, hbar) {
                (true, false) => p.hline(HLine::new(label.clone(), ytx.fwd(*value)).color(fg)),
                (false, false) => p.vline(VLine::new(label.clone(), xtx.fwd(*value)).color(fg)),
                (true, true) => p.vline(VLine::new(label.clone(), ytx.fwd(*value)).color(fg)),
                (false, true) => p.hline(HLine::new(label.clone(), xtx.fwd(*value)).color(fg)),
            }
        }
    });
}

fn cat_label(cats: &[String], v: f64) -> String {
    let r = v.round();
    if (v - r).abs() < 0.05 && r >= 0.0 { cats.get(r as usize).cloned().unwrap_or_default() } else { String::new() }
}

fn apply_range<'a>(plot: Plot<'a>, a: &AxisView, t: Tx, horizontal: bool) -> Plot<'a> {
    match (a.lo.map(|v| t.fwd(v)), a.hi.map(|v| t.fwd(v))) {
        (Some(lo), Some(hi)) if lo.is_finite() && hi.is_finite() && lo < hi => {
            if horizontal { plot.default_x_bounds(lo, hi) } else { plot.default_y_bounds(lo, hi) }
        }
        (lo, hi) => {
            let mut p = plot;
            for b in [lo, hi].into_iter().flatten().filter(|b| b.is_finite()) {
                p = if horizontal { p.include_x(b) } else { p.include_y(b) };
            }
            p
        }
    }
}

// ------------------------------------------------------------------- series
fn draw_series(p: &mut PlotUi, s: &Series, g: &Globals, slot: usize, n_slots: usize) {
    let ty = if s.secondary { g.y2tx } else { g.ytx };
    let lin = if s.secondary { g.y2 } else { None };
    // data value -> drawn y (axis transform, then the secondary mapping)
    let yv = move |v: f64| {
        let t = ty.fwd(v);
        lin.map_or(t, |l| l.fwd(t))
    };
    let cat = has_cats(s);
    let xtx = g.xtx;
    let xf = move |v: f64| if cat { v } else { xtx.fwd(v) };
    let (c, name) = (col(s.color, s.opacity), s.name.clone());
    let step = g.step;
    let slot_w = step * 0.8 / n_slots as f64;
    let off = (slot as f64 - (n_slots as f64 - 1.0) / 2.0) * slot_w;

    match &s.data {
        Data::Xy { x, y, s: sz, .. } => {
            let pts = |stepped: bool| -> Vec<[f64; 2]> {
                let mut out = Vec::with_capacity(x.len() * if stepped { 2 } else { 1 });
                for i in 0..x.len() {
                    let (a, b) = (xf(x[i]), yv(y[i]));
                    if stepped && i > 0 {
                        let prev = yv(y[i - 1]);
                        if prev.is_finite() {
                            out.push([a, prev]);
                        }
                    }
                    if a.is_finite() && b.is_finite() {
                        out.push([a, b]);
                    }
                }
                out
            };
            match s.draw {
                Draw::Line => p.line(Line::new(name, pts(false)).color(c).width(s.width)),
                Draw::Step => p.line(Line::new(name, pts(true)).color(c).width(s.width)),
                Draw::Area => {
                    let base = yv(0.0);
                    p.line(Line::new(name, pts(false)).color(c).width(s.width).fill(if base.is_finite() { base as f32 } else { 0.0 }))
                }
                Draw::Scatter => p.points(Points::new(name, pts(false)).color(c).radius(s.size)),
                Draw::Bubble => {
                    if sz.is_empty() {
                        p.points(Points::new(name, pts(false)).color(col(s.color, 0.6 * s.opacity)).radius(s.size));
                    } else {
                        // radius 3..17 px like the static renderer, bucketed into 12 levels
                        let max = sz.iter().copied().filter(|v| v.is_finite()).fold(f64::MIN_POSITIVE, f64::max);
                        let mut buckets: Vec<Vec<[f64; 2]>> = vec![Vec::new(); 12];
                        for i in 0..x.len() {
                            let (a, b) = (xf(x[i]), yv(y[i]));
                            if a.is_finite() && b.is_finite() {
                                let r = (sz.get(i).copied().unwrap_or(max).max(0.0) / max).sqrt();
                                buckets[((r * 11.0).round() as usize).min(11)].push([a, b]);
                            }
                        }
                        for (k, b) in buckets.into_iter().enumerate() {
                            if !b.is_empty() {
                                // same name for every bucket: the legend merges them into one entry
                                p.points(Points::new(name.clone(), b).color(col(s.color, 0.6 * s.opacity)).radius(3.0 + 14.0 * k as f32 / 11.0));
                            }
                        }
                    }
                }
                Draw::Bar | Draw::HBar => {
                    let base = if s.secondary { yv(0.0) } else { 0.0 };
                    let bars = x
                        .iter()
                        .zip(y)
                        .filter(|(a, b)| a.is_finite() && yv(**b).is_finite())
                        .map(|(a, b)| {
                            let bar = Bar::new(xf(*a) + off, yv(*b) - base).width(slot_w).fill(c);
                            if base != 0.0 && base.is_finite() { bar.base_offset(base) } else { bar }
                        })
                        .collect();
                    let chart = BarChart::new(name, bars).color(c);
                    p.bar_chart(if s.draw == Draw::HBar { chart.horizontal() } else { chart });
                }
                Draw::Labels => {
                    // the label text is the raw value, kept in `s`
                    for i in 0..x.len().min(sz.len()) {
                        let (a, b) = (xf(x[i]), yv(y[i]));
                        if a.is_finite() && b.is_finite() {
                            p.text(Text::new("", PlotPoint::new(a, b), egui::RichText::new(fmt_sig(sz[i], 4)).size(11.0)).color(c).anchor(egui::Align2::CENTER_BOTTOM));
                        }
                    }
                }
                _ => {}
            }
        }
        Data::Hist { lo, width, counts } => {
            let bars = counts.iter().enumerate().map(|(i, n)| Bar::new(lo + width * (i as f64 + 0.5), *n).width(*width).fill(c)).collect();
            p.bar_chart(BarChart::new(name, bars).color(c));
        }
        Data::Candles { t, o, h, l, c: cl } => {
            let w = step * 0.7;
            let elems = (0..t.len())
                .map(|i| {
                    let (lo, hi) = (yv(o[i]).min(yv(cl[i])), yv(o[i]).max(yv(cl[i])));
                    let colr = col(if cl[i] >= o[i] { GAIN } else { LOSS }, 1.0);
                    BoxElem::new(xtx.fwd(t[i]), BoxSpread::new(yv(l[i]), lo, (lo + hi) / 2.0, hi, yv(h[i])))
                        .box_width(w)
                        .whisker_width(0.0)
                        .fill(colr)
                        .stroke(egui::Stroke::new(1.0_f32, colr))
                })
                .collect();
            p.box_plot(BoxPlot::new(name, elems));
        }
        Data::Range { x, y, lo, hi, .. } => {
            let n = x.len();
            let poly = || -> Vec<[f64; 2]> { (0..n).map(|i| [xf(x[i]), yv(hi[i])]).chain((0..n).rev().map(|i| [xf(x[i]), yv(lo[i])])).filter(|q| q[0].is_finite() && q[1].is_finite()).collect() };
            match s.draw {
                Draw::StackedBar => {
                    let w = step * 0.8;
                    let bars = (0..n).filter(|&i| yv(lo[i]).is_finite() && yv(hi[i]).is_finite()).map(|i| Bar::new(xf(x[i]), yv(hi[i]) - yv(lo[i])).base_offset(yv(lo[i])).width(w).fill(c)).collect();
                    p.bar_chart(BarChart::new(name, bars).color(c));
                }
                Draw::Waterfall => {
                    // gain / loss colouring; one chart per sign
                    let w = step * 0.8;
                    for gain in [true, false] {
                        let bars: Vec<Bar> = (0..n)
                            .filter(|&i| (y[i] >= 0.0) == gain && yv(lo[i]).is_finite() && yv(hi[i]).is_finite())
                            .map(|i| Bar::new(xf(x[i]), yv(hi[i]) - yv(lo[i])).base_offset(yv(lo[i])).width(w).fill(col(if gain { GAIN } else { LOSS }, s.opacity)))
                            .collect();
                        if !bars.is_empty() {
                            p.bar_chart(BarChart::new(if gain { name.clone() } else { String::new() }, bars));
                        }
                    }
                }
                Draw::StackedArea => {
                    p.polygon(Polygon::new(name.clone(), poly()).fill_color(col(s.color, 0.6 * s.opacity)).stroke(egui::Stroke::NONE));
                    p.line(Line::new("", (0..n).map(|i| [xf(x[i]), yv(hi[i])]).filter(|q| q[1].is_finite()).collect::<Vec<_>>()).color(c).width(s.width));
                }
                Draw::Band => {
                    p.polygon(Polygon::new(name, poly()).fill_color(col(s.color, 0.2)).stroke(egui::Stroke::NONE));
                }
                Draw::ErrorBar => {
                    let cap = step * 0.3;
                    let elems = (0..n)
                        .filter(|&i| yv(lo[i]).is_finite() && yv(hi[i]).is_finite())
                        .map(|i| BoxElem::new(xf(x[i]), BoxSpread::new(yv(lo[i]), yv(y[i]), yv(y[i]), yv(y[i]), yv(hi[i]))).box_width(0.0).whisker_width(cap).stroke(egui::Stroke::new(s.width, c)))
                        .collect();
                    p.box_plot(BoxPlot::new(name.clone(), elems).color(c));
                    p.points(Points::new("", (0..n).map(|i| [xf(x[i]), yv(y[i])]).filter(|q| q[1].is_finite()).collect::<Vec<_>>()).color(c).radius(s.size.max(2.0)));
                }
                _ => {}
            }
        }
        Data::Boxes { x, stats, out, .. } => {
            let w = step * 0.6 / n_slots as f64;
            let off = (slot as f64 - (n_slots as f64 - 1.0) / 2.0) * w;
            let elems = x
                .iter()
                .zip(stats)
                .filter(|(_, b)| b.iter().all(|v| yv(*v).is_finite()))
                .map(|(a, b)| {
                    BoxElem::new(xf(*a) + off, BoxSpread::new(yv(b[0]), yv(b[1]), yv(b[2]), yv(b[3]), yv(b[4])))
                        .box_width(w)
                        .whisker_width(w * 0.5)
                        .fill(col(s.color, 0.35 * s.opacity))
                        .stroke(egui::Stroke::new(1.5_f32, c))
                })
                .collect();
            p.box_plot(BoxPlot::new(name, elems).color(c));
            let pts: Vec<[f64; 2]> = out.iter().map(|o| [xf(o[0]) + off, yv(o[1])]).filter(|q| q[1].is_finite()).collect();
            if !pts.is_empty() {
                p.points(Points::new("", pts).color(c).radius(3.0_f32).filled(false));
            }
        }
        // rejected by `PlotSpec::from_ast` for realtime plots
        Data::Pie { .. } | Data::Grid { .. } => {}
    }
}

