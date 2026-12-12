//! ML statements. Grammar: `HEAD clause*`, clauses in any order (see `clauses`).
//! Wiring: `statement.rs` calls `ml::ml_statement(expr, query)` *before* `meta::*`

mod build;
mod clauses;
mod prep;
mod shared;
mod stmts;

pub use build::SIM_PARAMS;
pub use stmts::ml_statement;

