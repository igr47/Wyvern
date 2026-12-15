//! `PlotSpec`: the borrowed `ast::Plot<'src>` lowered into owned, validated data.
//! Everything that can be rejected is rejected here, *before* a thread or a window
//! exists, so users get an error message instead of an empty window.

use crate::error::{PlotError, Result};
use crate::frame::Sel;
use crate::params::{ControlSpec, CtlKind, ParamValue};
use crate::style::{self, Rgb};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use wyvern_parse::ast::{self, Bound, Channel, ControlKind, FeatureKind, OutputFormat, PlotKind, PlotMode, PropValue, SampleMethod};

fn spec_err<T>(m: impl Into<String>) -> Result<T> {
    Err(PlotError::Spec(m.into()))
}
fn unsupported<T>(m: impl Into<String>) -> Result<T> {
    Err(PlotError::Unsupported(m.into()))
}

/// What a layer draws (the implemented subset of `PlotKind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Draw {
    Line,
    Step,
    Scatter,
    Bubble,
    Bar,
    Area,
    Histogram,
    Candles,
    Ohlc,
    HBar,
    StackedBar,
    StackedArea,
    Boxplot,
    ErrorBar,
    Waterfall,
    Density,
    Pie,
    Donut,
    Heatmap,
    Correlation,
    Hist2d,
    /// Internal (produced by `WITH CONFIDENCE`): filled band between `lo` and `hi`.
    Band,
    /// Internal (produced by `WITH DATA_LABELS`): text at each point.
    Labels,
}

/// Charts that share one coordinate system can be mixed in a plot; pies and grids cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Cartesian,
    Pie,
    Grid,
    Horizontal,
}

impl Draw {
    pub fn family(self) -> Family {
        match self {
            Draw::Pie | Draw::Donut => Family::Pie,
            Draw::Heatmap | Draw::Correlation | Draw::Hist2d => Family::Grid,
            Draw::HBar => Family::Horizontal,
            _ => Family::Cartesian,
        }
    }
}

impl Draw {
    fn from_kind(k: PlotKind) -> Result<Draw> {
        use PlotKind as K;
        Ok(match k {
            K::Auto | K::Line | K::MultiLine => Draw::Line,
            K::Step => Draw::Step,
            K::Scatter => Draw::Scatter,
            K::Bubble => Draw::Bubble,
            K::Bar | K::GroupedBar => Draw::Bar,
            K::Area => Draw::Area,
            K::Histogram => Draw::Histogram,
            K::Candlestick => Draw::Candles,
            K::Ohlc => Draw::Ohlc,
            K::HBar => Draw::HBar,
            K::StackedBar => Draw::StackedBar,
            K::StackedArea => Draw::StackedArea,
            K::Boxplot => Draw::Boxplot,
            K::ErrorBar => Draw::ErrorBar,
            K::Waterfall => Draw::Waterfall,
            K::Density => Draw::Density,
            K::Pie => Draw::Pie,
            K::Donut => Draw::Donut,
            K::Heatmap => Draw::Heatmap,
            K::Correlation => Draw::Correlation,
            K::Histogram2d => Draw::Hist2d,
            other => return unsupported(format!("`{other:?}` charts (implemented: line, step, scatter, bubble, bar, hbar, stacked_bar, area, stacked_area, histogram, histogram_2d, density, boxplot, errorbar, waterfall, pie, donut, heatmap, correlation, candlestick, ohlc)")),
        })
    }
}

/// Axis transform. Log / sqrt are applied to the data so every back end gets them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tx {
    Linear,
    Log,
    Sqrt,
    Time,
}
impl Tx {
    pub fn fwd(self, v: f64) -> f64 {
        match self {
            Tx::Log => if v > 0.0 { v.log10() } else { f64::NAN },
            Tx::Sqrt => if v >= 0.0 { v.sqrt() } else { f64::NAN },
            _ => v,
        }
    }
    pub fn inv(self, v: f64) -> f64 {
        match self {
            Tx::Log => 10f64.powf(v),
            Tx::Sqrt => v * v,
            _ => v,
        }
    }
    pub fn is_identity(self) -> bool {
        matches!(self, Tx::Linear | Tx::Time)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Legend {
    Auto,
    Hidden,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AxisView {
    pub label: Option<String>,
    pub lo: Option<f64>,
    pub hi: Option<f64>,
    pub tx: Option<Tx>,
}

/// Everything a viewer needs besides the data. Crosses the process boundary.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ViewSpec {
    pub title: String,
    pub subtitle: String,
    pub x: AxisView,
    pub y: AxisView,
    pub y2: AxisView,
    pub legend: Legend,
    pub grid: bool,
    pub dark: bool,
    pub palette: Vec<Rgb>,
    pub size: (u32, u32),
    pub layout: Option<(u32, u32)>,
    /// `(horizontal, value, label)`
    pub ref_lines: Vec<(bool, f64, String)>,
    /// `FACET .. COLUMNS n`
    pub facet_cols: Option<u32>,
    /// `Some(fps)` when the plot has `ANIMATE` (the realtime window plays the frames).
    pub animate_fps: Option<u32>,
    /// `STYLE (font_size = n)`
    pub font_size: Option<u32>,
    /// `STYLE (background = '#rrggbb')`
    pub background: Option<Rgb>,
    /// `CONTROLS (...)` (realtime only)
    pub controls: Vec<ControlSpec>,
}

impl ViewSpec {
    /// `(background, foreground, grid)` with the `STYLE (background = ..)` override applied.
    pub fn colors(&self) -> (Rgb, Rgb, Rgb) {
        let (bg, fg, gr) = style::theme(self.dark);
        (self.background.unwrap_or(bg), fg, gr)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Style {
    pub color: Option<Rgb>,
    pub width: f32,
    pub opacity: f32,
    pub size: f32,
    pub bins: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct LayerSpec {
    pub draw: Draw,
    pub enc: Vec<(Channel, Vec<Sel>)>,
    pub names: Vec<String>,
    pub secondary: bool,
    pub features: Vec<(FeatureKind, Vec<f64>)>,
    pub style: Style,
    /// Index into `ast::Plot::relations()`.
    pub source: usize,
}

impl LayerSpec {
    pub fn cols(&self, ch: Channel) -> impl Iterator<Item = &Sel> + '_ {
        self.enc.iter().filter(move |(c, _)| *c == ch).flat_map(|(_, v)| v.iter())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Sampling {
    pub method: SampleMethod,
    pub every: Option<usize>,
    pub window: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct RtSpec {
    pub refresh: Duration,
    /// Seconds of history (x must be time or seconds).
    pub window: Option<f64>,
    pub keep: Option<usize>,
    /// Candle width in seconds.
    pub bucket: Option<f64>,
    pub sampling: Option<Sampling>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fmt {
    Png,
    Jpg,
    Bmp,
    Svg,
    Gif,
    /// Self-contained page: inline SVG, with a player when the plot has `ANIMATE`.
    Html,
}

#[derive(Clone, Debug)]
pub struct SaveSpec {
    pub path: PathBuf,
    pub fmt: Fmt,
    pub dpi: Option<u32>,
    pub every: Option<Duration>,
}

#[derive(Clone, Debug)]
pub struct PlotSpec {
    pub realtime: bool,
    pub layers: Vec<LayerSpec>,
    pub view: ViewSpec,
    pub rt: RtSpec,
    pub saves: Vec<SaveSpec>,
    pub facet: Option<Sel>,
    pub facet_cols: Option<u32>,
    pub animate: Option<Sel>,
    pub fps: u32,
}

impl PlotSpec {
    pub fn from_ast(p: &ast::Plot<'_>) -> Result<PlotSpec> {
        let realtime = p.mode == PlotMode::Realtime;
        let c = &p.chart;

        if !realtime && !p.controls.is_empty() {
            return spec_err("CONTROLS are interactive and need PLOT REALTIME");
        }

        let mut layers = Vec::with_capacity(p.layers.len());
        for l in &p.layers {
            let mut features = Vec::new();
            for f in &l.features {
                use FeatureKind::*;
                if !matches!(f.kind, Trend | Regression | MovingAverage | Ema | Cumulative | MeanLine | MedianLine | Smooth | Confidence | Markers | DataLabels | Outliers | Normalize | Residuals) {
                    return unsupported(format!("WITH {:?} (implemented: trend, moving_average, ema, cumulative, smooth, confidence, mean_line, median_line, markers, data_labels, outliers, normalize, residuals)", f.kind));
                }
                let args = f.args.iter().filter_map(|a| if let ast::PropValue::Num(n) = a { Some(*n) } else { None }).collect();
                features.push((f.kind, args));
            }
            layers.push(LayerSpec {
                draw: Draw::from_kind(l.kind)?,
                enc: l.encodings.iter().map(|e| (e.channel, e.cols.iter().map(Sel::from).collect())).collect(),
                names: l.names.iter().map(|s| s.to_string()).collect(),
                secondary: l.secondary_axis,
                features,
                style: lower_style(&l.props)?,
                source: p.relation_index(l),
            });
        }

        // chart families: pies / grids / horizontal bars have their own coordinate system
        if let Some(first) = layers.first().map(|l: &LayerSpec| l.draw.family()) {
            if layers.iter().any(|l| l.draw.family() != first) {
                return spec_err("pie/donut, heatmap/correlation/histogram_2d and hbar charts cannot be combined with other chart types in one plot");
            }
            if first == Family::Horizontal && layers.iter().any(|l| l.secondary) {
                return unsupported("SECONDARY axis with HBAR");
            }
        }
        if realtime {
            if let Some(l) = layers.iter().find(|l| matches!(l.draw.family(), Family::Pie | Family::Grid)) {
                return unsupported(format!("{:?} in PLOT REALTIME (use a static plot)", l.draw));
            }
        }

        let palette = match &c.palette {
            None => style::default_palette(),
            Some(ast::Palette::Named(n)) => style::named_palette(n).ok_or_else(|| PlotError::Spec(format!("unknown palette `{n}`")))?,
            Some(ast::Palette::Colors(v)) => v
                .iter()
                .map(|s| style::parse_color(s).ok_or_else(|| PlotError::Spec(format!("unknown color `{s}`"))))
                .collect::<Result<Vec<_>>>()?,
        };
        if palette.is_empty() {
            return spec_err("PALETTE needs at least one color");
        }
        let dark = match c.theme.map(|t| t.to_ascii_lowercase()).as_deref() {
            None | Some("light") => false,
            Some("dark") => true,
            Some(t) => return spec_err(format!("unknown theme `{t}` (light, dark)")),
        };

        let mut ref_lines = Vec::new();
        for r in &c.ref_lines {
            ref_lines.push((r.horizontal, r.value, r.label.as_ref().map(|s| s.to_string()).unwrap_or_default()));
        }

        let view = ViewSpec {
            title: c.title.as_ref().map(|s| s.to_string()).unwrap_or_default(),
            subtitle: c.subtitle.as_ref().map(|s| s.to_string()).unwrap_or_default(),
            x: axis(&c.x),
            y: axis(&c.y),
            y2: axis(&c.y2),
            legend: match c.legend {
                None | Some(ast::LegendPos::Auto) => Legend::Auto,
                Some(ast::LegendPos::Hidden) => Legend::Hidden,
                Some(ast::LegendPos::Top) => Legend::Top,
                Some(ast::LegendPos::Bottom) => Legend::Bottom,
                Some(ast::LegendPos::Left) => Legend::Left,
                Some(ast::LegendPos::Right) => Legend::Right,
                Some(ast::LegendPos::TopLeft) => Legend::TopLeft,
                Some(ast::LegendPos::TopRight) => Legend::TopRight,
                Some(ast::LegendPos::BottomLeft) => Legend::BottomLeft,
                Some(ast::LegendPos::BottomRight) => Legend::BottomRight,
            },
            grid: c.grid.unwrap_or(true),
            dark,
            palette,
            size: c.canvas.unwrap_or((1000, 600)),
            layout: c.layout,
            ref_lines,
            facet_cols: c.facet.as_ref().and_then(|f| f.columns),
            animate_fps: c.animation.as_ref().map(|a| a.fps.unwrap_or(10)),
            font_size: c.style.f64("font_size").or_else(|| c.style.f64("fontsize")).map(|v| v.clamp(6.0, 72.0) as u32),
            background: match c.style.str("background").or_else(|| c.style.str("bg")) {
                Some(b) => Some(style::parse_color(b).ok_or_else(|| PlotError::Spec(format!("unknown color `{b}`")))?),
                None => None,
            },
            controls: lower_controls(&p.controls)?,
        };

        let rt = p.realtime.clone().unwrap_or_default();
        let rt = RtSpec {
            refresh: rt.refresh.unwrap_or(Duration::from_secs(1)),
            window: rt.window.map(|d| d.as_secs_f64()),
            keep: rt.keep.map(|k| k as usize),
            bucket: rt.bucket.map(|d| d.as_secs_f64()),
            sampling: rt.sampling.map(|s| Sampling { method: s.method, every: s.every.map(|e| e as usize), window: s.window.map(|d| d.as_secs_f64()) }),
        };

        let animate = c.animation.as_ref().map(|a| Sel::from(&a.column));
        let mut saves = Vec::new();
        for s in &p.saves {
            let fmt = s
                .format
                .or_else(|| OutputFormat::from_path(&s.path))
                .ok_or_else(|| PlotError::Spec(format!("cannot infer the format of `{}`; add FORMAT png|svg|gif", s.path)))?;
            let fmt = match fmt {
                OutputFormat::Png => Fmt::Png,
                OutputFormat::Jpg => Fmt::Jpg,
                OutputFormat::Bmp => Fmt::Bmp,
                OutputFormat::Svg => Fmt::Svg,
                OutputFormat::Gif => Fmt::Gif,
                OutputFormat::Html => Fmt::Html,
                other => return unsupported(format!("{other:?} output (png, jpg, bmp, svg, gif, html are available)")),
            };
            if !realtime {
                if fmt == Fmt::Gif && animate.is_none() {
                    return spec_err("a .gif target needs ANIMATE <column>");
                }
                if animate.is_some() && !matches!(fmt, Fmt::Gif | Fmt::Html) {
                    return spec_err("ANIMATE needs .gif or .html targets (a still image cannot hold the frames)");
                }
            }
            saves.push(SaveSpec { path: PathBuf::from(s.path.as_ref()), fmt, dpi: s.dpi, every: s.every });
        }
        if animate.is_some() && !realtime && saves.is_empty() {
            return spec_err("ANIMATE needs SAVE 'file.gif' (or 'file.html')");
        }

        Ok(PlotSpec {
            realtime,
            layers,
            view,
            rt,
            saves,
            facet: c.facet.as_ref().map(|f| Sel::from(&f.col)),
            facet_cols: c.facet.as_ref().and_then(|f| f.columns),
            animate,
            fps: c.animation.as_ref().and_then(|a| a.fps).unwrap_or(10),
        })
    }
}

fn bound(b: Bound) -> Option<f64> {
    match b {
        Bound::Auto => None,
        Bound::Value(v) => Some(v),
    }
}

fn axis(a: &ast::AxisSpec<'_>) -> AxisView {
    let (lo, hi) = a.range.map_or((None, None), |r| (bound(r.lo), bound(r.hi)));
    AxisView {
        label: a.label.as_ref().map(|s| s.to_string()),
        lo,
        hi,
        tx: a.scale.map(|s| match s {
            ast::Scale::Linear => Tx::Linear,
            ast::Scale::Log => Tx::Log,
            ast::Scale::Sqrt => Tx::Sqrt,
            ast::Scale::Time => Tx::Time,
        }),
    }
}

fn lower_style(p: &ast::Props<'_>) -> Result<Style> {
    let color = match p.str("color").or_else(|| p.str("colour")) {
        Some(s) => Some(style::parse_color(s).ok_or_else(|| PlotError::Spec(format!("unknown color `{s}`")))?),
        None => None,
    };
    Ok(Style {
        color,
        width: p.f64("width").or_else(|| p.f64("line_width")).unwrap_or(2.0).max(0.1) as f32,
        opacity: p.f64("opacity").or_else(|| p.f64("alpha")).unwrap_or(1.0).clamp(0.0, 1.0) as f32,
        size: p.f64("size").unwrap_or(3.0).max(0.5) as f32,
        bins: p.f64("bins").map(|b| b.max(1.0) as usize),
    })
}



fn lower_controls(cs: &[ast::Control<'_>]) -> Result<Vec<ControlSpec>> {
    let mut out: Vec<ControlSpec> = Vec::new();
    for c in cs {
        if out.iter().any(|o| o.name.eq_ignore_ascii_case(c.name)) {
            return spec_err(format!("duplicate control `{}`", c.name));
        }
        let label = c.label.as_ref().map(|s| s.to_string()).unwrap_or_else(|| c.name.to_string());
        let (kind, mut spec) = match c.kind {
            ControlKind::Slider => {
                let (min, max) = (c.min.unwrap_or(0.0), c.max.unwrap_or(100.0));
                if !(max > min) {
                    return spec_err(format!("SLIDER {}: MAX must be greater than MIN", c.name));
                }
                let def = match &c.default {
                    Some(PropValue::Num(n)) => *n,
                    None => min,
                    Some(_) => return spec_err(format!("SLIDER {}: DEFAULT must be a number", c.name)),
                };
                (CtlKind::Slider, ControlSpec { kind: CtlKind::Slider, name: String::new(), label, min, max, step: c.step.unwrap_or(0.0).max(0.0), default: ParamValue::Num(def.clamp(min, max)), options: vec![] })
            }
            ControlKind::Dropdown => {
                let options: Vec<String> = c.options.iter().map(|s| s.to_string()).collect();
                if options.is_empty() {
                    return spec_err(format!("DROPDOWN {}: needs OPTIONS ('a', 'b', ...)", c.name));
                }
                let def = match &c.default {
                    Some(PropValue::Str(s)) => s.to_string(),
                    Some(PropValue::Word(w)) => w.to_string(),
                    Some(PropValue::Num(n)) => ParamValue::Num(*n).as_text(),
                    _ => options[0].clone(),
                };
                if !options.contains(&def) {
                    return spec_err(format!("DROPDOWN {}: DEFAULT `{def}` is not one of its options", c.name));
                }
                (CtlKind::Dropdown, ControlSpec { kind: CtlKind::Dropdown, name: String::new(), label, min: 0.0, max: 0.0, step: 0.0, default: ParamValue::Str(def), options })
            }
            ControlKind::Checkbox => {
                let def = matches!(&c.default, Some(PropValue::Bool(true)));
                (CtlKind::Checkbox, ControlSpec { kind: CtlKind::Checkbox, name: String::new(), label, min: 0.0, max: 1.0, step: 0.0, default: ParamValue::Bool(def), options: vec![] })
            }
            ControlKind::Button => (CtlKind::Button, ControlSpec { kind: CtlKind::Button, name: String::new(), label, min: 0.0, max: 0.0, step: 0.0, default: ParamValue::Num(0.0), options: vec![] }),
        };
        let _ = kind;
        spec.name = c.name.to_string();
        out.push(spec);
    }
    Ok(out)
}

