//! Model + pipeline catalog. Models are JSON files, loaded lazily on first use.

use crate::error::*;
use crate::model::StoredModel;
use crate::params::OwnedStep;
use serde::{de::DeserializeOwned, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::{RwLock, Arc};
use wyvern_parse::ast::ObjectName;

const MODEL_EXT: &str = ".model.json";
const PIPE_EXT: &str = ".pipeline.json";

enum Slot {
    Mem(Arc<StoredModel>),
    Disk(PathBuf),
}

pub struct ModelStore {
    dir: Option<PathBuf>,
    models: RwLock<BTreeMap<String, Slot>>,
    pipelines: BTreeMap<String, Vec<OwnedStep>>,
}

impl Default for ModelStore {
    fn default() -> Self {
        ModelStore { dir: None, models: RwLock::new(BTreeMap::new()), pipelines: BTreeMap::new() }
    }
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    // write to a temp file first so a crash never leaves a half-written model
    let tmp = path.with_extension("tmp");
    serde_json::to_writer(BufWriter::new(File::create(&tmp)?), value)?;
    fs::rename(tmp, path)?;
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    Ok(serde_json::from_reader(BufReader::new(File::open(path)?))?)
}

fn validate(name: &str) -> Result<()> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return invalid(format!("invalid object name `{name}` (use letters, digits, `_` or `-`)"));
    }
    Ok(())
}

impl ModelStore {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        let mut s = ModelStore { dir: Some(dir.clone()), ..Default::default() };
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let Some(fname) = path.file_name().and_then(|f| f.to_str()).map(String::from) else { continue };
            if let Some(key) = fname.strip_suffix(MODEL_EXT) {
                s.models.get_mut().unwrap().insert(key.to_string(), Slot::Disk(path.clone()));
            } else if let Some(key) = fname.strip_suffix(PIPE_EXT) {
                s.pipelines.insert(key.to_string(), read_json(&path)?);
            }
        }
        Ok(s)
    }

    /// `db.name`, lower-cased. `schema.name` in the statement overrides the current database.
    pub fn key(current_db: &str, n: &ObjectName<'_>) -> String {
        format!("{}.{}", n.schema.unwrap_or(current_db), n.name).to_ascii_lowercase()
    }

    fn path(&self, key: &str, ext: &str) -> Option<PathBuf> {
        self.dir.as_ref().map(|d| d.join(format!("{key}{ext}")))
    }

    // ------------------------------------------------------------- models
    pub fn contains(&self, key: &str) -> bool {
        self.models.read().unwrap().contains_key(key)
    }

    pub fn keys(&self) -> Vec<String> {
        self.models.read().unwrap().keys().cloned().collect()
    }

    pub fn get(&self, key: &str) -> Result<Arc<StoredModel>> {
        let path = match self.models.read().unwrap().get(key) {
            Some(Slot::Mem(m)) => return Ok(m.clone()),
            Some(Slot::Disk(p)) => p.clone(),
            None => return Err(MlError::ModelNotFound(key.to_string())),
        };
        let m = Arc::new(read_json::<StoredModel>(&path)?);
        self.models.write().unwrap().insert(key.to_string(), Slot::Mem(m.clone()));
        Ok(m)
    }

    pub fn put(&self, key: String, model: StoredModel) -> Result<Arc<StoredModel>> {
        validate(&model.name)?;
        if let Some(p) = self.path(&key, MODEL_EXT) {
            write_json(&p, &model)?;
        }
        let m = Arc::new(model);
        self.models.write().unwrap().insert(key, Slot::Mem(m.clone()));
        Ok(m)
    }

    pub fn remove(&self, key: &str) -> Result<bool> {
        let existed = self.models.write().unwrap().remove(key).is_some();
        if let Some(p) = self.path(key, MODEL_EXT) {
            if p.exists() {
                fs::remove_file(p)?;
            }
        }
        Ok(existed)
    }

    // ---------------------------------------------------------- pipelines
    pub fn pipeline_keys(&self) -> Vec<String> {
        self.pipelines.keys().cloned().collect()
    }

    pub fn pipeline(&self, key: &str) -> Result<&[OwnedStep]> {
        self.pipelines
            .get(key)
            .map(Vec::as_slice)
            .ok_or_else(|| MlError::Invalid(format!("pipeline `{key}` not found")))
    }

    pub fn has_pipeline(&self, key: &str) -> bool {
        self.pipelines.contains_key(key)
    }

    pub fn put_pipeline(&mut self, key: String, name: &str, steps: Vec<OwnedStep>) -> Result<()> {
        validate(name)?;
        if let Some(p) = self.path(&key, PIPE_EXT) {
            write_json(&p, &steps)?;
        }
        self.pipelines.insert(key, steps);
        Ok(())
    }

    pub fn remove_pipeline(&mut self, key: &str) -> Result<bool> {
        let existed = self.pipelines.remove(key).is_some();
        if let Some(p) = self.path(key, PIPE_EXT) {
            if p.exists() {
                fs::remove_file(p)?;
            }
        }
        Ok(existed)
    }
}

