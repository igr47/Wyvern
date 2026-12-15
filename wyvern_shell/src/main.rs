//! Wyvern - terminal UI shell (ratatui).
//!
//! Module map:
//!   app.rs      - application state, key/mouse handling, shell commands
//!   backend.rs  - MOCK backend (swap for your real query engine later)
//!   commands.rs - hardcoded shell commands (clear, theme, help, ...)
//!   theme.rs    - the seven elemental themes + transparency
//!   art.rs      - ASCII art (title, header wyvern, burning splash wyvern)
//!   ui.rs       - all drawing code

mod app;
mod art;
mod backend;
mod commands;
mod theme;
mod ui;

use std::{
    io::{self, BufWriter, Read, Write},
    time::{Duration, Instant},
};

use wyvern_engine::{Engine, Output, ResultSet, SharedEngine};

use ratatui::{
    crossterm::{
        event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyEventKind},
        execute,
    },
    DefaultTerminal,
};

use app::App;

#[derive(Clone, Copy)]
enum Format { Table, Csv }

const USAGE: &str = "wyvern                      interactive shell
wyvern script.sql           run a script   ('-' reads stdin)
wyvern -c \"SELECT 1\"        run inline SQL
options: -d, --data DIR   data folder (default $WYVERN_DATA or ./data)
         --csv            print result sets as CSV
         --no-wait        don't wait for PLOT REALTIME windows
Result sets go to stdout; status messages and errors go to stderr.";

fn die(msg: &str) -> ! { eprintln!("wyvern: {msg}\n\n{USAGE}"); std::process::exit(2) }

fn main() -> io::Result<()> {
    unsafe { std::env::set_var("RUST_MIN_STACK", "8388608") };
    #[cfg(feature = "realtime")]
    if wyvern_plot::maybe_run_viewer() { return Ok(()); }

    let mut data = std::env::var("WYVERN_DATA").unwrap_or_else(|_| "./data".into());
    let (mut fmt, mut wait) = (Format::Table, true);
    let (mut inline, mut file) = (None::<String>, None::<String>);

    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "-h" | "--help" => { println!("{USAGE}"); return Ok(()); }
            "-V" | "--version" => { println!("wyvern {}", env!("CARGO_PKG_VERSION")); return Ok(()); }
            "-d" | "--data" => data = args.next().unwrap_or_else(|| die("--data needs a path")),
            "-c" => inline = Some(args.next().unwrap_or_else(|| die("-c needs SQL"))),
            "--csv" => fmt = Format::Csv,
            "--no-wait" => wait = false,
            s if s.starts_with('-') && s != "-" => die(&format!("unknown option {s}")),
            _ => file = Some(a),
        }
    }

    let sql = match (inline, file) {
        (Some(s), _) => s,
        (None, Some(f)) if f == "-" => { let mut s = String::new(); io::stdin().read_to_string(&mut s)?; s }
        (None, Some(f)) => std::fs::read_to_string(&f)
            .unwrap_or_else(|e| die(&format!("cannot read {f}: {e}"))),
        (None, None) => {
            // the TUI reads its folder from WYVERN_DATA (see note below)
            unsafe { std::env::set_var("WYVERN_DATA", &data) }; // single-threaded here
            return run_tui();
        }
    };
    std::process::exit(run_script(&data, &sql, fmt, wait));
}

fn run_script(data: &str, sql: &str, fmt: Format, wait: bool) -> i32 {
    let engine = match Engine::open(data) {
        Ok(e) => SharedEngine::new(e),
        Err(e) => { eprintln!("error: {e}"); return 1; }
    };
    let code = {
        let mut out = BufWriter::new(io::stdout().lock());
        let r = engine.execute_with(sql, |o| print_output(&mut out, &o, fmt));
        let _ = out.flush();
        match r { Ok(()) => 0, Err(e) => { eprintln!("error: {e}"); 1 } }
    };
    if wait { engine.wait_plots(); }
    code
}

fn print_output(out: &mut impl Write, o: &Output, fmt: Format) {
    match (o, fmt) {
        (Output::Rows(rs), Format::Table) => { let _ = writeln!(out, "{rs}"); }
        (Output::Rows(rs), Format::Csv)   => print_csv(out, rs),
        (Output::Done { message, .. }, _) => { let _ = out.flush(); eprintln!("{message}"); }
    }
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) { format!("\"{}\"", s.replace('"', "\"\"")) } else { s.into() }
}
fn print_csv(out: &mut impl Write, rs: &ResultSet) {
    let _ = writeln!(out, "{}", rs.names.iter().map(|n| csv_field(n)).collect::<Vec<_>>().join(","));
    for row in rs.iter_rows() {
        let _ = writeln!(out, "{}", row.iter().map(|v| csv_field(&v.to_string())).collect::<Vec<_>>().join(","));
    }
}

fn run_tui() -> io::Result<()> {
    let mut terminal = ratatui::init();
    execute!(io::stdout(), EnableMouseCapture)?;
    let result = run(&mut terminal);
    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

/*fn main() -> io::Result<()> {
    if wyvern_plot::maybe_run_viewer() {
        return Ok(());
    }

    let mut terminal = ratatui::init();
    execute!(io::stdout(), EnableMouseCapture)?;

    let result = run(&mut terminal);

    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}*/

fn run(terminal: &mut DefaultTerminal) -> io::Result<()> {
    let mut app = App::new();
    let tick_rate = Duration::from_millis(80); // animation speed
    let mut last_tick = Instant::now();

    while !app.should_quit {
        terminal.draw(|f| ui::draw(f, &mut app))?;

        // Wait for input, but wake up often so streamed results and the
        // fire animation stay smooth.
        if event::poll(Duration::from_millis(30))? {
            loop {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => app.on_key(key),
                    Event::Mouse(m) => app.on_mouse(m),
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        // Pull any results the backend has produced since the last frame.
        app.poll_backend();

        if last_tick.elapsed() >= tick_rate {
            app.tick = app.tick.wrapping_add(1);
            last_tick = Instant::now();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    /// Renders one frame headlessly: `cargo test -- --nocapture` prints it.
    #[test]
    fn renders_splash_and_results() {
        for (w, h) in [(130u16, 40u16), (70, 20)] {
            let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut app = App::new();
            app.tick = 5;
            term.draw(|f| ui::draw(f, &mut app)).unwrap();
            for c in "select * from dragons limit 3".chars() {
                app.on_key(ratatui::crossterm::event::KeyEvent::from(
                    ratatui::crossterm::event::KeyCode::Char(c),
                ));
            }
            app.on_key(ratatui::crossterm::event::KeyCode::Enter.into());
            std::thread::sleep(std::time::Duration::from_millis(500));
            app.poll_backend();
            term.draw(|f| ui::draw(f, &mut app)).unwrap();
            println!("{}", term.backend());
        }
    }
}

