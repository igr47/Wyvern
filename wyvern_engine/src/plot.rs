//! Engine-side glue for PLOT: builds Frames from relations, renders statics,
//! and hands realtime plots a closure that re-runs the query on demand.

use std::sync::{Arc, Mutex, Weak, MutexGuard};
use crate::result::ResultSet;

use wyvern_parse::ast::{
    self, ObjectName, Relation, Select, SelectItem, Statement, TableFactor, TableRef,
};
use wyvern_plot::{DataProvider, Frame, PlotError, PlotSpec, RealtimeOptions};

use crate::{select, Engine, Output, Result};

/// A cloned, thread-safe handle onto one `Engine`. Use this when you want to
/// run `PLOT REALTIME` (which keeps querying in the background after the call
/// returns). The inner `Mutex` is only ever held for the duration of one query.
#[derive(Clone)]
pub struct SharedEngine(Arc<Mutex<Engine>>);

impl SharedEngine {
    pub fn new(e: Engine) -> Self {
        SharedEngine(Arc::new_cyclic(|w| {
            let mut e = e;
            e.me = Some(w.clone());
            Mutex::new(e)
        }))
    }

    // survives a panic in an earlier call (matters for C / Python hosts)
    fn g(&self) -> MutexGuard<'_, Engine> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn execute_with(&self, sql: &str, on: impl FnMut(Output)) -> Result<()> {
        self.g().execute_with(sql, on)
    }


    pub fn execute(&self, sql: &str) -> Result<Vec<Output>> {
        self.g().execute(sql)
    }

    pub fn current_database(&self) -> String {
        self.g().current_database().to_string()
    }
    pub fn query(&self, sql: &str) -> Result<ResultSet> {
        self.g().query(sql)
    }
    pub fn database_names(&self) -> Vec<String> {
        self.g().database_names()
    }
    
    /// Blocks until every realtime window opened through this engine is closed.
    /// The lock is NOT held while waiting (the pollers need it).
    #[cfg(feature = "realtime")]
    pub fn wait_plots(&self) {
        let handles = self.g().take_plots();
        for h in handles { h.wait(); }
    }
    #[cfg(not(feature = "realtime"))]
    pub fn wait_plots(&self) {}
}

/// `SELECT * FROM n` — used to materialise a bare table source as a frame.
fn star_from(n: ObjectName<'_>) -> Select<'_> {
    Select {
        distinct: false,
        projection: vec![SelectItem::Wildcard { exclude: vec![] }],
        from: Some(TableRef {
            factor: TableFactor::Table(n),
            alias: None,
        }),
        joins: vec![],
        filter: None,
        group_by: None,
        having: None,
        order_by: vec![],
        limit: None,
        offset: None,
    }
}

impl Engine {
    /// Runs every distinct relation in the plot and packs them as `Frame`s,
    /// one per entry of `Plot::relations()` (so the plot crate can align them
    /// with `Plot::relation_index`).
    pub(crate) fn frames(&self, p: &ast::Plot<'_>) -> Result<Vec<Frame>> {
        p.relations()
            .into_iter()
            .map(|r| {
                let rs = match r {
                    Relation::Query(q) => select::execute_select(&self.ctx(), q)?,
                    Relation::Table(n) => select::execute_select(&self.ctx(), &star_from(*n))?,
                };
                Ok(Frame::new(rs.names, rs.types, rs.columns, rs.rows))
            })
            .collect()
    }

    /// `text` is the raw statement slice. It's only required for realtime plots,
    /// which re-parse it every refresh cycle.
    pub(crate) fn plot(&mut self, p: &ast::Plot<'_>, text: Option<&str>) -> Result<Output> {
        let spec = PlotSpec::from_ast(p)?;

        if !spec.realtime {
            let files = wyvern_plot::render_static(&spec, &self.frames(p)?)?;
            let list = files
                .iter()
                .map(|f| f.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(Output::Done {
                message: format!("plot written: {list}"),
                affected: 0,
            });
        }
        self.start_realtime(spec, text)
    }

    #[cfg(feature = "realtime")]
    fn start_realtime(&mut self, spec: PlotSpec, text: Option<&str>) -> Result<Output> {
        let (Some(text), Some(me)) = (text, self.me.clone()) else {
            crate::bail!("PLOT REALTIME needs a shared engine: use `SharedEngine::new(engine)`");
        };
        let provider = EngineProvider { engine: me, sql: text.to_string() };
        let h = wyvern_plot::spawn_realtime(spec, provider, RealtimeOptions::default())?;
        self.plots.retain(|p| p.is_running());
        self.plots.push(h);
        Ok(Output::Done { message: "realtime plot started (own window)".into(), affected: 0 })
    }

    #[cfg(not(feature = "realtime"))]
    fn start_realtime(&mut self, _: PlotSpec, _: Option<&str>) -> Result<Output> {
        crate::bail!("PLOT REALTIME is not available: this build has no `realtime` feature")
    }
}

/// Re-parses `sql` every refresh tick, so changes visible to `engine` (new rows
/// from INSERT/UPDATE, schema changes) show up live.
struct EngineProvider {
    engine: Weak<Mutex<Engine>>,
    sql: String,
}

impl DataProvider for EngineProvider {
    fn fetch(&mut self) -> wyvern_plot::Result<Vec<Frame>> {
        // If the engine has been dropped, stop quietly.
        let eng = self.engine.upgrade().ok_or(PlotError::Stopped)?;
        let eng = eng.lock().map_err(|_| PlotError::Stopped)?;
        let stmts = wyvern_parse::parse_script(&self.sql)
            .map_err(|_| PlotError::Spec("plot statement no longer parses".into()))?;
        match stmts.first().map(|s| &s.node) {
            Some(Statement::Plot(p)) => eng
                .frames(p)
                .map_err(|e| PlotError::Data(e.to_string())),
            _ => Err(PlotError::Stopped),
        }
    }
}

