//! Statement heads. Each one: head keywords, then the shared clause list, then a
//! builder from `build.rs`.

use super::build;
use super::clauses::{clause, Bag};
use super::prep::steps;
use super::shared::*;
use crate::ast::*;
use crate::lexer::Token as T;
use crate::ml::*;
use crate::parser::common::*;
use chumsky::prelude::*;
use std::borrow::Cow;

#[derive(Clone)]
enum ShowOpt<'a> {
    Family(Family),
    Like(Cow<'a, str>),
    Detailed,
}

#[derive(Clone)]
enum DescOpt {
    Extended,
    Sections(Vec<Section>),
}

const FAMILIES: &[&str] = &["supervised", "clustering", "anomaly", "reduction"];

/// `CREATE [OR REPLACE] <object>` -> or_replace flag
fn create_head<'a, I: Inp<'a>>(object: &'static str) -> impl Pr<'a, I, bool> {
    just(T::Create)
        .ignore_then(just(T::Or).ignore_then(kw("replace")).or_not().map(|o| o.is_some()))
        .then_ignore(kw(object))
}

pub fn ml_statement<'a, I: Inp<'a>>(
    expr: impl Pr<'a, I, Expr<'a>> + 'a,
    query: impl Pr<'a, I, Select<'a>> + 'a,
) -> impl Pr<'a, I, Statement<'a>> {
    let clauses = clause(expr, query)
        .repeated()
        .collect::<Vec<_>>()
        .try_map(|cls, span| Bag::collect(cls).map_err(|m| Rich::custom(span, m)));

    // ---- lifecycle
    let model_head = choice((
        create_head("model"),
        kw("train").ignore_then(kw("model")).to(false),
        kw("fit")
            .ignore_then(choice((kw("unsupervised"), kw("anomaly"))).or_not())
            .ignore_then(kw("model"))
            .to(false),
    ));
    let create_model = model_head
        .then(if_not_exists())
        .then(object_name())
        .then(clauses.clone())
        .try_map(|(((replace, ine), name), bag), span| {
            build::create_model(replace, ine, name, bag).map_err(|m| Rich::custom(span, m))
        })
        .boxed();

    let create_pipeline = create_head("pipeline")
        .then(if_not_exists())
        .then(object_name())
        .then_ignore(just(T::As).or_not())
        .then(steps())
        .then(kw("comment").ignore_then(string()).or_not())
        .map(|((((or_replace, if_not_exists), name), steps), comment)| {
            MlStatement::CreatePipeline(Box::new(CreatePipeline { name, or_replace, if_not_exists, steps, comment }))
        })
        .boxed();

    let drop = just(T::Drop)
        .ignore_then(choice((
            kw("model").to(ObjectKind::Model),
            kw("pipeline").to(ObjectKind::Pipeline),
        )))
        .then(if_exists())
        .then(object_name())
        .map(|((kind, if_exists), name)| MlStatement::Drop { kind, name, if_exists })
        .boxed();

    let show_opt = choice((
        kw("family").ignore_then(named("family", Family::from_name, FAMILIES)).map(ShowOpt::Family),
        just(T::Like).ignore_then(string()).map(ShowOpt::Like),
        choice((kw("detailed"), kw("verbose"), kw("extended"))).to(ShowOpt::Detailed),
    ));
    let show = kw("show")
        .ignore_then(named("catalog", CatalogKind::from_name, CatalogKind::NAMES))
        .then(show_opt.repeated().collect::<Vec<_>>())
        .map(|(what, opts)| {
            let mut s = ShowCatalog { what, family: None, pattern: None, detailed: false };
            for o in opts {
                match o {
                    ShowOpt::Family(f) => s.family = Some(f),
                    ShowOpt::Like(p) => s.pattern = Some(p),
                    ShowOpt::Detailed => s.detailed = true,
                }
            }
            MlStatement::Show(s)
        })
        .boxed();

    let desc_opt = choice((
        kw("extended").to(DescOpt::Extended),
        kw("sections")
            .ignore_then(parens(comma_list(named("section", Section::from_name, Section::NAMES))))
            .map(DescOpt::Sections),
    ));
    let describe = kw("describe")
        .ignored()
        .or(just(T::Desc).ignored())
        .ignore_then(kw("model"))
        .ignore_then(object_name())
        .then(desc_opt.repeated().collect::<Vec<_>>())
        .map(|(name, opts)| {
            let mut d = DescribeModel { name, extended: false, sections: Vec::new() };
            for o in opts {
                match o {
                    DescOpt::Extended => d.extended = true,
                    DescOpt::Sections(s) => d.sections.extend(s),
                }
            }
            MlStatement::Describe(d)
        })
        .boxed();

    let format = kw("format").ignore_then(ident()).or_not();
    let export = kw("export")
        .ignore_then(kw("model"))
        .ignore_then(object_name())
        .then_ignore(kw("to"))
        .then(string())
        .then(format.clone())
        .map(|((name, path), format)| MlStatement::Export(ModelFile { name, path, format, or_replace: false }))
        .boxed();
    let import = kw("import")
        .ignore_then(kw("model"))
        .ignore_then(just(T::Or).ignore_then(kw("replace")).or_not().map(|o| o.is_some()))
        .then(object_name())
        .then_ignore(just(T::From))
        .then(string())
        .then(format)
        .map(|(((or_replace, name), path), format)| MlStatement::Import(ModelFile { name, path, format, or_replace }))
        .boxed();

    // ---- using models
    let predict_head = choice((
        choice((kw("predict"), kw("infer"), kw("score"))).ignore_then(kw("using")),
        kw("apply")
            .ignore_then(choice((kw("unsupervised"), kw("anomaly"))).or_not())
            .ignore_then(kw("model")),
    ));
    let predict = predict_head
        .ignore_then(object_name())
        .then(clauses.clone())
        .try_map(|(m, bag), span| build::predict(m, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();

    let explain = kw("explain")
        .ignore_then(choice((kw("model"), kw("using"))))
        .ignore_then(object_name())
        .then(clauses.clone())
        .try_map(|(m, bag), span| build::explain(m, bag, false).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let feature_importance = kw("feature")
        .ignore_then(kw("importance"))
        .ignore_then(object_name())
        .then(clauses.clone())
        .try_map(|(m, bag), span| build::explain(m, bag, true).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let evaluate = kw("evaluate")
        .then_ignore(kw("model"))
        .or(kw("model").then_ignore(kw("metrics")))
        .ignore_then(object_name())
        .then(clauses.clone())
        .try_map(|(m, bag), span| build::evaluate(m, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();

    // ---- ad-hoc unsupervised (nothing stored)
    let cluster = kw("cluster")
        .ignore_then(kw("data").or_not())
        .ignore_then(clauses.clone())
        .try_map(|bag, span| build::adhoc(Algorithm::KMeans, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let detect = kw("detect")
        .ignore_then(choice((kw("anomalies"), kw("anomaly"))))
        .ignore_then(clauses.clone())
        .try_map(|bag, span| build::adhoc(Algorithm::IsolationForest, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let reduce = kw("reduce")
        .ignore_then(kw("data").or_not())
        .ignore_then(clauses.clone())
        .try_map(|bag, span| build::adhoc(Algorithm::Pca, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();

    // ---- time series
    let forecast = kw("forecast")
        .ignore_then(choice((kw("using"), kw("model"))))
        .ignore_then(object_name())
        .then(clauses.clone())
        .try_map(|(m, bag), span| build::forecast(m, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let seasonality = kw("detect")
        .ignore_then(kw("seasonality"))
        .ignore_then(clauses.clone())
        .try_map(|bag, span| build::seasonality(bag).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let simulate = kw("simulate")
        .ignore_then(choice((kw("using"), kw("model"))))
        .ignore_then(object_name())
        .then(clauses.clone())
        .try_map(|(m, bag), span| build::simulate(m, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();

    // ---- data prep & analysis
    let prepare = kw("prepare")
        .ignore_then(
            choice((
                kw("data").ignored(),
                kw("time").then(kw("series")).ignored(),
                kw("features").ignored(),
            ))
            .or_not(),
        )
        .ignore_then(clauses.clone())
        .try_map(|bag, span| build::prepare(bag).map_err(|e| Rich::custom(span, e)))
        .boxed();
    let analyze = kw("analyze")
        .ignore_then(named("analysis", AnalyzeKind::from_name, AnalyzeKind::NAMES))
        .then(clauses)
        .try_map(|(k, bag), span| build::analyze(k, bag).map_err(|e| Rich::custom(span, e)))
        .boxed();

    choice((
        create_model, create_pipeline, drop, show, describe, export, import, predict, explain,
        feature_importance, evaluate, cluster, detect, reduce, forecast, seasonality, simulate,
        prepare, analyze,
    ))
    .map(|m| Statement::Ml(Box::new(m)))
}

