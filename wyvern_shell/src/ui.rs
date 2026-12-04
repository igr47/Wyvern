use ratatui::{
    layout::{Constraint, Layout, Margin, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::{
    app::{App, Areas, Focus, LineKind},
    art,
    theme::Theme,
};

const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

pub fn draw(f: &mut Frame, app: &mut App) {
    let t = app.theme();
    let area = f.area();

    // Paint the whole screen first (Color::Reset bg => terminal transparency).
    f.render_widget(Block::default().style(t.base()), area);

    let wide = area.width >= 100 && area.height >= 30;
    let header_h = if wide { 5 } else { 3 };

    let [header, body, input] = Layout::vertical([
        Constraint::Length(header_h),
        Constraint::Min(3),
        Constraint::Length(7),
    ])
    .areas(area);

    let tables_w = (area.width / 4).clamp(18, 32);
    let [tables, results] =
        Layout::horizontal([Constraint::Length(tables_w), Constraint::Min(10)]).areas(body);

    app.areas = Areas { tables, results, input };

    draw_header(f, header, app, &t, wide);
    draw_tables(f, tables, app, &t);
    draw_results(f, results, app, &t);
    draw_input(f, input, app, &t);
}

// ───────────────────────── helpers ─────────────────────────

fn panel<'a>(title: &str, focused: bool, t: &Theme) -> Block<'a> {
    let (style, kind) = if focused {
        (Style::new().fg(t.focus).add_modifier(Modifier::BOLD), BorderType::Double)
    } else {
        (Style::new().fg(t.border), BorderType::Rounded)
    };
    Block::bordered()
        .border_type(kind)
        .border_style(style)
        .title(Span::styled(
            format!(" {title} "),
            Style::new().fg(t.primary).add_modifier(Modifier::BOLD),
        ))
        .style(t.base())
}

fn kind_style(t: &Theme, kind: LineKind) -> Style {
    match kind {
        LineKind::Info => Style::new().fg(t.fg),
        LineKind::Row => Style::new().fg(t.primary),
        LineKind::Success => Style::new().fg(t.success),
        LineKind::Error => Style::new().fg(t.error).add_modifier(Modifier::BOLD),
        LineKind::Warn => Style::new().fg(t.warn),
        LineKind::Header => Style::new().fg(t.primary).add_modifier(Modifier::BOLD),
        LineKind::Dim => Style::new().fg(t.dim),
        LineKind::Echo => Style::new().fg(t.secondary).add_modifier(Modifier::BOLD),
        LineKind::Timing => Style::new().fg(t.dim).add_modifier(Modifier::ITALIC),
    }
}

/// Horizontal gradient across one line of text.
fn gradient_line(text: &str, t: &Theme) -> Line<'static> {
    let n = t.gradient.len();
    let w = text.chars().count().max(1);
    Line::from(
        text.chars()
            .enumerate()
            .map(|(i, ch)| {
                let idx = (i * n / w).min(n - 1);
                Span::styled(ch.to_string(), Style::new().fg(t.gradient[idx]).add_modifier(Modifier::BOLD))
            })
            .collect::<Vec<_>>(),
    )
}

/// Animated flame colour: hot on the left (the breath), flickering over time.
fn flame_color(t: &Theme, row: usize, col: usize, width: usize, tick: u64) -> ratatui::style::Color {
    let n = t.gradient.len();
    let heat = (n - 1) - col * (n - 1) / width.max(1);
    let h = (col as u64).wrapping_mul(73_856_093)
        ^ (row as u64).wrapping_mul(19_349_663)
        ^ (tick / 2).wrapping_mul(83_492_791);
    let flicker = ((h >> 4) % 3) as isize - 1; // -1, 0, +1
    let wave = ((tick as usize / 3 + row + col / 6) % 3) as isize - 1;
    t.gradient[(heat as isize + flicker + wave).clamp(0, n as isize - 1) as usize]
}

fn status_span(app: &App, t: &Theme) -> Span<'static> {
    if app.is_running() {
        let ch = SPINNER[(app.tick as usize) % SPINNER.len()];
        Span::styled(format!("{ch} running"), Style::new().fg(t.warn))
    } else {
        Span::styled("● idle", Style::new().fg(t.success))
    }
}

// ───────────────────────── header ─────────────────────────

fn info_lines_2(app: &App, t: &Theme) -> Vec<Line<'static>> {
    let label = |s: &str| Span::styled(format!(" {s:<11}"), Style::new().fg(t.dim));
    let val = |s: String| Span::styled(s, Style::new().fg(t.fg));
    let tables: usize = app.catalog.iter().map(|d| d.tables.len()).sum();

    vec![
        Line::from(vec![label("Database"), val(app.current_db.clone().unwrap_or_else(|| "—".into()))]),
        Line::from(vec![
            label("Catalog"),
            val(format!("{} db · {} tables/models", app.catalog.len(), tables)),
        ]),
        Line::from(vec![
            label("Background"),
            val(if app.transparent { "transparent".into() } else { "solid".into() }),
        ]),
    ]
}

fn info_lines(app: &App, t: &Theme) -> Vec<Line<'static>> {
    let label = |s: &str| Span::styled(format!(" {s:<11}"), Style::new().fg(t.dim));
    let val = |s: String| Span::styled(s, Style::new().fg(t.fg));
    vec![
        Line::from(vec![
            label("Theme"),
            Span::styled(
                format!("{} · {}", app.theme_kind.name(), app.theme_kind.epithet()),
                Style::new().fg(t.accent).add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![label("Version"), val(format!("v{}", env!("CARGO_PKG_VERSION")))]),
        Line::from(vec![label("Status"), status_span(app, t)]),
    ]
}

fn draw_header(f: &mut Frame, area: Rect, app: &App, t: &Theme, wide: bool) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(t.border))
        .style(t.base());
    let inner = block.inner(area);
    f.render_widget(block, area);

    if wide {
        let [title_a, art_a, info_a, info_b] = Layout::horizontal([
            Constraint::Length(35),
            Constraint::Length(22),
            Constraint::Length(40),
            Constraint::Min(10),
        ])
        .areas(inner);

        //let title: Vec<Line> = art::TITLE.lines().take(inner.height as usize).map(|l| gradient_line(l, t)).collect();
        let title: Vec<Line> = art::TITLE
            .lines()
            .take(inner.height as usize)      // <-- clip to available rows
            .map(|l| gradient_line(l, t))
            .collect();
        f.render_widget(Paragraph::new(title), title_a);

        // vertical "span line" separators
        let sep = Block::default().borders(Borders::LEFT).border_style(Style::new().fg(t.border));
        let art_inner = sep.inner(art_a);
        f.render_widget(sep.clone(), art_a);
        let art_lines: Vec<Line> = art::HEADER_ART
            .lines()
            .enumerate()
            .map(|(i, l)| Line::styled(l.to_string(), Style::new().fg(t.gradient[(i + 1).min(5)])))
            .collect();
        f.render_widget(Paragraph::new(art_lines), art_inner);

        let info_inner = sep.inner(info_a);
        let info_inner_2 = sep.inner(info_b);
        f.render_widget(sep.clone(), info_a);
        f.render_widget(sep.clone(), info_b);
        f.render_widget(Paragraph::new(info_lines(app, t)), info_inner);
        f.render_widget(Paragraph::new(info_lines_2(app, t)), info_inner_2);
    } else {
        let bar = || Span::styled(" │ ", Style::new().fg(t.border));
        let line = Line::from(vec![
            Span::styled(" WYVERN ", Style::new().fg(t.primary).add_modifier(Modifier::BOLD)),
            bar(),
            Span::styled(app.theme_kind.name().to_string(), Style::new().fg(t.accent)),
            bar(),
            Span::styled(format!("v{}", env!("CARGO_PKG_VERSION")), Style::new().fg(t.fg)),
            bar(),
            Span::styled(
                format!("db: {}", app.current_db.clone().unwrap_or_else(|| "—".into())),
                Style::new().fg(t.fg),
            ),
            bar(),
            status_span(app, t),
        ]);
        f.render_widget(Paragraph::new(line), inner);
    }
}

// ───────────────────────── tables panel ─────────────────────────

fn draw_tables(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let mut lines: Vec<Line> = Vec::new();
    for db in &app.catalog {
        let current = app.current_db.as_deref() == Some(db.name.as_str());
        let marker = if current { "●" } else { "○" };
        lines.push(Line::from(Span::styled(
            format!("{marker} {}", db.name),
            Style::new()
                .fg(if current { t.accent } else { t.primary })
                .add_modifier(Modifier::BOLD),
        )));
        let n = db.tables.len();
        for (i, table) in db.tables.iter().enumerate() {
            let branch = if i + 1 == n { "└─" } else { "├─" };
            lines.push(Line::from(vec![
                Span::styled(format!("  {branch} "), Style::new().fg(t.dim)),
                Span::styled(table.clone(), Style::new().fg(t.fg)),
            ]));
        }
        if n == 0 {
            lines.push(Line::styled("  (empty)", Style::new().fg(t.dim)));
        }
    }

    let h = area.height.saturating_sub(2) as usize;
    let max = lines.len().saturating_sub(h);
    app.tables_scroll = app.tables_scroll.min(max);

    let block = panel("Databases & Tables", app.focus == Focus::Tables, t);
    f.render_widget(
        Paragraph::new(lines).block(block).scroll((app.tables_scroll as u16, 0)),
        area,
    );
}

// ───────────────────────── results panel ─────────────────────────

fn draw_results(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let focused = app.focus == Focus::Results;
    let h = area.height.saturating_sub(2) as usize;
    let total = app.results.len();

    let max_off = total.saturating_sub(h);
    app.results_scroll = app.results_scroll.min(max_off);
    let end = total - app.results_scroll;
    let start = end.saturating_sub(h);

    let title = if app.is_running() {
        format!("Result Display {} streaming", SPINNER[(app.tick as usize) % SPINNER.len()])
    } else {
        "Result Display".to_string()
    };
    let mut block = panel(&title, focused, t);
    if !app.show_splash && total > 0 {
        let hint = if app.results_scroll > 0 {
            format!(" ↑ scrolled · {end}/{total} · End = follow ")
        } else {
            format!(" {total} lines ")
        };
        block = block.title_bottom(Line::styled(hint, Style::new().fg(t.dim)).right_aligned());
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    if app.show_splash {
        draw_splash(f, inner, app, t);
        return;
    }

    let lines: Vec<Line> = app.results[start..end]
        .iter()
        .map(|l| Line::styled(l.text.clone(), kind_style(t, l.kind)))
        .collect();
    f.render_widget(Paragraph::new(lines), inner);

    if total > h {
        let mut state = ScrollbarState::new(total).viewport_content_length(h).position(start);
        f.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight)
                .begin_symbol(None)
                .end_symbol(None)
                .thumb_style(Style::new().fg(t.primary))
                .track_style(Style::new().fg(t.border)),
            area.inner(Margin { vertical: 1, horizontal: 0 }),
            &mut state,
        );
    }
}

fn draw_splash(f: &mut Frame, inner: Rect, app: &App, t: &Theme) {
    let art_lines: Vec<&str> = art::WYVERN_FIRE.lines().collect();
    let art_w = art_lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
    let w = inner.width as usize;
    let pad_x = w.saturating_sub(art_w) / 2;
    let content_h = art_lines.len() + 4;
    let pad_y = (inner.height as usize).saturating_sub(content_h) / 2;

    let mut lines: Vec<Line> = vec![Line::raw(""); pad_y];

    for (row, l) in art_lines.iter().enumerate() {
        let mut spans = vec![Span::raw(" ".repeat(pad_x))];
        for (col, ch) in l.chars().enumerate() {
            if ch == ' ' {
                spans.push(Span::raw(" "));
            } else {
                spans.push(Span::styled(
                    ch.to_string(),
                    Style::new().fg(flame_color(t, row, col, art_w, app.tick)),
                ));
            }
        }
        lines.push(Line::from(spans));
    }

    let center = |s: &str, style: Style| {
        let pad = w.saturating_sub(s.chars().count()) / 2;
        Line::from(Span::styled(format!("{}{}", " ".repeat(pad), s), style))
    };
    lines.push(Line::raw(""));
    lines.push(center(
        "W  Y  V  E  R  N",
        Style::new().fg(t.primary).add_modifier(Modifier::BOLD),
    ));
    lines.push(center(
        &format!("custom query language shell · v{}", env!("CARGO_PKG_VERSION")),
        Style::new().fg(t.dim),
    ));
    lines.push(center(
        "type `help shell` or `help sql` to begin · try `select * from table_name`",
        Style::new().fg(t.fg),
    ));

    f.render_widget(Paragraph::new(lines), inner);
}

// ───────────────────────── input panel ─────────────────────────

fn draw_input(f: &mut Frame, area: Rect, app: &mut App, t: &Theme) {
    let focused = app.focus == Focus::Input;
    let hints = " Enter run/continue · Shift+Enter newline · Ctrl+Enter run · ↑↓ history · Tab focus · Ctrl+T theme ";
    let block = panel("Input", focused, t)
        .title_bottom(Line::styled(hints, Style::new().fg(t.dim)));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 || inner.width < 4 { return; }

    // Split inner into: history log (top, at most 1/3 of height, min 0) + input block (rest, min 1).
    let input_h = (inner.height as usize).max(1);
    let history_h = 0;
    let input_rows = input_h - history_h;

    // --- input block ---------------------------------------------------------
    let input_rect = Rect {
        x: inner.x,
        y: inner.y + history_h as u16,
        width: inner.width,
        height: input_rows as u16,
    };

    // Flatten input into visual lines. Each logical line may wrap horizontally;
    // we keep it one visual row per logical line and scroll horizontally.
    let logical_lines: Vec<&[char]> = split_on_newline(&app.input);

    // The cursor's logical line index and column.
    let (cursor_line, cursor_col) = cursor_position(&app.input, app.cursor);
    let prompt = format!("{} ❯ ", app.current_db.as_deref().unwrap_or("wyvern"));
    let prompt_w = prompt.chars().count();
    let avail = (input_rect.width as usize).saturating_sub(prompt_w).max(1);

    // Per-line horizontal window: only the cursor line scrolls; other lines show from start.
    let firsts: Vec<usize> = (0..logical_lines.len())
        .map(|i| {
            if i == cursor_line && cursor_col >= avail { cursor_col - avail + 1 } else { 0 }
        })
        .collect();

    // Vertical scroll so the cursor line is visible.
    let needed = logical_lines.len();
    if cursor_line < app.input_block_scroll {
        app.input_block_scroll = cursor_line;
    } else if cursor_line >= app.input_block_scroll + input_rows {
        app.input_block_scroll = cursor_line + 1 - input_rows;
    }
    app.input_block_scroll = app.input_block_scroll.min(needed.saturating_sub(input_rows));

    // Render visible logical lines.
    let mut lines = Vec::with_capacity(input_rows);
    for i in app.input_block_scroll .. (app.input_block_scroll + input_rows).min(needed) {
        let chars = logical_lines[i];
        let first = firsts[i];
        let line_str: String = chars[first..chars.len().min(first + avail)].iter().collect();
        let prefix = if i == 0 {
            Span::styled(prompt.clone(), Style::new().fg(t.primary).add_modifier(Modifier::BOLD))
        } else {
            Span::styled(" ".repeat(prompt_w), Style::new().fg(t.primary))
        };
        let mut spans = vec![prefix, Span::styled(line_str, Style::new().fg(t.fg))];
        // Right-edge marker if the line continues.
        if chars.len() > first + avail {
            spans.push(Span::styled("…", Style::new().fg(t.warn)));
        }
        lines.push(Line::from(spans));
    }
    f.render_widget(Paragraph::new(lines), input_rect);

    // Cursor.
    if focused {
        let row_in_block = cursor_line.saturating_sub(app.input_block_scroll);
        let cx = input_rect.x
            + (prompt_w + cursor_col - firsts[cursor_line]).min(input_rect.width as usize - 1) as u16;
        let cy = input_rect.y + row_in_block as u16;
        f.set_cursor_position((cx, cy));
    }
}

fn split_on_newline(buf: &[char]) -> Vec<&[char]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, &c) in buf.iter().enumerate() {
        if c == '\n' {
            out.push(&buf[start..i]);
            start = i + 1;
        }
    }
    out.push(&buf[start..]);
    out
}

fn cursor_position(buf: &[char], cursor: usize) -> (usize, usize) {
    let mut line = 0;
    let mut col = 0;
    for &c in &buf[..cursor.min(buf.len())] {
        if c == '\n' { line += 1; col = 0; } else { col += 1; }
    }
    (line, col)
}


