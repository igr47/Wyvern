//! # wyvern_engine
//!
//! Executes parsed DataQL statements against `wyvern_storage`.
//!
//! ```no_run
//! let mut engine = wyvern_engine::Engine::open("./data")?;
//! for out in engine.execute("CREATE TABLE t (a INT); INSERT INTO t VALUES (1),(2); SELECT sum(a) FROM t")? {
//!     println!("{out}");
//! }
//! # Ok::<(), wyvern_engine::EngineError>(())
//! ```
//!
//! Layout
//! * `select`, `join`, `window`, `agg`   query execution (streaming, vectorised)
//! * `bind`, `eval`, `scalar`, `cast`    expressions
//! * `ddl`, `dml`, `meta`, `io`          statements and CSV import
//! * `ctx`, `batch`, `result`            session state and data carriers

pub mod agg;
pub mod batch;
pub mod bind;
pub mod cast;
pub mod ctx;
mod ddl;
mod dml;
pub mod error;
pub mod eval;
pub mod io;
pub mod join;
mod meta;
pub mod result;
pub mod scalar;
pub mod select;
pub mod window;
pub mod plot;
pub mod ml_host;

pub use error::{EngineError, Result};
pub use result::{Output, ResultSet};
pub use plot::SharedEngine;
pub use wyvern_storage::DataType;

use ctx::{Ctx, Session};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use wyvern_parse::ast::{ObjectName, Statement};
use wyvern_storage::{Storage, Table};

/// Where a table lives.
#[derive(Clone, Debug)]
pub(crate) enum Loc {
    Temp,
    Db(String),
}

/// One session over one storage folder. Not `Sync`; wrap in a `Mutex` to share.
pub struct Engine {
    pub(crate) storage: Storage,
    pub(crate) session: Session, 
    /// Weak self-handle used by PLOT REALTIME's polling thread to re-run
    /// queries. `None` for a plain `Engine::open`; set by `SharedEngine::new`.
    pub(crate) me: Option<std::sync::Weak<std::sync::Mutex<Engine>>>,
    pub(crate) ml: wyvern_ml::MlRuntime,
    #[cfg(feature = "realtime")]
    pub(crate) plots: Vec<wyvern_plot::PlotHandle>,
}

impl Engine {
    /// Opens (or creates) a data folder; each database is `<folder>/<name>.wyv`.
    pub fn open(dir: impl AsRef<Path>) -> Result<Engine> {
        Engine::with_storage(Storage::open(dir)?)
    }

    /// Nothing is written to disk.
    pub fn in_memory() -> Engine {
        Engine::with_storage(Storage::in_memory()).expect("in-memory storage cannot fail")
    }

    fn with_storage(mut storage: Storage) -> Result<Engine> {
        storage.create_database("main", true)?;
        let current_db = storage.database("main").map(|d| d.name.clone()).unwrap_or_else(|| "main".into());
        let ml = wyvern_ml::MlRuntime::with_dir(storage.root().map(|r| r.join("_models")))
        .map_err(|e| EngineError::msg(e.to_string()))?;
        Ok(Engine { storage, session: Session { current_db, temp: HashMap::new() }, me: None, ml,
                    #[cfg(feature = "realtime")] plots: Vec::new()})
    }

    pub fn current_database(&self) -> &str {
        &self.session.current_db
    }

    pub fn database_names(&self) -> Vec<String> {
        self.storage.database_names()
    }

    /// Like `execute`, but hands each output over as soon as it exists, so a
    /// failing statement doesn't swallow the earlier results.
    pub fn execute_with(&mut self, sql: &str, mut on: impl FnMut(Output)) -> Result<()> {
        let stmts = wyvern_parse::parse_script(sql).map_err(EngineError::Parse)?;
        for s in &stmts {
            let o = match &s.node {
                Statement::Plot(p) => self.plot(p, Some(&sql[s.span.start..s.span.end]))?,
                n => self.run(n)?,
            };
            on(o);
        }
        Ok(())
    }

    /// Parses and runs a script; stops at the first failing statement
    /// (earlier statements stay committed).
    pub fn execute(&mut self, sql: &str) -> Result<Vec<Output>> {
        let mut out = Vec::new();
        self.execute_with(sql, |o| out.push(o))?;
        Ok(out)
    }

    #[cfg(feature = "realtime")]
    pub(crate) fn take_plots(&mut self) -> Vec<wyvern_plot::PlotHandle> {
        std::mem::take(&mut self.plots)
    }

    /// Runs a script and returns the rows of its last statement.
    pub fn query(&mut self, sql: &str) -> Result<ResultSet> {
        match self.execute(sql)?.pop() {
            Some(Output::Rows(r)) => Ok(r),
            _ => Err(EngineError::msg("statement did not return rows")),
        }
    }

    /// Compacts the current database file (also happens automatically when it is mostly dead space).
    pub fn vacuum(&mut self) -> Result<()> {
        let name = self.session.current_db.clone();
        if let Some(db) = self.storage.database_mut(&name) {
            db.vacuum()?;
        }
        Ok(())
    }

    pub(crate) fn ctx(&self) -> Ctx<'_> {
        Ctx { storage: &self.storage, session: &self.session, ml: Some(&self.ml) }
    }

    pub fn run(&mut self, st: &Statement) -> Result<Output> {
        let done = |message: String, affected: usize| Ok(Output::Done { message, affected });
        match st {
            Statement::Select(q) => Ok(Output::Rows(select::execute_select(&self.ctx(), q)?)),
            Statement::CreateDatabase { name, if_not_exists } => {
                let made = self.storage.create_database(name, *if_not_exists)?;
                done(if made { format!("created database `{name}`") } else { format!("database `{name}` already exists") }, 0)
            }
            Statement::UseDatabase { name } => {
                let Some(db) = self.storage.database(name) else {
                    bail!("database `{name}` not found");
                };
                self.session.current_db = db.name.clone();
                done(format!("using database `{}`", self.session.current_db), 0)
            }
            Statement::DropDatabase { name, if_exists } => {
                if name.eq_ignore_ascii_case(&self.session.current_db) {
                    bail!("cannot drop the database in use; USE another one first");
                }
                let dropped = self.storage.drop_database(name, *if_exists)?;
                done(if dropped { format!("dropped database `{name}`") } else { format!("database `{name}` does not exist") }, 0)
            }
            Statement::CreateTable(ct) => self.create_table(ct),
            Statement::DropTable { names, if_exists } => self.drop_tables(names, *if_exists),
            Statement::AlterTable(a) => self.alter_table(a),
            Statement::Insert(i) => self.insert(i),
            Statement::Update(u) => self.update(u),
            Statement::Delete(d) => self.delete(d),
            Statement::Load(l) => self.load(l),
            Statement::Show(t) => self.show(*t),
            Statement::Describe { table } => self.describe(table),
            Statement::Summarize(r) => self.summarize(r),
            Statement::Plot(p) => self.plot(p, None),
            Statement::Ml(m) => self.ml(m),
        }
    }

    // ---------------------------------------------------------- table registry
    pub(crate) fn locate(&self, n: &ObjectName) -> Result<Option<(Loc, Arc<Table>)>> {
        match n.schema {
            None => {
                if let Some(t) = self.session.temp.get(&n.name.to_ascii_lowercase()) {
                    return Ok(Some((Loc::Temp, t.clone())));
                }
                let db = &self.session.current_db;
                Ok(self.storage.database(db).and_then(|d| d.table(n.name)).map(|t| (Loc::Db(db.clone()), t)))
            }
            Some(dbn) => {
                let Some(db) = self.storage.database(dbn) else { bail!("database `{dbn}` not found") };
                Ok(db.table(n.name).map(|t| (Loc::Db(db.name.clone()), t)))
            }
        }
    }

    pub(crate) fn locate_required(&self, n: &ObjectName) -> Result<(Loc, Arc<Table>)> {
        self.locate(n)?.ok_or_else(|| EngineError::msg(format!("table `{}` not found", n.name)))
    }

    pub(crate) fn put(&mut self, loc: &Loc, t: Table) -> Result<()> {
        match loc {
            Loc::Temp => {
                self.session.temp.insert(t.name.to_ascii_lowercase(), Arc::new(t));
            }
            Loc::Db(name) => {
                let db = self.storage.database_mut(name).ok_or_else(|| EngineError::msg(format!("database `{name}` not found")))?;
                db.put_table(t);
                db.commit()?;
            }
        }
        Ok(())
    }

    pub(crate) fn remove(&mut self, loc: &Loc, name: &str) -> Result<()> {
        match loc {
            Loc::Temp => {
                self.session.temp.remove(&name.to_ascii_lowercase());
            }
            Loc::Db(db) => {
                let d = self.storage.database_mut(db).ok_or_else(|| EngineError::msg(format!("database `{db}` not found")))?;
                d.remove_table(name);
                d.commit()?;
            }
        }
        Ok(())
    }
}

