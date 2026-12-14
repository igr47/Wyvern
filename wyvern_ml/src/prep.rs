//! Preprocessing: `fit_apply` learns every step on the training matrix and transforms it;
//! `apply` replays the fitted steps on new data (no leakage, stored with the model).
//!
//! Supported: IMPUTE (mean|median|zero|constant), SCALE (standard|minmax|robust),
//! CLIP (quantiles or min/max), TRANSFORM (log|log1p|sqrt), ENCODE onehot.
//! SAMPLE / PRUNE / REDUCE return "not supported yet".

use crate::error::*;
use crate::mat::{FeatureSpace, Mat};
use crate::params::OwnedStep;
use crate::util::{mean, quantile, sorted_finite, std_dev};
use serde::{Deserialize, Serialize};
use wyvern_parse::ml::StepKind;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum Func {
    Log,
    Log1p,
    Sqrt,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Fitted {
    Impute { col: String, value: f64 },
    /// `(x - shift) / scale`: standard, minmax and robust scaling
    Affine { col: String, shift: f64, scale: f64 },
    Clip { col: String, lo: f64, hi: f64 },
    Func { col: String, f: Func },
    OneHot { col: String, levels: Vec<String> },
}

impl Fitted {
    fn col(&self) -> &str {
        match self {
            Fitted::Impute { col, .. }
            | Fitted::Affine { col, .. }
            | Fitted::Clip { col, .. }
            | Fitted::Func { col, .. }
            | Fitted::OneHot { col, .. } => col,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Pipeline {
    pub spec: Vec<OwnedStep>,
    pub steps: Vec<Fitted>,
}

fn is_cat(space: &FeatureSpace, name: &str) -> bool {
    space.cols.iter().any(|c| c.name.eq_ignore_ascii_case(name) && c.levels.is_some())
}

fn targets(step: &OwnedStep, mat: &Mat, space: &FeatureSpace, categorical: bool) -> Result<Vec<String>> {
    if step.columns.is_empty() {
        return Ok(mat.names.iter().filter(|n| is_cat(space, n) == categorical).cloned().collect());
    }
    step.columns
        .iter()
        .map(|c| {
            mat.names
                .iter()
                .find(|n| n.eq_ignore_ascii_case(c))
                .cloned()
                .ok_or_else(|| MlError::Invalid(format!("preprocessing: `{c}` is not a feature column")))
        })
        .collect()
}

impl Pipeline {
    pub fn fit_apply(spec: &[OwnedStep], mat: &mut Mat, space: &FeatureSpace) -> Result<Pipeline> {
        let mut steps = Vec::new();
        for s in spec {
            let method = s.method.as_deref().map(str::to_ascii_lowercase);
            let m = method.as_deref();
            let kind = s.kind();
            let cols = match kind {
                StepKind::Encode => targets(s, mat, space, true)?,
                StepKind::Impute | StepKind::Scale | StepKind::Clip | StepKind::Transform => {
                    targets(s, mat, space, false)?
                }
                other => return unsupported(format!("preprocessing step `{}`", other.as_str())),
            };
            for c in cols {
                let j = mat.position(&c).expect("resolved above");
                let sorted = sorted_finite(mat.col(j));
                let fitted = match kind {
                    StepKind::Impute => {
                        let v = match m.unwrap_or("mean") {
                            "mean" => mean(&sorted),
                            "median" => quantile(&sorted, 0.5),
                            "zero" => 0.0,
                            "constant" => s.params.f64(&["value"], 0.0)?,
                            o => return invalid(format!("unknown IMPUTE method `{o}` (mean, median, zero, constant)")),
                        };
                        Fitted::Impute { col: c, value: if v.is_nan() { 0.0 } else { v } }
                    }
                    StepKind::Scale => {
                        let (shift, scale) = match m.unwrap_or("standard") {
                            "standard" | "zscore" => {
                                let sd = std_dev(&sorted);
                                (
                                    if s.params.bool(&["with_mean"], true)? { mean(&sorted) } else { 0.0 },
                                    if s.params.bool(&["with_std"], true)? && sd > 0.0 { sd } else { 1.0 },
                                )
                            }
                            "minmax" => {
                                let (lo, hi) = (quantile(&sorted, 0.0), quantile(&sorted, 1.0));
                                (lo, if hi > lo { hi - lo } else { 1.0 })
                            }
                            "robust" => {
                                let iqr = quantile(&sorted, 0.75) - quantile(&sorted, 0.25);
                                (quantile(&sorted, 0.5), if iqr > 0.0 { iqr } else { 1.0 })
                            }
                            o => return invalid(format!("unknown SCALE method `{o}` (standard, minmax, robust)")),
                        };
                        Fitted::Affine { col: c, shift: if shift.is_nan() { 0.0 } else { shift }, scale }
                    }
                    StepKind::Clip => {
                        let (lo, hi) = match (s.params.opt_f64(&["min"])?, s.params.opt_f64(&["max"])?) {
                            (None, None) => (
                                quantile(&sorted, s.params.f64(&["lower"], 0.01)?),
                                quantile(&sorted, s.params.f64(&["upper"], 0.99)?),
                            ),
                            (lo, hi) => (lo.unwrap_or(f64::NEG_INFINITY), hi.unwrap_or(f64::INFINITY)),
                        };
                        Fitted::Clip { col: c, lo, hi }
                    }
                    StepKind::Transform => Fitted::Func {
                        col: c,
                        f: match m.unwrap_or("log1p") {
                            "log" => Func::Log,
                            "log1p" => Func::Log1p,
                            "sqrt" => Func::Sqrt,
                            o => return unsupported(format!("TRANSFORM `{o}` (available: log, log1p, sqrt)")),
                        },
                    },
                    StepKind::Encode => {
                        match m.unwrap_or("onehot") {
                            // text columns are already ordinal codes
                            "ordinal" | "label" => continue,
                            "onehot" => {}
                            o => return unsupported(format!("ENCODE `{o}` (available: onehot, ordinal)")),
                        }
                        let levels = space.cols.iter().find(|f| f.name.eq_ignore_ascii_case(&c)).and_then(|f| f.levels.clone());
                        Fitted::OneHot { col: c, levels: levels.unwrap_or_default() }
                    }
                    _ => unreachable!(),
                };
                apply_one(&fitted, mat)?;
                steps.push(fitted);
            }
        }
        Ok(Pipeline { spec: spec.to_vec(), steps })
    }

    pub fn apply(&self, mat: &mut Mat) -> Result<()> {
        self.steps.iter().try_for_each(|f| apply_one(f, mat))
    }
}

fn apply_one(f: &Fitted, mat: &mut Mat) -> Result<()> {
    let j = mat
        .position(f.col())
        .ok_or_else(|| MlError::Invalid(format!("preprocessing: column `{}` is missing", f.col())))?;
    match f {
        Fitted::OneHot { col, levels } => {
            let src = mat.col(j).to_vec();
            mat.remove_col(j);
            for (i, l) in levels.iter().enumerate() {
                mat.push_col(format!("{col}={l}"), src.iter().map(|&v| (v == i as f64) as u8 as f64).collect());
            }
        }
        Fitted::Impute { value, .. } => mat.col_mut(j).iter_mut().filter(|v| !v.is_finite()).for_each(|v| *v = *value),
        Fitted::Affine { shift, scale, .. } => mat.col_mut(j).iter_mut().for_each(|v| *v = (*v - shift) / scale),
        Fitted::Clip { lo, hi, .. } => mat.col_mut(j).iter_mut().filter(|v| v.is_finite()).for_each(|v| *v = v.clamp(*lo, *hi)),
        Fitted::Func { f, .. } => mat.col_mut(j).iter_mut().for_each(|v| {
            *v = match f {
                Func::Log => v.ln(),
                Func::Log1p => v.ln_1p(),
                Func::Sqrt => v.sqrt(),
            }
        }),
    }
    Ok(())
}

