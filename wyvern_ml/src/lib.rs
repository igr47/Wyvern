//! # wyvern_ml
//!
//! Executes `MLStatement`s. The crate never touches the engine directly: data comes 
//! in and goes out through the [`MLHost`] trait, so there is no dependency cycle 
//! (`wyvern_engine -> wyvern_ml -> wyvern_parse + wyvern_storage`)
//!
//! * `backend/`   one file per library: LIGHTGBM, linfa clustering, anomaly reduction
//! * `exec/`      one file per statement family (create, predict, evaluate, ...)
//! * `mat`, `prep`, `split`, `metrics`, `output`, shared, algorithm-agnostic plumbing
//! * `store`      model / pipeline catalog (in memory, JSON files on disk, lazy loding)

mod backend;
mod error;
mod exec;
mod learner;
mod mat;
mod params;
mod frame;
mod store;
mod host;
mod output;
mod model;
mod util;
