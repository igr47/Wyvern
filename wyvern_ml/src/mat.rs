//! Column-major numeric matrix + the feature encoder that builds it from a `Frame`.
//!
//! Column-major is deliberate: encoding is a straight copy per column, preprocessing
//! works on contiguous slices, linfa gets a zero-copy `ArrayView2` (Fortran layout)
//! and LightGBM gets a flat `f32` buffer with `is_row_major = false`.

use crate::error::*;
use crate::frame::Frame;
use ndarray::{Array2, ArrayView2, ShapeBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use wyvern_parse::ml::Features;
use wyvern_storage::{Column, ColumnData};

#[derive(Debug, Clone, Default)]
pub struct Mat {
    pub names: Vec<String>,
    pub data: Vec<f64>,
    pub rows: usize,
}

impl Mat {
    pub fn cols(&self) -> usize {
        self.names.len()
    }
    pub fn col(&self, j: usize) -> &[f64] {
        &self.data[j * self.rows..(j + 1) * self.rows]
    }
    pub fn col_mut(&mut self, j: usize) -> &mut [f64] {
        let r = self.rows;
        &mut self.data[j * r..(j + 1) * r]
    }
    pub fn position(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n.eq_ignore_ascii_case(name))
    }
    pub fn push_col(&mut self, name: String, v: Vec<f64>) {
        debug_assert_eq!(v.len(), self.rows);
        self.names.push(name);
        self.data.extend(v);
    }
    pub fn remove_col(&mut self, j: usize) {
        let r = self.rows;
        self.data.drain(j * r..(j + 1) * r);
        self.names.remove(j);
    }
    pub fn take_rows(&self, idx: &[usize]) -> Mat {
        let mut data = Vec::with_capacity(idx.len() * self.cols());
        for j in 0..self.cols() {
            let c = self.col(j);
            data.extend(idx.iter().map(|&i| c[i]));
        }
        Mat { names: self.names.clone(), data, rows: idx.len() }
    }
    pub fn to_f32(&self) -> Vec<f32> {
        self.data.iter().map(|&v| v as f32).collect()
    }
    pub fn view(&self) -> ArrayView2<'_, f64> {
        ArrayView2::from_shape((self.rows, self.cols()).f(), &self.data).expect("matrix shape")
    }
    pub fn from_array(a: Array2<f64>, prefix: &str) -> Mat {
        let (rows, cols) = a.dim();
        let mut data = Vec::with_capacity(rows * cols);
        for j in 0..cols {
            data.extend(a.column(j).iter().copied());
        }
        Mat { names: (1..=cols).map(|i| format!("{prefix}{i}")).collect(), data, rows }
    }
    /// Unsupervised backends cannot digest NaN.
    pub fn ensure_finite(&self) -> Result<()> {
        for j in 0..self.cols() {
            if self.col(j).iter().any(|v| !v.is_finite()) {
                return invalid(format!(
                    "feature `{}` has NULL/NaN values; add a preprocessing step such as `IMPUTE mean`",
                    self.names[j]
                ));
            }
        }
        Ok(())
    }
}

// ----------------------------------------------------------------- encoding
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeatCol {
    pub name: String,
    /// `Some` = text column, encoded as the index into this (sorted) list
    pub levels: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeatureSpace {
    pub cols: Vec<FeatCol>,
}

/// Resolves `FEATURES` against the frame (`*` = everything except `skip` / `exclude`).
pub fn resolve_features(frame: &Frame, f: &Features<'_>, skip: &[&str]) -> Result<Vec<String>> {
    match f {
        Features::Columns(cols) => cols.iter().map(|c| Ok(frame.names[frame.index_of(c).ok_or_else(|| {
            MlError::Invalid(format!("feature column `{c}` not found (available: {})", frame.names.join(", ")))
        })?].clone())).collect(),
        Features::All { exclude } => Ok(frame
            .names
            .iter()
            .zip(&frame.columns)
            .filter(|(n, c)| {
                !matches!(c.data, ColumnData::Uuid(_))
                    && !skip.iter().chain(exclude.iter()).any(|s| s.eq_ignore_ascii_case(n))
            })
            .map(|(n, _)| n.clone())
            .collect()),
    }
}

impl FeatureSpace {
    pub fn infer(frame: &Frame, names: &[String]) -> Result<Self> {
        let mut cols = Vec::with_capacity(names.len());
        for n in names {
            let c = frame.col(n)?;
            let levels = match &c.data {
                ColumnData::Text(v) => {
                    let set: BTreeSet<&str> =
                        v.iter().enumerate().filter(|(i, _)| !c.is_null(*i)).map(|(_, s)| s.as_str()).collect();
                    if set.len() > 10_000 {
                        return invalid(format!("text feature `{n}` has {} distinct values; drop or hash it", set.len()));
                    }
                    Some(set.into_iter().map(String::from).collect())
                }
                ColumnData::Uuid(_) => return invalid(format!("UUID column `{n}` cannot be a feature")),
                _ => None,
            };
            cols.push(FeatCol { name: n.clone(), levels });
        }
        Ok(FeatureSpace { cols })
    }

    pub fn encode(&self, frame: &Frame) -> Result<Mat> {
        let mut data = Vec::with_capacity(frame.rows * self.cols.len());
        for fc in &self.cols {
            let c = frame
                .col(&fc.name)
                .map_err(|_| MlError::Invalid(format!("input is missing feature column `{}`", fc.name)))?;
            push_column(&mut data, c, fc.levels.as_deref())?;
        }
        Ok(Mat { names: self.cols.iter().map(|c| c.name.clone()).collect(), data, rows: frame.rows })
    }
}

fn push_column(out: &mut Vec<f64>, c: &Column, levels: Option<&[String]>) -> Result<()> {
    let n = c.len();
    match (&c.data, levels) {
        (ColumnData::Text(v), Some(lv)) => {
            let map: HashMap<&str, f64> = lv.iter().enumerate().map(|(i, s)| (s.as_str(), i as f64)).collect();
            out.extend(v.iter().map(|s| map.get(s.as_str()).copied().unwrap_or(f64::NAN)));
        }
        (ColumnData::Text(_), None) => return invalid("text column cannot be used as a number"),
        (ColumnData::Bool(v), _) => out.extend(v.iter().map(|&b| b as u8 as f64)),
        (ColumnData::Int(v), _) | (ColumnData::DateTime(v), _) => out.extend(v.iter().map(|&x| x as f64)),
        (ColumnData::Float(v), _) => out.extend_from_slice(v),
        (ColumnData::Date(v), _) => out.extend(v.iter().map(|&x| x as f64)),
        (ColumnData::Uuid(_), _) => return invalid("UUID column cannot be used as a number"),
    }
    if let Some(nulls) = &c.nulls {
        let start = out.len() - n;
        for (i, &is_null) in nulls.iter().enumerate() {
            if is_null {
                out[start + i] = f64::NAN;
            }
        }
    }
    Ok(())
}

/// Numeric view of a column (NULL -> NaN).
pub fn column_to_f64(c: &Column) -> Result<Vec<f64>> {
    let mut v = Vec::with_capacity(c.len());
    push_column(&mut v, c, None)?;
    Ok(v)
}

