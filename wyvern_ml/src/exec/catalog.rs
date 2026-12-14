//! CREATE PIPELINE, DROP, SHOW, DESCRIBE, EXPORT, IMPORT.

use super::{done, MlOutput, MlRuntime};
use crate::error::*;
use crate::frame::Frame;
use crate::host::MlHost;
use crate::model::{family_name, StoredModel};
use crate::params::OwnedStep;
use crate::store::ModelStore;
use crate::util::like;
use std::fs::File;
use std::io::{BufReader, BufWriter};
use wyvern_parse::ast::ObjectName;
use wyvern_parse::ml::*;

pub fn create_pipeline(rt: &mut MlRuntime, host: &mut dyn MlHost, p: &CreatePipeline<'_>) -> Result<MlOutput> {
    let key = ModelStore::key(&host.current_db(), &p.name);
    if rt.store.has_pipeline(&key) {
        if p.if_not_exists {
            return done(format!("pipeline `{}` already exists", p.name.name));
        }
        if !p.or_replace {
            return invalid(format!("pipeline `{}` already exists (use CREATE OR REPLACE PIPELINE)", p.name.name));
        }
    }
    let steps: Vec<OwnedStep> = p.steps.iter().map(OwnedStep::from_ast).collect();
    let n = steps.len();
    rt.store.put_pipeline(key, p.name.name, steps)?;
    done(format!("created pipeline `{}` ({n} steps)", p.name.name))
}

pub fn drop(rt: &mut MlRuntime, host: &mut dyn MlHost, kind: ObjectKind, name: &ObjectName<'_>, if_exists: bool) -> Result<MlOutput> {
    let key = ModelStore::key(&host.current_db(), name);
    let dropped = match kind {
        ObjectKind::Model => rt.store.remove(&key)?,
        ObjectKind::Pipeline => rt.store.remove_pipeline(&key)?,
    };
    if !dropped && !if_exists {
        return invalid(format!("`{}` does not exist", name.name));
    }
    done(if dropped { format!("dropped `{}`", name.name) } else { format!("`{}` does not exist", name.name) })
}

pub fn show(rt: &mut MlRuntime, host: &mut dyn MlHost, s: &ShowCatalog<'_>) -> Result<MlOutput> {
    let db = host.current_db().to_ascii_lowercase();
    let prefix = format!("{db}.");
    let matches = |short: &str| s.pattern.as_ref().map_or(true, |p| like(p, short));
    let mut rows = vec![];
    match s.what {
        CatalogKind::Models => {
            for key in rt.store.keys().into_iter().filter(|k| k.starts_with(&prefix)) {
                let short = &key[prefix.len()..];
                if !matches(short) {
                    continue;
                }
                let m = rt.store.get(&key)?;
                if s.family.map_or(false, |f| f != m.family()) {
                    continue;
                }
                let mut row = vec![
                    short.to_string(),
                    m.algorithm.clone(),
                    family_name(m.family()).to_string(),
                    m.task.map_or(String::new(), |t| t.as_str().to_string()),
                    m.target.clone().unwrap_or_default(),
                    m.rows_trained.to_string(),
                ];
                if s.detailed {
                    row.extend([m.features.cols.len().to_string(), m.created_unix.to_string(), m.comment.clone().unwrap_or_default()]);
                }
                rows.push(row);
            }
            let mut cols = vec!["name", "algorithm", "family", "task", "target", "rows"];
            if s.detailed {
                cols.extend(["features", "created_unix", "comment"]);
            }
            Ok(MlOutput::Rows(Frame::text_table(&cols, rows)))
        }
        CatalogKind::Pipelines => {
            for key in rt.store.pipeline_keys().into_iter().filter(|k| k.starts_with(&prefix)) {
                let short = &key[prefix.len()..];
                if !matches(short) {
                    continue;
                }
                let steps = rt.store.pipeline(&key)?;
                let mut row = vec![short.to_string(), steps.len().to_string()];
                if s.detailed {
                    row.push(steps.iter().map(OwnedStep::describe).collect::<Vec<_>>().join("; "));
                }
                rows.push(row);
            }
            let cols: &[&str] = if s.detailed { &["name", "steps", "definition"] } else { &["name", "steps"] };
            Ok(MlOutput::Rows(Frame::text_table(cols, rows)))
        }
    }
}

pub fn describe(rt: &mut MlRuntime, host: &mut dyn MlHost, d: &DescribeModel<'_>) -> Result<MlOutput> {
    let m = rt.store.get(&ModelStore::key(&host.current_db(), &d.name))?;
    let sections: Vec<Section> = if !d.sections.is_empty() {
        d.sections.clone()
    } else if d.extended {
        vec![Section::Training, Section::Params, Section::Features, Section::Preprocessing, Section::Metrics, Section::Importance]
    } else {
        vec![Section::Training, Section::Params, Section::Features, Section::Metrics]
    };
    let mut rows: Vec<Vec<String>> = vec![];
    let mut add = |sec: &str, k: String, v: String| rows.push(vec![sec.to_string(), k, v]);
    for sec in sections {
        match sec {
            Section::Training => {
                add("training", "algorithm".into(), m.algorithm.clone());
                add("training", "family".into(), family_name(m.family()).into());
                if let Some(t) = m.task {
                    add("training", "task".into(), t.as_str().into());
                }
                if let Some(t) = &m.target {
                    add("training", "target".into(), t.clone());
                }
                add("training", "rows".into(), m.rows_trained.to_string());
                add("training", "created_unix".into(), m.created_unix.to_string());
                if let Some(c) = &m.comment {
                    add("training", "comment".into(), c.clone());
                }
            }
            Section::Params => m.params.0.iter().for_each(|(k, v)| add("params", k.clone(), v.display())),
            Section::Features => m.features.cols.iter().for_each(|c| {
                let kind = c.levels.as_ref().map_or("numeric".to_string(), |l| format!("categorical ({} levels)", l.len()));
                add("features", c.name.clone(), kind)
            }),
            Section::Metrics => m.metrics.iter().for_each(|(k, v)| add("metrics", k.clone(), v.to_string())),
            Section::Importance => m.importance_gain.iter().for_each(|(k, v)| add("importance", k.clone(), v.to_string())),
            Section::Preprocessing => m.pipeline.spec.iter().enumerate().for_each(|(i, s)| add("preprocessing", (i + 1).to_string(), s.describe())),
        }
    }
    Ok(MlOutput::Rows(Frame::text_table(&["section", "key", "value"], rows)))
}

fn check_format(f: Option<&str>) -> Result<()> {
    match f {
        None => Ok(()),
        Some(x) if x.eq_ignore_ascii_case("json") => Ok(()),
        Some(x) => unsupported(format!("model format `{x}` (only json)")),
    }
}

pub fn export(rt: &mut MlRuntime, host: &mut dyn MlHost, f: &ModelFile<'_>) -> Result<MlOutput> {
    check_format(f.format)?;
    let m = rt.store.get(&ModelStore::key(&host.current_db(), &f.name))?;
    serde_json::to_writer(BufWriter::new(File::create(&*f.path)?), &*m)?;
    done(format!("exported `{}` to {}", f.name.name, f.path))
}

pub fn import(rt: &mut MlRuntime, host: &mut dyn MlHost, f: &ModelFile<'_>) -> Result<MlOutput> {
    check_format(f.format)?;
    let key = ModelStore::key(&host.current_db(), &f.name);
    if rt.store.contains(&key) && !f.or_replace {
        return invalid(format!("model `{}` already exists (use IMPORT MODEL OR REPLACE)", f.name.name));
    }
    let mut m: StoredModel = serde_json::from_reader(BufReader::new(File::open(&*f.path)?))?;
    m.name = f.name.name.to_string();
    rt.store.put(key, m)?;
    done(format!("imported model `{}`", f.name.name))
}

