//! wyvern_engine/src/ml_host.rs  --  glue between the engine and `wyvern_ml`.
//! 2. lib.rs:          mod ml_host;
//!                     pub(crate) ml: wyvern_ml::MlRuntime,        // new field on `Engine`
//!    in `with_storage`:
//!        let ml = wyvern_ml::MlRuntime::with_dir(storage.root().map(|r| r.join("_models")))
//!            .map_err(|e| EngineError::msg(e.to_string()))?;
//!        Ok(Engine { storage, session: Session { .. }, me: None, ml })
//!    in `run`:   Statement::Ml(m) => self.ml(m),                  // replaces `todo!()`
//!
//! (Storage::open only picks up `*.wyv`, so the `_models` folder next to the databases is ignored by it.)

use crate::result::{Output, ResultSet};
use crate::{Engine, EngineError, Loc, Result};
use wyvern_ml::{Frame, MlError, MlHost, MlOutput, MlRuntime};
use wyvern_parse::ast::{ObjectName, Relation, Select, SelectItem, TableFactor, TableRef};
use wyvern_parse::ml::{MlStatement, Source};
use wyvern_storage::{Field, Schema, TableKind};

struct EngineHost<'e>(&'e mut Engine);

fn host_err(e: impl std::fmt::Display) -> MlError {
    MlError::Host(e.to_string())
}

impl MlHost for EngineHost<'_> {
    fn current_db(&self) -> String {
        self.0.session.current_db.clone()
    }

    fn fetch(&mut self, src: &Source<'_>) -> wyvern_ml::Result<Frame> {
        // `SELECT * FROM <table | (query)> [WHERE ..]` through the normal query path,
        // so zone-map pruning and filters work exactly as in SQL.
        let (factor, alias) = match &src.relation {
            Relation::Table(n) => (TableFactor::Table(*n), None),
            Relation::Query(q) => (TableFactor::Subquery(q.clone()), Some("_ml_src")),
        };
        let select = Select {
            distinct: false,
            projection: vec![SelectItem::Wildcard { exclude: vec![] }],
            from: Some(TableRef { factor, alias }),
            joins: vec![],
            filter: src.filter.clone(),
            group_by: None,
            having: None,
            order_by: vec![],
            limit: None,
            offset: None,
        };
        let rs = crate::select::execute_select(&self.0.ctx(), &select).map_err(host_err)?;
        Ok(Frame { names: rs.names, columns: rs.columns, rows: rs.rows })
    }

    fn store(&mut self, into: &ObjectName<'_>, frame: Frame) -> wyvern_ml::Result<()> {
        let current = self.0.session.current_db.clone();
        // replace in place when the table exists, otherwise create it in the current / named database
        let loc = match self.0.locate(into).map_err(host_err)? {
            Some((loc, _)) => loc,
            None => Loc::Db(into.schema.map(str::to_string).unwrap_or(current.clone())),
        };
        let (db_name, kind) = match &loc {
            Loc::Db(d) => (d.clone(), TableKind::Persistent),
            Loc::Temp => (current, TableKind::Temporary),
        };
        let fields: Vec<Field> =
            frame.names.iter().zip(&frame.columns).map(|(n, c)| Field::new(n.clone(), c.dtype())).collect();
        let cols = frame
            .columns
            .into_iter()
            .map(|c| std::sync::Arc::try_unwrap(c).unwrap_or_else(|a| (*a).clone()))
            .collect();
        let db = self
            .0
            .storage
            .database(&db_name)
            .ok_or_else(|| MlError::Host(format!("database `{db_name}` not found")))?;
        let table = db.new_table(into.name, kind, Schema::new(fields)).append(cols).map_err(host_err)?;
        self.0.put(&loc, table).map_err(host_err)
    }
}

impl Engine {
    pub(crate) fn ml(&mut self, st: &MlStatement<'_>) -> Result<Output> {
        // take the runtime out so the host can borrow the whole engine mutably
        let mut rt: MlRuntime = std::mem::take(&mut self.ml);
        let res = rt.execute(&mut EngineHost(self), st);
        self.ml = rt;
        match res.map_err(|e| EngineError::msg(e.to_string()))? {
            MlOutput::Rows(f) => Ok(Output::Rows(ResultSet {
                types: f.columns.iter().map(|c| c.dtype()).collect(),
                names: f.names,
                columns: f.columns,
                rows: f.rows,
            })),
            MlOutput::Done { message, affected } => Ok(Output::Done { message, affected }),
        }
    }
}

