//! # wyvern_engine
//!
//! Executes parsed DataQl statements against `wyvern_storage`.
//!
//! ```no_run
//! let mut engine = wyvern_engine::Engine::open("./data")?;
//! for out in engine.execute("CREATE TABLE t (a INT); INSERT INTO t VALUES (1),(2); SELECT sum(a)
//! FROM t")? {
//!     println!("{out}");
//! }
//!
//! # Ok::<(), wyvern_engine::EngineError>(())
//! ```
//!
//! Layout 
//! * `select`, `join`, `window`, `agg`  query execution (streaming, vectorised)
//! * `bind`, `eval`, `scalar`, `cast`   expressions 
//! * `ddl`, `dml`, `meta`, `io`         statements and csv import 
//! * `ctx`, `batch`, `result`           session state and data carriers

pub mod agg;
pub mod batch;
pub mod bind;
pub mod cast;
pub mod ctx;
mod ddl;
mod dml;
pub mod error;
pub mod io;
pub mod eval;
pub mod join;
mod meta;
pub mod result;
pub mod scalar;
pub mod window;

use ctx::{Ctx, Session};
use wyvern_storage::{Storage, Table};

/// Where  table lives 
#[derive(Clone, Debug)]
pub(crate) enum Loc {
    Temp,
    Db(String),
}

/// One session over one storage. Not `Sync`; wrap in a `MUTEX`
pub struct Engine {
    pub(crate) storage: Storage,
    pub(crate) session: Session,
}
