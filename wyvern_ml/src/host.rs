use crate::{Frame, Result};
use wyvern_parse::ast::ObjectName;
use wyvern_parse::ml::Source;

/// What the ML layer needs from the engine. Implemented in `wyvern_engine`.
pub trait MlHost {
    /// Database used to namespace models (`main.churn`).
    fn current_db(&self) -> String;
    /// Runs `SELECT * FROM <relation> [WHERE filter]` and returns the columns as they are.
    fn fetch(&mut self, source: &Source<'_>) -> Result<Frame>;
    /// Creates (or replaces) a table from a frame.
    fn store(&mut self, into: &ObjectName<'_>, frame: Frame) -> Result<()>;
}


