// wyvern-shell/src/commands.rs
use crate::app::LineKind;

#[derive(Debug)]
pub enum ShellCommand {
    ClearResults,
    ClearInput,
    ClearAll,
    Theme(Option<String>),
    Themes,
    Transparent(Option<bool>),
    Help(HelpTopic),
    Splash,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpTopic { Shell, Sql, All }

pub fn parse(line: &str) -> Option<ShellCommand> {
    let lower = line.trim().to_lowercase();
    let mut parts = lower.split_whitespace();
    let cmd = parts.next()?;
    let arg = parts.next();

    match (cmd, arg) {
        ("clear" | "cls", None | Some("results")) => Some(ShellCommand::ClearResults),
        ("clear" | "cls", Some("input" | "history")) => Some(ShellCommand::ClearInput),
        ("clear" | "cls", Some("all")) => Some(ShellCommand::ClearAll),
        ("theme", a) => Some(ShellCommand::Theme(a.map(String::from))),
        ("themes", _) => Some(ShellCommand::Themes),
        ("transparent" | "transparency", None | Some("toggle")) => Some(ShellCommand::Transparent(None)),
        ("transparent" | "transparency", Some("on" | "true" | "yes")) => Some(ShellCommand::Transparent(Some(true))),
        ("transparent" | "transparency", Some("off" | "false" | "no")) => Some(ShellCommand::Transparent(Some(false))),
        ("help" | "?", None) => Some(ShellCommand::Help(HelpTopic::All)),
        ("help" | "?", Some("shell")) => Some(ShellCommand::Help(HelpTopic::Shell)),
        ("help" | "?", Some("sql")) => Some(ShellCommand::Help(HelpTopic::Sql)),
        ("help" | "?", Some(_)) => Some(ShellCommand::Help(HelpTopic::All)),
        ("splash", _) => Some(ShellCommand::Splash),
        ("exit" | "quit" | ":q", _) => Some(ShellCommand::Quit),
        _ => None,
    }
}

pub fn shell_help_lines() -> Vec<(LineKind, String)> {
    use LineKind::*;
    vec![
        (Header, "Shell commands".into()),
        (Info, "  clear [results|input|all]   clear the display".into()),
        (Info, "  theme [name]                show / switch theme".into()),
        (Info, "  themes                      list themes".into()),
        (Info, "  transparent [on|off]        toggle transparent background".into()),
        (Info, "  splash                      show the burning wyvern".into()),
        (Info, "  help shell | help sql       this list / SQL reference".into()),
        (Info, "  exit | quit                 leave Wyvern".into()),
        (Header, "Keys".into()),
        (Info, "  Enter run   Up/Down history   Tab / Shift+Tab focus".into()),
        (Info, "  PgUp/PgDn scroll   Home/End jump   mouse wheel scrolls".into()),
        (Info, "  Ctrl+L clear results   Ctrl+K clear input   Ctrl+U clear line".into()),
        (Info, "  Ctrl+T next theme   Ctrl+B transparency   Ctrl+Up/Down input log".into()),
        (Info, "  Esc focus input   Ctrl+C / Ctrl+D quit".into()),
    ]
}

pub fn sql_help_lines() -> Vec<(LineKind, String)> {
    use LineKind::*;
    vec![
        (Header, "DataQL · databases".into()),
        (Info, "  CREATE DATABASE [IF NOT EXISTS] name".into()),
        (Info, "  USE [DATABASE] name".into()),
        (Info, "  DROP DATABASE [IF EXISTS] name".into()),
        (Header, "DataQL · tables".into()),
        (Info, "  CREATE [OR REPLACE] [TEMP|IN MEMORY] TABLE [IF NOT EXISTS] t (col type, ...)".into()),
        (Info, "  CREATE TABLE t FROM 'file.csv' [WITH HEADER] [DELIMITER ';']".into()),
        (Info, "  CREATE TABLE t AS SELECT ...".into()),
        (Info, "  DROP TABLE [IF EXISTS] a, b".into()),
        (Info, "  ALTER TABLE t ADD [COLUMN] c TYPE, DROP COLUMN c, RENAME TO n".into()),
        (Header, "DataQL · data".into()),
        (Info, "  INSERT INTO t [(a,b)] VALUES (...), (...)  |  INSERT INTO t SELECT ...".into()),
        (Info, "  UPDATE t SET a = e [, b = e] [WHERE p]".into()),
        (Info, "  DELETE FROM t [WHERE p]".into()),
        (Info, "  LOAD 'file.csv' INTO t [WITH HEADER] [DELIMITER ';']".into()),
        (Header, "DataQL · queries".into()),
        (Info, "  SELECT [DISTINCT] items FROM t [WHERE p] [GROUP BY ...] [HAVING p]".into()),
        (Info, "         [ORDER BY ...] [LIMIT n] [OFFSET n]".into()),
        (Info, "  FROM t [WHERE p] ... SELECT items           -- FROM-first form".into()),
        (Info, "  SELECT * EXCLUDE (col1, col2)".into()),
        (Info, "  Items: *, expr [AS alias], aggregates sum/count/avg/min/max".into()),
        (Info, "  Joins: [INNER|LEFT|RIGHT|FULL|CROSS] JOIN t ON ... | USING (...)".into()),
        (Info, "  Windows: func(...) OVER (PARTITION BY ... ORDER BY ...)".into()),
        (Header, "DataQL · introspection".into()),
        (Info, "  SHOW DATABASES | SHOW TABLES".into()),
        (Info, "  DESCRIBE t".into()),
        (Info, "  SUMMARIZE t | SUMMARIZE (SELECT ...)".into()),
        (Header, "Types".into()),
        (Info, "  bool  int  float  decimal(n,m)  text  date  datetime  uuid".into()),
        (Info, "Statements are separated by `;`. Strings use 'single quotes'.".into()),
    ]
}
