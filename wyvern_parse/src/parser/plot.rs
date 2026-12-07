//! PLOT statements. Soft keywords only (no lexer change).
//!
//! ```text
//! PLOT [REALTIME] layer [+ layer ...]  chart-clause*  [FOR <select | (select) | table>]
//!
//! layer  := [kind] ( X cols | Y cols | COLOR col | SIZE col | OPEN/HIGH/LOW/CLOSE col | ...
//!                  | GROUP BY col | (opt = v, ...) | AS 'name' | SERIES ('a','b')
//!                  | SECONDARY | WITH feature[(args)], ... | FROM (<select>) | FROM table )*
//!
//! chart  := TITLE 's' | SUBTITLE 's' | XLABEL 's' | YLABEL | Y2LABEL | ZLABEL
//!         | XRANGE a TO b | YRANGE AUTO TO 100 | XSCALE log | YSCALE time
//!         | LEGEND [pos|off] | GRID [on|off] | THEME name | PALETTE name|('#f00',..)
//!         | CANVAS w BY h | LAYOUT r BY c | FACET [BY] col [COLUMNS n]
//!         | ANIMATE col [FPS n] | HLINE v [AS 's'] | VLINE v | STYLE (k = v, ..)
//!         | REFRESH dur | WINDOW dur | KEEP n | INTERVAL dur | SAMPLE method [n | dur]
//!         | SAVE 'file.png' [FORMAT f] [DPI n] [EVERY dur]
//!         | CONTROLS (SLIDER name MIN 0 MAX 10 STEP 1 DEFAULT 5, DROPDOWN name OPTIONS ('a','b'), ..)
//! ```
//! All data clauses precede `FOR`: a SELECT greedily owns what follows it.
//! Adding a kind / channel / feature = one row in its `from_name` table (ast/plot.rs).

use super::{common::*, values::*};
use crate::ast::*;
use crate::lexer::Token as T;
use chumsky::prelude::*;
use std::{borrow::Cow, time::Duration};

// ------------------------------------------------------------------- layers
#[derive(Clone)]
enum LayerClause<'a> {
    Enc(Channel, Vec<ColRef<'a>>),
    Props(Vec<Prop<'a>>),
    Names(Vec<Cow<'a, str>>),
    Secondary,
    With(Vec<Feature<'a>>),
    Source(Relation<'a>),
}

fn build_layer<'a>(kind: Option<PlotKind>, clauses: Vec<LayerClause<'a>>) -> Layer<'a> {
    let mut l = Layer {
        kind: kind.unwrap_or(PlotKind::Auto),
        encodings: Vec::new(),
        props: Props::default(),
        names: Vec::new(),
        secondary_axis: false,
        features: Vec::new(),
        source: None,
    };
    for c in clauses {
        match c {
            LayerClause::Enc(channel, cols) => {
                match l.encodings.iter_mut().find(|e| e.channel == channel) {
                    Some(e) => e.cols.extend(cols),
                    None => l.encodings.push(Encoding { channel, cols }),
                }
            }
            LayerClause::Props(p) => l.props.0.extend(p),
            LayerClause::Names(n) => l.names.extend(n),
            LayerClause::Secondary => l.secondary_axis = true,
            LayerClause::With(f) => l.features.extend(f),
            LayerClause::Source(s) => l.source = Some(s),
        }
    }
    l
}

fn layer<'a, I: Inp<'a>>(
    query: impl Pr<'a, I, Select<'a>> + 'a,
) -> impl Pr<'a, I, Layer<'a>> {
    let encoding = choice((
        soft_enum(Channel::from_name).then(col_list()),
        just(T::Group)
            .ignore_then(just(T::By))
            .ignore_then(col_list())
            .map(|c| (Channel::Split, c)),
    ))
    .map(|(ch, cols)| LayerClause::Enc(ch, cols));

    let names = choice((
        just(T::As).ignore_then(string()).map(|s| vec![s]),
        kw("series").or(kw("names")).ignore_then(parens(comma_list(string()))),
    ))
    .map(LayerClause::Names);

    let feature = soft_enum(FeatureKind::from_name)
        .then(
            parens(prop_value().separated_by(just(T::Comma)).allow_trailing().collect::<Vec<_>>())
                .or_not(),
        )
        .map(|(kind, args)| Feature { kind, args: args.unwrap_or_default() });
    let with = kw("with").ignore_then(comma_list(feature)).map(LayerClause::With);

    // A layer's own data must be parenthesised (or a table name) so it can never
    // swallow the clauses that follow it.
    let source = just(T::From)
        .ignore_then(choice((
            parens(query).map(|q| Relation::Query(Box::new(q))),
            object_name().map(Relation::Table),
        )))
        .map(LayerClause::Source);

    let clause = choice((
        encoding,
        names,
        props().map(LayerClause::Props),
        kw("secondary").to(LayerClause::Secondary),
        with,
        source,
    ))
    .boxed();

    soft_enum(PlotKind::from_name)
        .or_not()
        .then(clause.repeated().collect::<Vec<_>>())
        .map(|(kind, clauses)| build_layer(kind, clauses))
}

// ------------------------------------------------------------ chart clauses
#[derive(Clone, Copy, PartialEq)]
enum AxisProp {
    Label,
    Range,
    Scale,
}

fn axis_word(s: &str) -> Option<(Axis, AxisProp)> {
    use Axis::*;
    use AxisProp::*;
    const T: &[(&str, Axis, AxisProp)] = &[
        ("xlabel", X, Label), ("x_label", X, Label), ("xrange", X, Range), ("x_range", X, Range),
        ("xscale", X, Scale), ("x_scale", X, Scale),
        ("ylabel", Y, Label), ("y_label", Y, Label), ("yrange", Y, Range), ("y_range", Y, Range),
        ("yscale", Y, Scale), ("y_scale", Y, Scale),
        ("y2label", Y2, Label), ("y2_label", Y2, Label), ("y2range", Y2, Range),
        ("y2_range", Y2, Range), ("y2scale", Y2, Scale), ("y2_scale", Y2, Scale),
        ("zlabel", Z, Label), ("z_label", Z, Label), ("zrange", Z, Range), ("z_range", Z, Range),
        ("zscale", Z, Scale), ("z_scale", Z, Scale),
    ];
    T.iter().find(|(n, ..)| n.eq_ignore_ascii_case(s)).map(|&(_, a, p)| (a, p))
}

fn axis_kw<'a, I: Inp<'a>>(prop: AxisProp) -> impl Pr<'a, I, Axis> {
    select! {
        T::Ident(s) if axis_word(s).map_or(false, |(_, p)| p == prop) =>
            axis_word(s).map_or(Axis::X, |(a, _)| a),
    }
}

#[derive(Clone)]
enum Clause<'a> {
    Title(Cow<'a, str>),
    Subtitle(Cow<'a, str>),
    Label(Axis, Cow<'a, str>),
    Range(Axis, AxisRange),
    Scale(Axis, Scale),
    Legend(LegendPos),
    Grid(bool),
    Theme(&'a str),
    Palette(Palette<'a>),
    Canvas(u32, u32),
    Layout(u32, u32),
    Facet(Facet<'a>),
    Animate(Animation<'a>),
    RefLine(RefLine<'a>),
    Style(Vec<Prop<'a>>),
    Refresh(Duration),
    Window(Duration),
    Keep(u32),
    Bucket(Duration),
    Sample(Sampling),
    Save(Save<'a>),
    Controls(Vec<Control<'a>>),
}

#[derive(Clone)]
enum SaveOpt {
    Format(OutputFormat),
    Dpi(u32),
    Every(Duration),
}

#[derive(Clone)]
enum CtlClause<'a> {
    Label(Cow<'a, str>),
    Min(f64),
    Max(f64),
    Step(f64),
    Default(PropValue<'a>),
    Options(Vec<Cow<'a, str>>),
}

fn by_or_x<'a, I: Inp<'a>>() -> impl Pr<'a, I, ()> {
    just(T::By).ignored().or(kw("x"))
}

fn appearance_clauses<'a, I: Inp<'a>>() -> impl Pr<'a, I, Clause<'a>> {
    let bound = kw("auto").to(Bound::Auto).or(number().map(Bound::Value));
    let range = choice((
        bound.clone().then_ignore(kw("to")).then(bound).map(|(lo, hi)| AxisRange { lo, hi }),
        kw("auto").to(AxisRange { lo: Bound::Auto, hi: Bound::Auto }),
    ));
    let legend_pos = choice((
        soft_enum(LegendPos::from_name),
        select! { T::Left => LegendPos::Left, T::Right => LegendPos::Right },
    ));
    let on_off = choice((
        just(T::On).to(true),
        kw("off").to(false),
        just(T::True).to(true),
        just(T::False).to(false),
    ));
    choice((
        kw("title").ignore_then(string()).map(Clause::Title),
        kw("subtitle").ignore_then(string()).map(Clause::Subtitle),
        axis_kw(AxisProp::Label).then(string()).map(|(a, s)| Clause::Label(a, s)),
        axis_kw(AxisProp::Range).then(range).map(|(a, r)| Clause::Range(a, r)),
        axis_kw(AxisProp::Scale)
            .then(soft_enum(Scale::from_name))
            .map(|(a, s)| Clause::Scale(a, s)),
        kw("legend")
            .ignore_then(legend_pos.or_not())
            .map(|p| Clause::Legend(p.unwrap_or(LegendPos::Auto))),
        kw("grid").ignore_then(on_off.or_not()).map(|g| Clause::Grid(g.unwrap_or(true))),
        kw("theme").ignore_then(word()).map(Clause::Theme),
        kw("palette")
            .ignore_then(choice((
                parens(comma_list(string())).map(Palette::Colors),
                word().map(Palette::Named),
            )))
            .map(Clause::Palette),
    ))
}

fn structure_clauses<'a, I: Inp<'a>>() -> impl Pr<'a, I, Clause<'a>> {
    choice((
        kw("canvas")
            .ignore_then(pos_u32())
            .then_ignore(by_or_x())
            .then(pos_u32())
            .map(|(w, h)| Clause::Canvas(w, h)),
        kw("layout")
            .ignore_then(pos_u32())
            .then_ignore(by_or_x())
            .then(pos_u32())
            .map(|(r, c)| Clause::Layout(r, c)),
        kw("facet")
            .ignore_then(just(T::By).or_not())
            .ignore_then(col_ref())
            .then(kw("columns").ignore_then(pos_u32()).or_not())
            .map(|(col, columns)| Clause::Facet(Facet { col, columns })),
        kw("animate")
            .ignore_then(col_ref())
            .then(kw("fps").ignore_then(pos_u32()).or_not())
            .map(|(column, fps)| Clause::Animate(Animation { column, fps })),
        choice((kw("hline").to(true), kw("vline").to(false)))
            .then(number())
            .then(just(T::As).ignore_then(string()).or_not())
            .map(|((horizontal, value), label)| {
                Clause::RefLine(RefLine { horizontal, value, label })
            }),
        kw("style").ignore_then(props()).map(Clause::Style),
    ))
}

fn realtime_clauses<'a, I: Inp<'a>>() -> impl Pr<'a, I, Clause<'a>> {
    let keep_kw = choice((
        kw("keep"), kw("max_points"), kw("maxpoints"), kw("max_candles"),
        kw("maxcandles"), kw("max_data_points"),
    ));
    let amount = choice((
        duration().map(|d| (None, Some(d))),
        pos_u32().map(|n| (Some(n), None)),
    ));
    choice((
        choice((kw("refresh"), kw("every"), kw("poll"))).ignore_then(duration()).map(Clause::Refresh),
        kw("window").or(kw("history")).ignore_then(duration()).map(Clause::Window),
        keep_kw
            .ignore_then(pos_u32())
            .then_ignore(choice((kw("points"), kw("candles"), kw("rows"))).or_not())
            .map(Clause::Keep),
        choice((kw("interval"), kw("bucket"), kw("candle_interval")))
            .ignore_then(duration())
            .map(Clause::Bucket),
        kw("sample")
            .or(kw("sampling"))
            .ignore_then(soft_enum(SampleMethod::from_name))
            .then(amount.or_not())
            .map(|(method, a)| {
                let (every, window) = a.unwrap_or((None, None));
                Clause::Sample(Sampling { method, every, window })
            }),
    ))
}

fn output_clauses<'a, I: Inp<'a>>() -> impl Pr<'a, I, Clause<'a>> {
    let save_opt = choice((
        kw("format").ignore_then(soft_enum(OutputFormat::from_name)).map(SaveOpt::Format),
        kw("dpi").ignore_then(pos_u32()).map(SaveOpt::Dpi),
        kw("every").ignore_then(duration()).map(SaveOpt::Every),
    ));
    let save = choice((kw("save"), kw("to_file"), kw("export")))
        .ignore_then(string())
        .then(save_opt.repeated().collect::<Vec<_>>())
        .map(|(path, opts)| {
            let mut s = Save { path, format: None, dpi: None, every: None };
            for o in opts {
                match o {
                    SaveOpt::Format(f) => s.format = Some(f),
                    SaveOpt::Dpi(d) => s.dpi = Some(d),
                    SaveOpt::Every(e) => s.every = Some(e),
                }
            }
            Clause::Save(s)
        });

    let kind = choice((
        kw("slider").to(ControlKind::Slider),
        kw("dropdown").to(ControlKind::Dropdown),
        kw("checkbox").to(ControlKind::Checkbox),
        kw("button").to(ControlKind::Button),
    ));
    let ctl_clause = choice((
        kw("label").ignore_then(string()).map(CtlClause::Label),
        kw("min").ignore_then(number()).map(CtlClause::Min),
        kw("max").ignore_then(number()).map(CtlClause::Max),
        kw("step").ignore_then(number()).map(CtlClause::Step),
        kw("default").ignore_then(prop_value()).map(CtlClause::Default),
        kw("options").ignore_then(parens(comma_list(string()))).map(CtlClause::Options),
    ));
    let control = kind
        .then(ident())
        .then(ctl_clause.repeated().collect::<Vec<_>>())
        .map(|((kind, name), cs)| {
            let mut c = Control {
                kind, name, label: None, min: None, max: None, step: None,
                default: None, options: Vec::new(),
            };
            for x in cs {
                match x {
                    CtlClause::Label(v) => c.label = Some(v),
                    CtlClause::Min(v) => c.min = Some(v),
                    CtlClause::Max(v) => c.max = Some(v),
                    CtlClause::Step(v) => c.step = Some(v),
                    CtlClause::Default(v) => c.default = Some(v),
                    CtlClause::Options(v) => c.options = v,
                }
            }
            c
        });
    let controls = choice((kw("controls"), kw("widgets")))
        .ignore_then(parens(comma_list(control)))
        .map(Clause::Controls);

    choice((save, controls))
}

// ----------------------------------------------------------------- statement
pub fn plot<'a, I: Inp<'a>>(
    query: impl Pr<'a, I, Select<'a>> + 'a,
) -> impl Pr<'a, I, Statement<'a>> {
    let relation = choice((
        parens(query.clone()).map(|q| Relation::Query(Box::new(q))),
        query.clone().map(|q| Relation::Query(Box::new(q))),
        object_name().map(Relation::Table),
    ))
    .boxed();

    let mode = choice((kw("realtime"), kw("live")))
        .to(PlotMode::Realtime)
        .or_not()
        .map(|m| m.unwrap_or(PlotMode::Static));

    let layers = layer(query).separated_by(just(T::Plus)).at_least(1).collect::<Vec<_>>();

    let clause = choice((
        appearance_clauses().boxed(),
        structure_clauses().boxed(),
        realtime_clauses().boxed(),
        output_clauses().boxed(),
    ));

    kw("plot")
        .ignore_then(mode)
        .then(layers)
        .then(clause.repeated().collect::<Vec<_>>())
        .then(kw("for").ignore_then(relation).or_not())
        .try_map(|(((mode, layers), clauses), source), span| {
            assemble(mode, layers, clauses, source).map_err(|m| Rich::custom(span, m))
        })
}

fn assemble<'a>(
    mode: PlotMode,
    mut layers: Vec<Layer<'a>>,
    clauses: Vec<Clause<'a>>,
    source: Option<Relation<'a>>,
) -> Result<Statement<'a>, String> {
    let mut chart = Chart::default();
    let mut rt = Realtime::default();
    let mut saves = Vec::new();
    let mut controls = Vec::new();

    for c in clauses {
        match c {
            Clause::Title(s) => chart.title = Some(s),
            Clause::Subtitle(s) => chart.subtitle = Some(s),
            Clause::Label(a, s) => axis_mut(&mut chart, a).label = Some(s),
            Clause::Range(a, r) => axis_mut(&mut chart, a).range = Some(r),
            Clause::Scale(a, s) => axis_mut(&mut chart, a).scale = Some(s),
            Clause::Legend(p) => chart.legend = Some(p),
            Clause::Grid(g) => chart.grid = Some(g),
            Clause::Theme(t) => chart.theme = Some(t),
            Clause::Palette(p) => chart.palette = Some(p),
            Clause::Canvas(w, h) => chart.canvas = Some((w, h)),
            Clause::Layout(r, c) => chart.layout = Some((r, c)),
            Clause::Facet(f) => chart.facet = Some(f),
            Clause::Animate(a) => chart.animation = Some(a),
            Clause::RefLine(r) => chart.ref_lines.push(r),
            Clause::Style(p) => chart.style.0.extend(p),
            Clause::Refresh(d) => rt.refresh = Some(d),
            Clause::Window(d) => rt.window = Some(d),
            Clause::Keep(n) => rt.keep = Some(n),
            Clause::Bucket(d) => rt.bucket = Some(d),
            Clause::Sample(s) => rt.sampling = Some(s),
            Clause::Save(s) => saves.push(s),
            Clause::Controls(c) => controls.extend(c),
        }
    }

    let realtime = mode == PlotMode::Realtime;
    if !realtime {
        if !rt.is_empty() {
            return Err("REFRESH / WINDOW / KEEP / INTERVAL / SAMPLE are only valid in PLOT REALTIME".into());
        }
        if saves.iter().any(|s| s.every.is_some()) {
            return Err("SAVE ... EVERY <duration> is only valid in PLOT REALTIME".into());
        }
    }

    for (i, l) in layers.iter_mut().enumerate() {
        if l.source.is_none() && source.is_none() {
            return Err(format!(
                "layer {} has no data: add `FOR SELECT ...` or give the layer `FROM (SELECT ...)`",
                i + 1
            ));
        }
        if l.kind == PlotKind::Auto {
            let has = |c| l.cols(c).next().is_some();
            l.kind = if has(Channel::Open) && has(Channel::High) && has(Channel::Low) && has(Channel::Close) {
                PlotKind::Candlestick
            } else if realtime {
                PlotKind::Line
            } else {
                PlotKind::Scatter
            };
        }
    }

    Ok(Statement::Plot(Box::new(Plot {
        mode,
        layers,
        chart,
        realtime: realtime.then_some(rt),
        saves,
        controls,
        source,
    })))
}

fn axis_mut<'c, 'a>(chart: &'c mut Chart<'a>, a: Axis) -> &'c mut AxisSpec<'a> {
    match a {
        Axis::X => &mut chart.x,
        Axis::Y => &mut chart.y,
        Axis::Y2 => &mut chart.y2,
        Axis::Z => &mut chart.z,
    }
}

