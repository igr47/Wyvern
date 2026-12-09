//! AST for `PLOT` statements (static charts and real-time dashboards).
//!
//! ```text
//! PLOT [REALTIME] layer [+ layer ...] [chart clauses] [FOR <select>]
//! ```
//! A *layer* is one drawn series group (line, bars, candles...). Several layers
//! joined with `+` are drawn on the same chart (plotters: one chart context,
//! many `draw_series`). Everything is borrowed from the source text.

use crate::ast::Relation;
use std::{borrow::Cow, time::Duration};

#[derive(Debug, Clone, PartialEq)]
pub struct Plot<'a> {
    pub mode: PlotMode,
    /// At least one. Drawn in order, on shared axes.
    pub layers: Vec<Layer<'a>>,
    pub chart: Chart<'a>,
    /// `Some` only for `PLOT REALTIME`.
    pub realtime: Option<Realtime>,
    /// `SAVE 'file.png'` targets (one-shot for static, snapshot rules for realtime).
    pub saves: Vec<Save<'a>>,
    pub controls: Vec<Control<'a>>,
    /// Default data source for layers that have none of their own.
    pub source: Option<Relation<'a>>,
}

impl<'a> Plot<'a> {
    /// The relation that feeds `layer` (its own `FROM`, else the plot-level `FOR`).
    /// The parser guarantees this is `Some` for every layer.
    pub fn source_for<'s>(&'s self, layer: &'s Layer<'a>) -> Option<&'s Relation<'a>> {
        layer.source.as_ref().or(self.source.as_ref())
    }

    /// Distinct relations used by the layers, in first-use order. The executor runs
    /// each exactly once (two layers over the same `FOR` share one result).
    pub fn relations(&self) -> Vec<&Relation<'a>> {
        let mut v: Vec<&Relation<'a>> = Vec::new();
        for l in &self.layers {
            if let Some(r) = self.source_for(l) {
                if !v.contains(&r) {
                    v.push(r);
                }
            }
        }
        v
    }

    /// Index of `layer`'s data inside [`Plot::relations`].
    pub fn relation_index(&self, layer: &Layer<'a>) -> usize {
        let r = self.source_for(layer);
        self.relations().iter().position(|x| Some(*x) == r).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlotMode {
    Static,
    Realtime,
}

// ---------------------------------------------------------------------- layers
#[derive(Debug, Clone, PartialEq)]
pub struct Layer<'a> {
    pub kind: PlotKind,
    /// `X date`, `Y close, volume`, `COLOR region` ...
    pub encodings: Vec<Encoding<'a>>,
    /// `(color = 'red', width = 2)` — open-ended style options.
    pub props: Props<'a>,
    /// Series / legend names: `AS 'Price'` or `SERIES ('a', 'b')`.
    pub names: Vec<Cow<'a, str>>,
    /// Draw against the secondary (right) y axis.
    pub secondary_axis: bool,
    /// `WITH TREND, MOVING_AVERAGE(20)`
    pub features: Vec<Feature<'a>>,
    /// Layer-specific data: `FROM (SELECT ...)` or `FROM table`.
    pub source: Option<Relation<'a>>,
}

impl<'a> Layer<'a> {
    /// Columns bound to `channel` (empty if unmapped = auto-detect from the SELECT).
    pub fn cols(&self, channel: Channel) -> impl Iterator<Item = &ColRef<'a>> {
        self.encodings.iter().filter(move |e| e.channel == channel).flat_map(|e| e.cols.iter())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Encoding<'a> {
    pub channel: Channel,
    pub cols: Vec<ColRef<'a>>,
}

/// A column of the SELECT output: by name, or 1-based position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColRef<'a> {
    Name(&'a str),
    Index(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    X, Y, Z,
    Time,
    Color,
    Size,
    Text,
    Open, High, Low, Close, Volume,
    Lat, Lon, Region, Value,
    /// Splits the data into one series per distinct value (`SPLIT col` / `GROUP BY col`).
    Split,
    Error, Lower, Upper,
    Target,
}

impl Channel {
    /// Case-insensitive; add synonyms here, the grammar never changes.
    pub fn from_name(s: &str) -> Option<Channel> {
        use Channel::*;
        const T: &[(&str, Channel)] = &[
            ("x", X), ("y", Y), ("z", Z),
            ("time", Time), ("timestamp", Time), ("t", Time),
            ("color", Color), ("colour", Color), ("hue", Color),
            ("size", Size), ("radius", Size),
            ("label", Text), ("labels", Text), ("text", Text),
            ("open", Open), ("high", High), ("low", Low), ("close", Close),
            ("volume", Volume), ("vol", Volume),
            ("lat", Lat), ("latitude", Lat),
            ("lon", Lon), ("lng", Lon), ("long", Lon), ("longitude", Lon),
            ("region", Region), ("geo", Region),
            ("value", Value), ("values", Value), ("weight", Value),
            ("split", Split), ("category", Split), ("series_by", Split),
            ("error", Error), ("yerr", Error),
            ("lower", Lower), ("upper", Upper),
            ("target", Target),
        ];
        T.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|&(_, c)| c)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlotKind {
    /// No kind written: resolved by the parser (scatter static, line realtime).
    Auto,
    Line, MultiLine, Step, Scatter, Bubble,
    Bar, HBar, StackedBar, GroupedBar,
    Area, StackedArea,
    Histogram, Histogram2d, Density, Boxplot, Violin,
    Pie, Donut, Radar, Waterfall,
    Heatmap, Correlation, Contour, Surface, Wireframe,
    Candlestick, Ohlc, ErrorBar,
    GeoMap, GeoScatter, GeoHeatmap, GeoChoropleth, GeoBubble,
    GeoLine, GeoContour, GeoPolygon, GeoGrid, GeoFlow,
}

impl PlotKind {
    pub fn from_name(s: &str) -> Option<PlotKind> {
        use PlotKind::*;
        const T: &[(&str, PlotKind)] = &[
            ("line", Line), ("multi_line", MultiLine), ("multiline", MultiLine),
            ("step", Step), ("scatter", Scatter), ("bubble", Bubble),
            ("bar", Bar), ("column", Bar), ("hbar", HBar),
            ("stacked_bar", StackedBar), ("grouped_bar", GroupedBar),
            ("area", Area), ("stacked_area", StackedArea),
            ("histogram", Histogram), ("hist", Histogram),
            ("histogram_2d", Histogram2d), ("histogram2d", Histogram2d),
            ("density", Density), ("kde", Density),
            ("boxplot", Boxplot), ("box", Boxplot), ("violin", Violin),
            ("pie", Pie), ("donut", Donut), ("radar", Radar), ("waterfall", Waterfall),
            ("heatmap", Heatmap), ("correlation", Correlation),
            ("contour", Contour), ("surface", Surface), ("wireframe", Wireframe),
            ("candlestick", Candlestick), ("candlesticks", Candlestick),
            ("candles", Candlestick), ("ohlc", Ohlc),
            ("errorbar", ErrorBar), ("error_bar", ErrorBar),
            ("geo_map", GeoMap), ("map", GeoMap), ("geo_scatter", GeoScatter),
            ("geo_heatmap", GeoHeatmap), ("geo_choropleth", GeoChoropleth),
            ("choropleth", GeoChoropleth), ("geo_bubble", GeoBubble),
            ("geo_line", GeoLine), ("geo_contour", GeoContour),
            ("geo_polygon", GeoPolygon), ("geo_grid", GeoGrid), ("geo_flow", GeoFlow),
        ];
        T.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|&(_, k)| k)
    }
}

/// `WITH name[(args)]` — statistical overlays / decorations on a layer.
#[derive(Debug, Clone, PartialEq)]
pub struct Feature<'a> {
    pub kind: FeatureKind,
    pub args: Vec<PropValue<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureKind {
    Trend, Regression, MovingAverage, Ema, Cumulative, Smooth,
    Confidence, MeanLine, MedianLine, DataLabels, Markers, Outliers,
    Normalize, Distribution, TimeSeries, Correlation, QqPlot, Residuals,
}

impl FeatureKind {
    pub fn from_name(s: &str) -> Option<FeatureKind> {
        use FeatureKind::*;
        const T: &[(&str, FeatureKind)] = &[
            ("trend", Trend), ("regression", Regression),
            ("moving_average", MovingAverage), ("ma", MovingAverage), ("sma", MovingAverage),
            ("ema", Ema), ("cumulative", Cumulative), ("cumsum", Cumulative),
            ("smooth", Smooth), ("confidence", Confidence), ("ci", Confidence),
            ("mean_line", MeanLine), ("median_line", MedianLine),
            ("data_labels", DataLabels), ("markers", Markers), ("outliers", Outliers),
            ("normalize", Normalize), ("distribution", Distribution),
            ("time_series", TimeSeries), ("correlation", Correlation),
            ("qq_plot", QqPlot), ("residuals", Residuals),
        ];
        T.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|&(_, k)| k)
    }
}

// ----------------------------------------------------------------- chart-wide
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Chart<'a> {
    pub title: Option<Cow<'a, str>>,
    pub subtitle: Option<Cow<'a, str>>,
    pub x: AxisSpec<'a>,
    pub y: AxisSpec<'a>,
    /// Secondary (right) y axis, used by layers flagged `SECONDARY`.
    pub y2: AxisSpec<'a>,
    pub z: AxisSpec<'a>,
    pub legend: Option<LegendPos>,
    pub grid: Option<bool>,
    pub theme: Option<&'a str>,
    pub palette: Option<Palette<'a>>,
    /// Pixel size `(width, height)`.
    pub canvas: Option<(u32, u32)>,
    /// Sub-plot grid `(rows, cols)` for facets / dashboards.
    pub layout: Option<(u32, u32)>,
    pub facet: Option<Facet<'a>>,
    pub animation: Option<Animation<'a>>,
    pub ref_lines: Vec<RefLine<'a>>,
    /// `STYLE (font_size = 14, background = 'white')` chart-wide options.
    pub style: Props<'a>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AxisSpec<'a> {
    pub label: Option<Cow<'a, str>>,
    pub range: Option<AxisRange>,
    pub scale: Option<Scale>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis { X, Y, Y2, Z }

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bound {
    Auto,
    Value(f64),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AxisRange {
    pub lo: Bound,
    pub hi: Bound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale { Linear, Log, Sqrt, Time }

impl Scale {
    pub fn from_name(s: &str) -> Option<Scale> {
        Some(match s.to_ascii_lowercase().as_str() {
            "linear" => Scale::Linear,
            "log" | "log10" | "logarithmic" => Scale::Log,
            "sqrt" => Scale::Sqrt,
            "time" | "date" | "datetime" => Scale::Time,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegendPos {
    Auto, Hidden, Top, Bottom, Left, Right,
    TopLeft, TopRight, BottomLeft, BottomRight,
}

impl LegendPos {
    pub fn from_name(s: &str) -> Option<LegendPos> {
        Some(match s.to_ascii_lowercase().as_str() {
            "top" => LegendPos::Top,
            "bottom" => LegendPos::Bottom,
            "top_left" => LegendPos::TopLeft,
            "top_right" => LegendPos::TopRight,
            "bottom_left" => LegendPos::BottomLeft,
            "bottom_right" => LegendPos::BottomRight,
            "off" | "none" | "hide" | "hidden" => LegendPos::Hidden,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Palette<'a> {
    Named(&'a str),
    Colors(Vec<Cow<'a, str>>),
}

/// Small multiples: one sub-plot per distinct value of `col`.
#[derive(Debug, Clone, PartialEq)]
pub struct Facet<'a> {
    pub col: ColRef<'a>,
    pub columns: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Animation<'a> {
    /// Each distinct value is one frame.
    pub column: ColRef<'a>,
    pub fps: Option<u32>,
}

/// `HLINE 100 AS 'target'` / `VLINE 5`
#[derive(Debug, Clone, PartialEq)]
pub struct RefLine<'a> {
    pub horizontal: bool,
    pub value: f64,
    pub label: Option<Cow<'a, str>>,
}

// -------------------------------------------------------------------- realtime
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Realtime {
    /// `REFRESH 1 s`: how often the query is re-run / new data is pulled.
    pub refresh: Option<Duration>,
    /// `WINDOW 10 min`: how much history stays on screen.
    pub window: Option<Duration>,
    /// `KEEP 500`: max points/candles retained.
    pub keep: Option<u32>,
    /// `INTERVAL 5 min`: candle (bucket) width for candlestick / OHLC aggregation.
    pub bucket: Option<Duration>,
    pub sampling: Option<Sampling>,
}

impl Realtime {
    pub fn is_empty(&self) -> bool {
        *self == Realtime::default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sampling {
    pub method: SampleMethod,
    /// `SAMPLE AVERAGE 5`: every n points.
    pub every: Option<u32>,
    /// `SAMPLE LAST 2 s`: per time window.
    pub window: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleMethod { None, Nth, Average, Max, Min, First, Last }

impl SampleMethod {
    pub fn from_name(s: &str) -> Option<SampleMethod> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" => SampleMethod::None,
            "nth" | "every_n" | "everyn" | "decimate" => SampleMethod::Nth,
            "average" | "avg" | "mean" => SampleMethod::Average,
            "max" => SampleMethod::Max,
            "min" => SampleMethod::Min,
            "first" => SampleMethod::First,
            "last" => SampleMethod::Last,
            _ => return None,
        })
    }
}

// ----------------------------------------------------------------- save / UI
#[derive(Debug, Clone, PartialEq)]
pub struct Save<'a> {
    pub path: Cow<'a, str>,
    /// `None` = infer from the extension (`OutputFormat::from_path`).
    pub format: Option<OutputFormat>,
    pub dpi: Option<u32>,
    /// Realtime only: re-save a snapshot on this period.
    pub every: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat { Png, Jpg, Bmp, Gif, Svg, Pdf, Html, Mp4, Webp }

impl OutputFormat {
    pub fn from_name(s: &str) -> Option<OutputFormat> {
        Some(match s.to_ascii_lowercase().as_str() {
            "png" => OutputFormat::Png,
            "jpg" | "jpeg" => OutputFormat::Jpg,
            "bmp" => OutputFormat::Bmp,
            "gif" => OutputFormat::Gif,
            "svg" => OutputFormat::Svg,
            "pdf" => OutputFormat::Pdf,
            "html" => OutputFormat::Html,
            "mp4" => OutputFormat::Mp4,
            "webp" => OutputFormat::Webp,
            _ => return None,
        })
    }

    pub fn from_path(path: &str) -> Option<OutputFormat> {
        path.rsplit_once('.').and_then(|(_, ext)| Self::from_name(ext))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlKind { Slider, Dropdown, Checkbox, Button }

#[derive(Debug, Clone, PartialEq)]
pub struct Control<'a> {
    pub kind: ControlKind,
    pub name: &'a str,
    pub label: Option<Cow<'a, str>>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    pub step: Option<f64>,
    pub default: Option<PropValue<'a>>,
    pub options: Vec<Cow<'a, str>>,
}

// ------------------------------------------------------------------ properties
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue<'a> {
    Null,
    Bool(bool),
    Num(f64),
    Str(Cow<'a, str>),
    /// bare word: `dashed`, `left`, `red`
    Word(&'a str),
    List(Vec<PropValue<'a>>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Prop<'a> {
    pub key: &'a str,
    pub value: PropValue<'a>,
}

/// Ordered `key = value` options. Lookups ignore case and `_`
/// (`x_label` == `xLabel`) and the *last* occurrence wins.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Props<'a>(pub Vec<Prop<'a>>);

fn key_eq(a: &str, b: &str) -> bool {
    let mut x = a.bytes().filter(|&c| c != b'_').map(|c| c.to_ascii_lowercase());
    let mut y = b.bytes().filter(|&c| c != b'_').map(|c| c.to_ascii_lowercase());
    loop {
        match (x.next(), y.next()) {
            (None, None) => return true,
            (a, b) if a != b => return false,
            _ => {}
        }
    }
}

impl<'a> Props<'a> {
    pub fn get(&self, key: &str) -> Option<&PropValue<'a>> {
        self.0.iter().rev().find(|p| key_eq(p.key, key)).map(|p| &p.value)
    }
    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            PropValue::Str(s) => Some(s),
            PropValue::Word(w) => Some(w),
            _ => None,
        }
    }
    pub fn f64(&self, key: &str) -> Option<f64> {
        match self.get(key)? {
            PropValue::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn bool(&self, key: &str) -> Option<bool> {
        match self.get(key)? {
            PropValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}


