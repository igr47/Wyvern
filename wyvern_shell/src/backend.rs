//! streams each statement's output over an mpsc channel.
//! The UI never blocks; `Engine` is moved into a worker thread.

use std::{
    sync::mpsc::{Sender},
    thread,
};

use wyvern_engine::{Engine, Output, ResultSet};

use crate::app::LineKind;

pub enum BackendEvent {
    Line(LineKind, String),
    DatabaseCreated(String),
    DatabaseDropped(String),
    TableCreated { db: String, table: String },
    TableDropped { db: String, table: String },
    DbSelected(String),
    TableList { db: String, tables: Vec<String> },
    DatabaseList(Vec<String>),
    /// Sent once when a query is completely done.
    Finished,
    /// Fatal engine error - UI should surface and stop.
    Fatal(String),
}


pub struct Backend {
    tx: Sender<BackendEvent>,
    engine: Option<Engine>,
    current_db: String,
    data_dir: std::path::PathBuf,
}

impl Backend {
    pub fn new(tx: Sender<BackendEvent>, data_dir: impl Into<std::path::PathBuf>) -> Self {
        Self { tx, engine: None, current_db: "main".into(), data_dir: data_dir.into() }
    }

    /// Run a query string. Blocks the calling thread; spawn one per query.
    pub fn execute(&self, query: String, current_db: Option<String>) {
        let tx = self.tx.clone();
        let dir = self.data_dir.clone();
        thread::spawn(move || {
            let mut engine = match Engine::open(&dir) {
                Ok(e) => e,
                Err(e) => {
                    let _ = tx.send(BackendEvent::Fatal(format!("open: {e}")));
                    let _ = tx.send(BackendEvent::Finished);
                    return;
                }
            };

            // Align session with the UI's current db.
            if let Some(db) = current_db {
                if db != engine.current_database() {
                    if engine.execute(&format!("USE {db}")).is_err() {
                        let _ = tx.send(BackendEvent::Line(
                            LineKind::Warn,
                            format!("could not switch to database `{db}`; using `{}`", engine.current_database()),
                        ));
                    }
                }
            }

            match engine.execute(&query) {
                Ok(outs) => emit_outputs(&tx, &engine, outs),
                Err(e) => {
                    let msg = format!("{e}");
                    for line in msg.lines() {
                        let _ = tx.send(BackendEvent::Line(LineKind::Error, line.into()));
                    }
                }
            }

            let _ = tx.send(BackendEvent::Finished);
        });
    }

    /// Ask the engine for the catalog without running user SQL.
    pub fn refresh_catalog(&self, db: String) {
        let tx = self.tx.clone();
        let dir = self.data_dir.clone();
        thread::spawn(move || {
            let Ok(mut engine) = Engine::open(&dir) else { return };

            // Always broadcast the database list.
            let _ = tx.send(BackendEvent::DatabaseList(engine.database_names()));

            // Switch session to the requested db, then enumerate its tables.
            if engine.execute(&format!("USE {db}")).is_ok()
                && let Ok(rs) = engine.query("SHOW TABLES")
            {
                let tables: Vec<String> = rs
                    .columns
                    .get(0)
                    .map(|c| (0..rs.rows).map(|i| c.get(i).to_string()).collect())
                    .unwrap_or_default();
                let _ = tx.send(BackendEvent::TableList { db, tables });
            }
        });
    }
    /*pub fn refresh_catalog(&self, db: String) {
        let tx = self.tx.clone();
        let dir = self.data_dir.clone();
        thread::spawn(move || {
            let Ok(mut engine) = Engine::open(&dir) else { return };
            let dbs = engine.database_names();
            let _ = tx.send(BackendEvent::DatabaseList(dbs));
            if engine.execute(&format!("SHOW TABLES FROM {db}")).is_ok() {
                // Reuse SHOW to enumerate; on real engines expose a catalog API.
                if let Ok(rs) = engine.query(&format!("SHOW TABLES FROM {db}")) {
                    let tables: Vec<String> = rs
                        .columns
                        .get(0)
                        .map(|c| (0..rs.rows).map(|i| c.get(i).to_string()).collect())
                        .unwrap_or_default();
                    let _ = tx.send(BackendEvent::TableList { db, tables });
                }
            }
        });
    }*/
}

fn emit_outputs(tx: &Sender<BackendEvent>, engine: &Engine, outs: Vec<Output>) {
    for out in outs {
        match out {
            Output::Rows(rs) => emit_rows(tx, rs),
            Output::Done { message, affected } => {
                let kind = if message.starts_with('✘') { LineKind::Error } else { LineKind::Success };
                let _ = tx.send(BackendEvent::Line(kind, format!("✔ {message} ({affected} rows)")));
                // Fan out structural events so the catalog panel updates live.
                if message.starts_with("created database") {
                    if let Some(name) = last_backtick(&message) {
                        let _ = tx.send(BackendEvent::DatabaseCreated(name));
                    }
                } else if message.starts_with("dropped database") {
                    if let Some(name) = last_backtick(&message) {
                        let _ = tx.send(BackendEvent::DatabaseDropped(name));
                    }
                } else if message.starts_with("using database") {
                    let _ = tx.send(BackendEvent::DbSelected(engine.current_database().into()));
                } else if message.starts_with("created table") || message.starts_with("created model") {
                    if let Some(t) = last_backtick(&message) {
                        let _ = tx.send(BackendEvent::TableCreated {
                            db: engine.current_database().into(),
                            table: t,
                        });
                    }
                } else if message.starts_with("dropped table") {
                    if let Some(t) = last_backtick(&message) {
                        let _ = tx.send(BackendEvent::TableDropped {
                            db: engine.current_database().into(),
                            table: t,
                        });
                    }
                }
            }
        }
    }
}

fn last_backtick(s: &str) -> Option<String> {
    let start = s.rfind('`')?;
    let rest = &s[..start];
    let end = rest.rfind('`')?;
    Some(rest[end + 1..].to_string())
}

fn emit_rows(tx: &Sender<BackendEvent>, rs: ResultSet) {
    if rs.names.is_empty() {
        let _ = tx.send(BackendEvent::Line(LineKind::Success, format!("✔ {} rows", rs.rows)));
        return;
    }
    // Compute widths from values (same shape the mock used).
    let mut widths: Vec<usize> = rs.names.iter().map(|n| n.len()).collect();
    let mut strings: Vec<Vec<String>> = Vec::with_capacity(rs.rows);
    for r in 0..rs.rows {
        let row: Vec<String> = rs.columns.iter().map(|c| c.get(r).to_string()).collect();
        for (i, s) in row.iter().enumerate() {
            if s.len() > widths[i] {
                widths[i] = s.len();
            }
        }
        strings.push(row);
    }
    let fmt_row = |cells: &[String]| {
        cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{:<w$}", c, w = *w))
            .collect::<Vec<_>>()
            .join(" │ ")
    };
    let _ = tx.send(BackendEvent::Line(LineKind::Header, fmt_row(&rs.names)));
    let sep = widths.iter().map(|w| "─".repeat(*w)).collect::<Vec<_>>().join("─┼─");
    let _ = tx.send(BackendEvent::Line(LineKind::Dim, sep));
    for row in strings {
        let _ = tx.send(BackendEvent::Line(LineKind::Row, fmt_row(&row)));
    }
    let _ = tx.send(BackendEvent::Line(LineKind::Dim, format!("({} rows)", rs.rows)));
}

