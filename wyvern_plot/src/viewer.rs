//! The interactive window (eframe + egui_plot). Only draws; all data work happens on
//! the polling thread, so the UI stays at display refresh rate.

use crate::data::{Data, Prepared};
use crate::error::{PlotError, Result};
use crate::realtime::{read_msg, Msg, HOOK_INSTALLED, VIEWER_ARG};
use crate::spec::{Draw, Legend, Tx, ViewSpec};
use crate::style::{theme, GAIN, LOSS};
use crate::util::{fmt_num, fmt_time_span, min_step};
use eframe::egui::{self, Color32};
use egui_plot::{Bar, BarChart, BoxElem, BoxPlot, BoxSpread, Corner, HLine, Legend as PlotLegend, Line, Plot, Points, VLine};
use std::io::BufReader;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{mpsc, Arc, OnceLock};

/// Lets the polling thread wake the UI as soon as data arrives (no idle repaint loop).
pub type Waker = Arc<OnceLock<egui::Context>>;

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
    let Ok(Msg::Init { view, title }) = read_msg(&mut stdin) else { std::process::exit(2) };
    let (tx, rx) = mpsc::channel();
    let waker: Waker = Waker::default();
    let w2 = waker.clone();
    std::thread::spawn(move || {
        loop {
            match read_msg(&mut stdin) {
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
    let size = view.size;
    let code = match run(rx, waker, view, title, size, false) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("wyvern plot viewer: {e}");
            1
        }
    };
    std::process::exit(code)
}

pub(crate) fn run(rx: mpsc::Receiver<Msg>, waker: Waker, view: ViewSpec, title: String, size: (u32, u32), any_thread: bool) -> Result<()> {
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
            cc.egui_ctx.set_visuals(if view.dark { egui::Visuals::dark() } else { egui::Visuals::light() });
            Ok(Box::new(App { rx, view, prep: Prepared::default(), status: String::new(), paused: false, reset: false }))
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
}

fn col(c: [u8; 3], opacity: f32) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], (opacity.clamp(0.0, 1.0) * 255.0) as u8)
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
        egui::TopBottomPanel::top("bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.paused, "Pause");
                self.reset |= ui.button("Reset view").clicked();
                let n: usize = self.prep.series.len();
                ui.label(format!("{n} series"));
                if !self.status.is_empty() {
                    ui.colored_label(Color32::LIGHT_RED, &self.status);
                }
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| self.plot(ui));
    }
}

impl App {
    fn plot(&mut self, ui: &mut egui::Ui) {
        let v = &self.view;
        let ytx = v.y.tx.unwrap_or(Tx::Linear);
        let xtx = v.x.tx.unwrap_or(if self.prep.x_time { Tx::Time } else { Tx::Linear });
        let cats: Vec<String> = self
            .prep
            .series
            .iter()
            .find_map(|s| if let Data::Xy { cats, .. } = &s.data { Some(cats.clone()).filter(|c| !c.is_empty()) } else { None })
            .unwrap_or_default();

        let mut plot = Plot::new("wyvern_plot").show_grid(v.grid);
        if v.legend != Legend::Hidden && (v.legend != Legend::Auto || self.prep.series.len() > 1) {
            let corner = match v.legend {
                Legend::TopLeft | Legend::Left | Legend::Top => Corner::LeftTop,
                Legend::BottomLeft => Corner::LeftBottom,
                Legend::BottomRight | Legend::Bottom => Corner::RightBottom,
                _ => Corner::RightTop,
            };
            plot = plot.legend(PlotLegend::default().position(corner));
        }
        if let Some(l) = &v.x.label {
            plot = plot.x_axis_label(l.clone());
        }
        if let Some(l) = &v.y.label {
            plot = plot.y_axis_label(l.clone());
        }
        let span = std::cell::Cell::new(1.0f64);
        plot = plot
            .x_axis_formatter(move |mark, range| {
                if !cats.is_empty() {
                    let r = mark.value.round();
                    return if (mark.value - r).abs() < 0.05 && r >= 0.0 { cats.get(r as usize).cloned().unwrap_or_default() } else { String::new() };
                }
                if xtx == Tx::Time { fmt_time_span(mark.value, range.end() - range.start()) } else { fmt_num(xtx.inv(mark.value)) }
            })
            .y_axis_formatter(move |mark, _| fmt_num(ytx.inv(mark.value)));
        let _ = span;
        if std::mem::take(&mut self.reset) {
            plot = plot.reset();
        }

        let (series, ref_lines) = (&self.prep.series, &v.ref_lines);
        plot.show(ui, |p| {
            for s in series {
                let t = if s.secondary { v.y2.tx.unwrap_or(ytx) } else { ytx };
                let (c, name) = (col(s.color, s.opacity), s.name.clone());
                match &s.data {
                    Data::Xy { x, y, .. } => {
                        let pts = |step: bool| -> Vec<[f64; 2]> {
                            let mut out = Vec::with_capacity(x.len() * if step { 2 } else { 1 });
                            for i in 0..x.len() {
                                let (a, b) = (x[i], t.fwd(y[i]));
                                if step && i > 0 {
                                    out.push([a, t.fwd(y[i - 1])]);
                                }
                                if b.is_finite() {
                                    out.push([a, b]);
                                }
                            }
                            out
                        };
                        match s.draw {
                            Draw::Line => p.line(Line::new(name, pts(false)).color(c).width(s.width)),
                            Draw::Step => p.line(Line::new(name, pts(true)).color(c).width(s.width)),
                            Draw::Area => p.line(Line::new(name, pts(false)).color(c).width(s.width).fill(0.0_f32)),
                            Draw::Scatter | Draw::Bubble => p.points(Points::new(name, pts(false)).color(c).radius(s.size)),
                            Draw::Bar => {
                                let w = min_step(x) * 0.8;
                                let bars = x.iter().zip(y).map(|(a, b)| Bar::new(*a, t.fwd(*b)).width(w).fill(c)).collect();
                                p.bar_chart(BarChart::new(name, bars).color(c));
                            }
                            _ => {}
                        }
                    }
                    Data::Hist { lo, width, counts } => {
                        let bars = counts.iter().enumerate().map(|(i, n)| Bar::new(lo + width * (i as f64 + 0.5), *n).width(*width).fill(c)).collect();
                        p.bar_chart(BarChart::new(name, bars).color(c));
                    }
                    Data::Candles { t: ts, o, h, l, c: cl } => {
                        let w = min_step(ts) * 0.7;
                        let elems = (0..ts.len())
                            .map(|i| {
                                let (lo, hi) = (t.fwd(o[i]).min(t.fwd(cl[i])), t.fwd(o[i]).max(t.fwd(cl[i])));
                                let colr = col(if cl[i] >= o[i] { GAIN } else { LOSS }, 1.0);
                                BoxElem::new(ts[i], BoxSpread::new(t.fwd(l[i]), lo, (lo + hi) / 2.0, hi, t.fwd(h[i])))
                                    .box_width(w)
                                    .whisker_width(0.0)
                                    .fill(colr)
                                    .stroke(egui::Stroke::new(1.0_f32, colr))
                            })
                            .collect();
                        p.box_plot(BoxPlot::new(name, elems));
                    }
                }
            }
            let fg = col(theme(v.dark).1, 0.6);
            for (horizontal, value, label) in ref_lines {
                if *horizontal {
                    p.hline(HLine::new(label.clone(), ytx.fwd(*value)).color(fg));
                } else {
                    p.vline(VLine::new(label.clone(), xtx.fwd(*value)).color(fg));
                }
            }
        });
    }
}


