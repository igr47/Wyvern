use std::{process::id, sync::mpsc::{self, Receiver}};

use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind}, layout::{Position, Rect},
};

use crate::{
    backend::{Backend, BackendEvent},
    commands::{self, ShellCommand, HelpTopic},
    theme::{Theme, ThemeKind},
};

const MAX_RESULT_LINES: usize = 5000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    Input,
    Results,
    Tables,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LineKind {
    Info,
    Success,
    Error,
    Warn,
    Header,
    Row,
    Dim,
    Echo,
    Timing,
}

pub struct ResultLine {
    pub kind: LineKind,
    pub text: String,
}

pub struct DbEntry {
    pub name: String,
    pub tables: Vec<String>,
}

/// Panel rectangles from the last draw (used for mouse hit-testing).
#[derive(Default, Clone, Copy)]
pub struct Areas {
    pub tables: Rect,
    pub results: Rect,
    pub input: Rect,
}

pub struct App {
    // look & feel
    pub theme_kind: ThemeKind,
    pub transparent: bool,
    pub focus: Focus,
    pub tick: u64,
    pub should_quit: bool,
    pub areas: Areas,

    // input area
    pub input: Vec<char>,
    pub cursor: usize,
    pub history: Vec<String>,
    pub input_block_scroll: usize, // visual rows scrolled within the input block 
    /// Scroll of the input log, in lines up from the bottom (0 = follow).
    pub input_scroll: usize,
    hist_pos: Option<usize>,
    draft: String,

    // result area
    pub results: Vec<ResultLine>,
    /// Lines up from the bottom (0 = follow newest output).
    pub results_scroll: usize,
    pub show_splash: bool,

    // tables / databases panel
    pub catalog: Vec<DbEntry>,
    pub tables_scroll: usize,
    pub current_db: Option<String>,

    // backend
    backend: Backend,
    rx: Receiver<BackendEvent>,
    jobs: usize,

    /// When the current batch of jobs started (for elapsed display). 
    pub query_started: Option<std::time::Instant>,
}

impl App {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        let data_dir = std::env::var("WYVERN_DATA").unwrap_or_else(|_| "wyvern-data".into());
        let backend = Backend::new(tx, data_dir);

        let app = Self {
            theme_kind: ThemeKind::Fire,
            transparent: false,
            focus: Focus::Input,
            tick: 0,
            should_quit: false,
            areas: Areas::default(),
            input: Vec::new(),
            cursor: 0,
            history: Vec::new(),
            input_block_scroll: 0,
            input_scroll: 0,
            hist_pos: None,
            draft: String::new(),
            results: Vec::new(),
            results_scroll: 0,
            show_splash: true,
            catalog: vec![],
            tables_scroll: 0,
            current_db: Some("main".into()),
            backend,
            rx,
            jobs: 0,
            query_started: None,
        };
        app.backend.refresh_catalog(app.current_db.clone().unwrap_or_else(|| "main".into()));
        app
    }

    pub fn theme(&self) -> Theme {
        Theme::new(self.theme_kind, self.transparent)
    }

    pub fn is_running(&self) -> bool {
        self.jobs > 0
    }

    // ───────────────────────── results ─────────────────────────

    pub fn push(&mut self, kind: LineKind, text: impl Into<String>) {
        self.show_splash = false;
        self.results.push(ResultLine { kind, text: text.into() });
        // If the user scrolled up, keep their view steady while output grows.
        if self.results_scroll > 0 {
            self.results_scroll += 1;
        }
        if self.results.len() > MAX_RESULT_LINES {
            let extra = self.results.len() - MAX_RESULT_LINES;
            self.results.drain(..extra);
        }
    }

    /// True if Enter should submit rather than insert a newline.
    fn should_submit_on_enter(&self) -> bool {
        // Shell commands are always single-line.
        let line = self.input.iter().collect::<String>();
        if !line.contains('\n') && commands::parse(&line).is_some() {
            return true;
        }
        // Otherwise: submit iff the buffer (ignoring trailing whitespace and
        // trailing line comments) ends with ';'.
        trailing_significant(&line).ends_with(';')
    }

    /// Drain everything the backend has produced since last frame.
    pub fn poll_backend(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            match ev {
                BackendEvent::Line(kind, text) => self.push(kind, text),
                BackendEvent::DatabaseCreated(name) => {
                    if !self.catalog.iter().any(|d| d.name == name) {
                        self.catalog.push(DbEntry { name, tables: vec![] });
                    }
                    self.catalog.sort_by(|a, b| a.name.cmp(&b.name));
                }
                BackendEvent::DatabaseDropped(name) => {
                    self.catalog.retain(|d| d.name != name);
                    if self.current_db.as_deref() == Some(&name) {
                        self.current_db = self.catalog.first().map(|d| d.name.clone());
                    }
                }
                BackendEvent::TableCreated { db, table } => {
                    if let Some(entry) = self.catalog.iter_mut().find(|d| d.name == db) {
                        if !entry.tables.contains(&table) {
                            entry.tables.push(table);
                        }
                    }
                }
                BackendEvent::TableDropped { db, table } => {
                    if let Some(entry) = self.catalog.iter_mut().find(|d| d.name == db) {
                        entry.tables.retain(|t| t != &table);
                    }
                }
                BackendEvent::DbSelected(name) => {
                    self.current_db = Some(name.clone());
                    self.backend.refresh_catalog(name);
                }
                BackendEvent::TableList { db, tables } => {
                    if let Some(entry) = self.catalog.iter_mut().find(|d| d.name == db) {
                        entry.tables = tables;
                    } else {
                        self.catalog.push(DbEntry { name: db, tables });
                        self.catalog.sort_by(|a, b| a.name.cmp(&b.name));
                    }
                }
                BackendEvent::DatabaseList(dbs) => {
                    let seen: Vec<String> = self.catalog.iter().map(|d| d.name.clone()).collect();
                    for db in dbs {
                        if !seen.contains(&db) {
                            self.catalog.push(DbEntry { name: db, tables: vec![] });
                        }
                    }
                    self.catalog.sort_by(|a, b| a.name.cmp(&b.name));
                }
                BackendEvent::Fatal(msg) => self.push(LineKind::Error, format!("fatal: {msg}")),
                BackendEvent::Finished => {
                    self.jobs = self.jobs.saturating_sub(1);
                    if self.jobs == 0 {
                        if let Some(start) = self.query_started.take() {
                            let dur = start.elapsed();
                            let ms = dur.as_secs_f64() * 1000.0;
                            let time_str = if ms < 1000.0 {
                                format!("⏱ query completed in {ms:.1} ms")
                            } else {
                                format!("⏱ query completed in {:.2} s", dur.as_secs_f64())
                            };
                            self.push(LineKind::Timing, time_str);
                        }
                    }
                }
            }
        }
    }

    // ───────────────────────── scrolling ─────────────────────────

    /// `up` > 0 moves toward older content; < 0 toward newer.
    fn scroll(&mut self, region: Focus, up: isize) {
        match region {
            Focus::Results => self.results_scroll = add_signed(self.results_scroll, up),
            Focus::Input => self.input_scroll = add_signed(self.input_scroll, up),
            // Tables list is top-anchored, so "up" means a smaller offset.
            Focus::Tables => self.tables_scroll = add_signed(self.tables_scroll, -up),
        }
        // Over-scrolling is clamped at draw time.
    }

    fn page(&self) -> isize {
        (self.areas.results.height.saturating_sub(3) as isize).max(1)
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        let pos = Position::new(m.column, m.row);
        let region = if self.areas.results.contains(pos) {
            Focus::Results
        } else if self.areas.tables.contains(pos) {
            Focus::Tables
        } else if self.areas.input.contains(pos) {
            Focus::Input
        } else {
            return;
        };
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => self.focus = region,
            MouseEventKind::ScrollUp => self.scroll(region, 3),
            MouseEventKind::ScrollDown => self.scroll(region, -3),
            _ => {}
        }
    }

    // ───────────────────────── keyboard ─────────────────────────

    pub fn on_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);

        match (key.code, ctrl) {
            (KeyCode::Char('c' | 'd'), true) => self.should_quit = true,
            (KeyCode::Char('l'), true) => self.run_shell(ShellCommand::ClearResults),
            (KeyCode::Char('k'), true) => self.run_shell(ShellCommand::ClearInput),
            (KeyCode::Char('t'), true) => {
                self.theme_kind = self.theme_kind.next();
            }
            (KeyCode::Char('b'), true) => self.transparent = !self.transparent,
            (KeyCode::Tab, _) => {
                self.focus = match self.focus {
                    Focus::Input => Focus::Results,
                    Focus::Results => Focus::Tables,
                    Focus::Tables => Focus::Input,
                }
            }
            (KeyCode::BackTab, _) => {
                self.focus = match self.focus {
                    Focus::Input => Focus::Tables,
                    Focus::Tables => Focus::Results,
                    Focus::Results => Focus::Input,
                }
            }
            (KeyCode::Esc, _) => self.focus = Focus::Input,
            (KeyCode::PageUp, _) => {
                let region = if self.focus == Focus::Input { Focus::Results } else { self.focus };
                self.scroll(region, self.page());
            }
            (KeyCode::PageDown, _) => {
                let region = if self.focus == Focus::Input { Focus::Results } else { self.focus };
                self.scroll(region, -self.page());
            }
            _ => match self.focus {
                Focus::Input => self.on_key_input(key, ctrl),
                other => self.on_key_scroll(other, key),
            },
        }
    }

    fn on_key_scroll(&mut self, region: Focus, key: KeyEvent) {
        let up = match key.code {
            KeyCode::Up | KeyCode::Char('k') => 1,
            KeyCode::Down | KeyCode::Char('j') => -1,
            KeyCode::Home => 1_000_000,
            KeyCode::End => -1_000_000,
            _ => return,
        };
        self.scroll(region, up);
    }

    fn on_key_input(&mut self, key: KeyEvent, ctrl: bool) {
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        let alt   = key.modifiers.contains(KeyModifiers::ALT);

        match (key.code, ctrl, shift, alt) {
            // --- Enter family ---------------------------------------------------
            (KeyCode::Enter, false, false, false) if !self.should_submit_on_enter() => {
                self.insert_char('\n');           // newline instead of submit
            }
            (KeyCode::Enter, false, _, true) |        // Alt+Enter  → newline
            (KeyCode::Enter, false, true, false) => { // Shift+Enter → newline
                self.insert_char('\n');
            }
            (KeyCode::Enter, true, _, _) => self.submit(),  // Ctrl+Enter → force submit
            (KeyCode::Enter, _, _, _) => self.submit(),     // plain Enter (submit case)

            // --- editing (mostly unchanged) -------------------------------------
            (KeyCode::Char('u'), true, _, _) => { self.input.clear(); self.cursor = 0; }
            (KeyCode::Char('a'), true, _, _) | (KeyCode::Home, _, _, _) => self.cursor = 0,
            (KeyCode::Char('e'), true, _, _) | (KeyCode::End, _, _, _)  => self.cursor = self.input.len(),
            (KeyCode::Up,   true, _, _) => self.scroll(Focus::Input, 1),
            (KeyCode::Down, true, _, _) => self.scroll(Focus::Input, -1),
            (KeyCode::Up,   false, _, _) => self.history_prev(),
            (KeyCode::Down, false, _, _) => self.history_next(),
            (KeyCode::Left,  _, _, _) => self.cursor = self.cursor.saturating_sub(1),
            (KeyCode::Right, _, _, _) => self.cursor = (self.cursor + 1).min(self.input.len()),
            (KeyCode::Backspace, _, _, _) => {
                if self.cursor > 0 { self.cursor -= 1; self.input.remove(self.cursor); self.edited(); }
            }
            (KeyCode::Delete, _, _, _) => {
                if self.cursor < self.input.len() { self.input.remove(self.cursor); self.edited(); }
            }
            (KeyCode::Char(c), false, _, _) => self.insert_char(c),
            _ => {}
        }
    }

    fn insert_char(&mut self, c: char) {
        self.input.insert(self.cursor, c);
        self.cursor += 1;
        self.edited();
    }

    fn edited(&mut self) {
        self.hist_pos = None;
        self.input_scroll = 0;
    }

    // ───────────────────────── input history ─────────────────────────

    fn input_string(&self) -> String {
        self.input.iter().collect()
    }

    fn set_input(&mut self, s: &str) {
        self.input = s.chars().collect();
        self.cursor = self.input.len();
    }

    fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let pos = match self.hist_pos {
            None => {
                self.draft = self.input_string();
                self.history.len() - 1
            }
            Some(0) => 0,
            Some(i) => i - 1,
        };
        self.hist_pos = Some(pos);
        let s = self.history[pos].clone();
        self.set_input(&s);
    }

    fn history_next(&mut self) {
        match self.hist_pos {
            None => {}
            Some(i) if i + 1 < self.history.len() => {
                self.hist_pos = Some(i + 1);
                let s = self.history[i + 1].clone();
                self.set_input(&s);
            }
            Some(_) => {
                self.hist_pos = None;
                let d = std::mem::take(&mut self.draft);
                self.set_input(&d);
            }
        }
    }

    // ───────────────────────── submit / execute ─────────────────────────
    fn submit(&mut self) {
        let line = self.input_string().trim().to_string();
        self.input.clear();
        self.cursor = 0;
        self.input_block_scroll = 0;
        self.hist_pos = None;
        self.draft.clear();
        self.input_scroll = 0;
        if line.is_empty() {
            return;
        }
        self.history.push(line.clone());
        self.push(LineKind::Echo, format!("❯ {line}"));

        match commands::parse(&line) {
            Some(cmd) => self.run_shell(cmd),
            None => {
                self.jobs += 1;
                if self.jobs == 1 {
                    self.query_started = Some(std::time::Instant::now());
                }
                self.backend.execute(line, self.current_db.clone());
            }
        }
    }

    pub fn run_shell(&mut self, cmd: ShellCommand) {
        match cmd {
            ShellCommand::ClearResults => {
                self.results.clear();
                self.results_scroll = 0;
                self.show_splash = false;
            }
            ShellCommand::ClearInput => {
                self.history.clear();
                self.hist_pos = None;
                self.input_scroll = 0;
            }
            ShellCommand::ClearAll => {
                self.run_shell(ShellCommand::ClearResults);
                self.run_shell(ShellCommand::ClearInput);
            }
            ShellCommand::Theme(None) => {
                self.push(
                    LineKind::Info,
                    format!("current theme: {} ({})", self.theme_kind.name(), self.theme_kind.epithet()),
                );
                self.push(LineKind::Dim, "usage: theme <fire|frost|earth|water|wind|darkness|light>");
            }
            ShellCommand::Theme(Some(name)) => match ThemeKind::parse(&name) {
                Some(k) => {
                    self.theme_kind = k;
                    self.push(LineKind::Success, format!("✔ theme set to {} ({})", k.name(), k.epithet()));
                }
                None => self.push(LineKind::Error, format!("✘ unknown theme `{name}` - try `themes`")),
            },
            ShellCommand::Themes => {
                self.push(LineKind::Header, "Available themes");
                for k in ThemeKind::ALL {
                    let mark = if k == self.theme_kind { "●" } else { "○" };
                    self.push(LineKind::Info, format!("  {mark} {:<9} {}", k.name(), k.epithet()));
                }
            }
            ShellCommand::Transparent(v) => {
                self.transparent = v.unwrap_or(!self.transparent);
                let state = if self.transparent { "transparent" } else { "solid" };
                self.push(LineKind::Success, format!("✔ background is now {state}"));
            }
            ShellCommand::Help(topic) => {
                match topic {
                    HelpTopic::Shell => for (k, t) in commands::shell_help_lines() { self.push(k, t); },
                    HelpTopic::Sql   => for (k, t) in commands::sql_help_lines()   { self.push(k, t); },
                    HelpTopic::All => {
                        for (k, t) in commands::shell_help_lines() { self.push(k, t); }
                        self.push(LineKind::Dim, "");
                        for (k, t) in commands::sql_help_lines() { self.push(k, t); }
                    }
                }
            }
            ShellCommand::Splash => {
                self.results.clear();
                self.results_scroll = 0;
                self.show_splash = true;
            }
            ShellCommand::Quit => self.should_quit = true,
        }
    }
}

fn add_signed(v: usize, d: isize) -> usize {
    if d >= 0 {
        v.saturating_add(d as usize)
    } else {
        v.saturating_sub(d.unsigned_abs())
    }
}

/// Returns the buffer with trailing whitespace stripped, and any trailing
/// `-- ...` line comments removed (repeatedly).
fn trailing_significant(s: &str) -> String {
    let mut t = s.trim_end();
    loop {
        let trimmed = t.trim_end();
        // Find the last '\n' so we only consider the final logical line.
        let last_line_start = trimmed.rfind('\n').map_or(0, |i| i + 1);
        let last_line = &trimmed[last_line_start..];
        if let Some(pos) = last_line.find("--") {
            t = trimmed[..last_line_start + pos].trim_end();
            continue;
        }
        return trimmed.to_string();
    }
}



