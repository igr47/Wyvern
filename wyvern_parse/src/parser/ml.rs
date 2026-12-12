//! ML Statements. Grammer: `HEAD Clause`, clauses in order (see `clauses`).
//! Wiring: `statement.rs` calls `ml::ml_statement(expr, query)` *before* `meta::*` 

mod shared;
mod build;
mod clauses;
