//! What a statement returns.

use std::fmt;
use std::sync::Arc;
use wyvern_storage::{Column, DataType, Value};

#[derive(Debug, Clone)]
pub struct ResultSet {
    pub names: Vec<String>,
    pub types: Vec<DataType>,
    pub columns: Vec<Arc<Column>>,
    pub rows: usize,
}

impl ResultSet {
    pub fn row(&self, i: usize) -> Vec<Value> {
        self.columns.iter().map(|c| c.get(i)).collect()
    }

    pub fn iter_rows(&self) -> impl Iterator<Item = Vec<Value>> + '_ {
        (0..self.rows).map(|i| self.row(i))
    }

    /// Single text column result (SHOW ...).
    pub fn text_column(name: &str, values: Vec<String>) -> ResultSet {
        let rows = values.len();
        ResultSet {
            names: vec![name.to_string()],
            types: vec![DataType::Text],
            columns: vec![Arc::new(Column::from_strings(values))],
            rows,
        }
    }

    /// Pretty ASCII table, at most `max_rows` data rows.
    pub fn format_table(&self, max_rows: usize) -> String {
        let shown = self.rows.min(max_rows);
        let cells: Vec<Vec<String>> = (0..shown)
            .map(|i| self.columns.iter().map(|c| truncate(&c.get(i).to_string(), 60)).collect())
            .collect();
        let widths: Vec<usize> = self
            .names
            .iter()
            .enumerate()
            .map(|(j, n)| cells.iter().map(|r| r[j].chars().count()).chain([n.chars().count()]).max().unwrap_or(0))
            .collect();
        let right: Vec<bool> = self.types.iter().map(|t| t.is_numeric()).collect();
        let pad = |s: &str, w: usize, r: bool| {
            let fill = " ".repeat(w.saturating_sub(s.chars().count()));
            if r { format!("{fill}{s}") } else { format!("{s}{fill}") }
        };
        let line = |parts: Vec<String>| format!("| {} |", parts.join(" | "));
        let sep = format!("+{}+", widths.iter().map(|w| "-".repeat(w + 2)).collect::<Vec<_>>().join("+"));
        let mut out = vec![sep.clone()];
        out.push(line(self.names.iter().enumerate().map(|(j, n)| pad(n, widths[j], false)).collect()));
        out.push(sep.clone());
        for r in &cells {
            out.push(line(r.iter().enumerate().map(|(j, s)| pad(s, widths[j], right[j])).collect()));
        }
        out.push(sep);
        let more = if shown < self.rows { format!(" (showing first {shown})") } else { String::new() };
        out.push(format!("{} row{}{more}", self.rows, if self.rows == 1 { "" } else { "s" }));
        out.join("\n")
    }
}

fn truncate(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() <= max { s } else { format!("{}…", s.chars().take(max - 1).collect::<String>()) }
}

impl fmt::Display for ResultSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format_table(usize::MAX))
    }
}

#[derive(Debug, Clone)]
pub enum Output {
    Rows(ResultSet),
    /// DDL / DML / session statements.
    Done { message: String, affected: usize },
}

impl fmt::Display for Output {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Output::Rows(r) => write!(f, "{r}"),
            Output::Done { message, .. } => f.write_str(message),
        }
    }
}

