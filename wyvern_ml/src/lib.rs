//! # wyvern_ml
//!
//! Executes `MlStatement`s. The crate never touches the engine directly: data comes
 //! in and goes out through the [`MlHost`] trait, so there is no dependency cycle
//! (`wyvern_engine -> wyvern_ml -> wyvern_parse + wyvern_storage`).
//!
//! * `backend/`  one file per library: LightGBM, linfa clustering, anomaly, reduction
//! * `exec/`     one file per statement family (create, predict, evaluate, ...)
//! * `mat`, `prep`, `split`, `metrics`, `output`   shared, algorithm-agnostic plumbing
//! * `store`     model / pipeline catalog (in memory, JSON files on disk, lazy loading)

mod backend;
mod error;
mod exec;
mod frame;
mod host;
mod learner;
mod mat;
mod metrics;
mod model;
mod output;
mod params;
mod prep;
mod split;
mod store;
mod target;
mod util;
mod scalar;

pub use error::{MlError, Result};
pub use exec::{MlOutput, MlRuntime};
pub use frame::Frame;
pub use host::MlHost;
pub use scalar::SCALAR_FN;


