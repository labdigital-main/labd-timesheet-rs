//! Rendering.

use crate::app::{App, Balance, DayState, JiraTitle, Level, Mode, Picker};
use crate::review::{Review, Status};
use crate::hours::fmt_hm;
use crate::t;
use chrono::{Datelike, Duration};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, BorderType, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Table, TableState,
};
use unicode_width::UnicodeWidthStr;

const ACCENT: Color = Color::Cyan;
const OK: Color = Color::Green;
const WARN: Color = Color::Yellow;
const ERR: Color = Color::Red;
/// more booked than expected: close to green, but not the same
const OVER: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;
const LEAVE: Color = Color::Magenta;
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn draw(f: &mut Frame, app: &App, tick: usize) {
    let area = f.area();
    let [header, middle, input, footer] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(9), Constraint::Length(4), Constraint::Length(1)]).areas(area);
    // side panel: booked per project against the planning (F2), when there's room
    let left = if app.panel && area.width >= PANEL_MIN_WIDTH {
        let [left, panel] = Layout::horizontal([Constraint::Min(60), Constraint::Length(PANEL_WIDTH)]).areas(middle);
        draw_panel(f, app, panel);
        left
    } else {
        middle
    };
    let [week, entries] = Layout::vertical([Constraint::Length(5), Constraint::Min(4)]).areas(left);

    draw_header(f, app, header);
    draw_week(f, app, week, tick);
    draw_entries(f, app, entries, tick);
    draw_input(f, app, input, tick);
    draw_footer(f, app, footer, tick);
    if matches!(app.mode, Mode::Normal) {
        draw_dropdown(f, app, input);
    }

    match &app.mode {
        Mode::Picker(p) => draw_picker(f, p, area),
        Mode::ConfirmDelete(h) => {
            let r = centered(area, 56, 7);
            f.render_widget(Clear, r);
            let text = Text::from(vec![
                Line::from(vec![
                    Span::styled(fmt_hm(h.hours), Style::new().bold()),
                    Span::raw("  "),
                    Span::raw(h.project_name().to_string()),
                ]),
                Line::from(Span::styled(h.note.clone(), Style::new().fg(DIM))),
                Line::raw(""),
                Line::from(vec![
                    Span::styled(" y ", Style::new().fg(Color::Black).bg(ERR).bold()),
                    Span::raw(format!(" {}    ", t!("ui.delete"))),
                    Span::styled(" n ", Style::new().fg(Color::Black).bg(DIM).bold()),
                    Span::raw(format!(" {}", t!("ui.keep"))),
                ]),
            ]);
            f.render_widget(
                Paragraph::new(text).block(popup_block(&format!(" {} ", t!("ui.delete_entry_q")), ERR)).alignment(Alignment::Center),
                r,
            );
        }
        Mode::Help => draw_help(f, area),
        Mode::Review => {
            if let Some(rv) = &app.review {
                draw_review(f, rv, area);
            }
        }
        Mode::Ask(a) => {
            if let Some(rv) = &app.review {
                draw_review(f, rv, area);
            }
            let q = a.question();
            let r = centered(area, (q.width() as u16 + 8).clamp(40, 96), 6);
            f.render_widget(Clear, r);
            let text = Text::from(vec![
                Line::raw(q),
                Line::raw(""),
                Line::from(vec![
                    Span::styled(" y ", Style::new().fg(Color::Black).bg(OK).bold()),
                    Span::raw(format!(" {}    ", t!("ui.yes"))),
                    Span::styled(" n ", Style::new().fg(Color::Black).bg(DIM).bold()),
                    Span::raw(format!(" {}", t!("ui.no"))),
                ]),
            ]);
            f.render_widget(Paragraph::new(text).block(popup_block(&format!(" {} ", t!("ui.remember_q")), ACCENT)).alignment(Alignment::Center), r);
        }
        Mode::Language(sel) => draw_language(f, app, *sel, area),
        Mode::Hours { tag, input, error } => {
            let q = t!("hours.title", tag = tag);
            let r = centered(area, (q.width() as u16 + 8).clamp(44, 80), 8);
            f.render_widget(Clear, r);
            let title = format!(" {q} ");
            let block = popup_block(&title, ACCENT)
                .title_bottom(Line::from(Span::styled(format!(" {} ", t!("hours.keys")), Style::new().fg(DIM))).centered());
            let inner = block.inner(r);
            f.render_widget(block, r);
            let text = input.text();
            let lines = vec![
                Line::from(vec![Span::styled("❯ ", Style::new().fg(ACCENT)), Span::raw(text.clone())]),
                match error {
                    Some(e) => Line::from(Span::styled(format!("✗ {e}"), Style::new().fg(ERR))),
                    None => Line::from(Span::styled(t!("hours.hint"), Style::new().fg(DIM))),
                },
            ];
            f.render_widget(Paragraph::new(lines), inner);
            let before: String = text.chars().take(input.cursor()).collect();
            f.set_cursor_position(Position { x: inner.x + 2 + before.width() as u16, y: inner.y });
        }
        Mode::WorkWeek { input, error, from, flag } => {
            let q = t!("workweek.title");
            let r = centered(area, (q.width() as u16 + 8).clamp(50, 80), 11);
            f.render_widget(Clear, r);
            let title = format!(" {q} ");
            let block = popup_block(&title, ACCENT)
                .title_bottom(Line::from(Span::styled(format!(" {} ", t!("workweek.keys")), Style::new().fg(DIM))).centered());
            let inner = block.inner(r);
            f.render_widget(block, r);
            let text = input.text();
            let lines = vec![
                Line::from(vec![Span::styled("❯ ", Style::new().fg(ACCENT)), Span::raw(text.clone())]),
                match error {
                    Some(e) => Line::from(Span::styled(format!("✗ {e}"), Style::new().fg(ERR))),
                    None => Line::from(Span::styled(t!("workweek.hint"), Style::new().fg(DIM))),
                },
                Line::from(Span::styled(t!("workweek.from", date = crate::i18n::date(*from, "%-d %B")), Style::new().fg(DIM))),
                // a checkbox, toggled with Tab
                Line::from(vec![
                    Span::styled(if *flag { "[x] " } else { "[ ] " }, Style::new().fg(ACCENT).bold()),
                    Span::raw(t!("workweek.flag")),
                ]),
            ];
            f.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: true }), inner);
            let before: String = text.chars().take(input.cursor()).collect();
            f.set_cursor_position(Position { x: inner.x + 2 + before.width() as u16, y: inner.y });
        }
        Mode::DayStart { input, error, show } => {
            let q = t!("daystart.title");
            let r = centered(area, (q.width() as u16 + 8).clamp(44, 80), 7);
            f.render_widget(Clear, r);
            let title = format!(" {q} ");
            let block = popup_block(&title, ACCENT)
                .title_bottom(Line::from(Span::styled(format!(" {} ", t!("daystart.keys")), Style::new().fg(DIM))).centered());
            let inner = block.inner(r);
            f.render_widget(block, r);
            let text = input.text();
            let lines = vec![
                Line::from(vec![Span::styled("❯ ", Style::new().fg(ACCENT)), Span::raw(text.clone())]),
                match error {
                    Some(e) => Line::from(Span::styled(format!("✗ {e}"), Style::new().fg(ERR))),
                    None => Line::from(Span::styled(t!("daystart.hint"), Style::new().fg(DIM))),
                },
                // a checkbox, toggled with Tab
                Line::from(vec![
                    Span::styled(if *show { "[x] " } else { "[ ] " }, Style::new().fg(ACCENT).bold()),
                    Span::raw(t!("daystart.show")),
                ]),
            ];
            f.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: true }), inner);
            let before: String = text.chars().take(input.cursor()).collect();
            f.set_cursor_position(Position { x: inner.x + 2 + before.width() as u16, y: inner.y });
        }
        Mode::Normal => {}
    }
}

/// F3: the languages, each named in itself; the current choice marked.
fn draw_language(f: &mut Frame, app: &App, sel: usize, area: Rect) {
    let options = crate::app::language_options();
    let r = centered(area, 44, options.len() as u16 + 4);
    f.render_widget(Clear, r);
    let title = format!(" {} ", t!("lang.title"));
    let block = popup_block(&title, ACCENT)
        .title_bottom(Line::from(Span::styled(format!(" {} ", t!("lang.keys")), Style::new().fg(DIM))).centered());
    let inner = block.inner(r);
    f.render_widget(block, r);
    let items: Vec<ListItem> = options
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let mark = if *c == app.language { "● " } else { "  " };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{} ", i + 1), Style::new().fg(DIM)),
                Span::styled(mark, Style::new().fg(OK)),
                Span::raw(crate::app::language_label(*c)),
            ]))
        })
        .collect();
    let list = List::new(items).highlight_style(Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)).highlight_symbol("▌ ");
    let mut state = ListState::default().with_selected(Some(sel));
    f.render_stateful_widget(list, inner, &mut state);
}

fn draw_review(f: &mut Frame, rv: &Review, area: Rect) {
    let h = (rv.items.len() as u16 * 2 + 4).clamp(8, 26);
    let r = centered(area, 96, h);
    f.render_widget(Clear, r);
    let title = rv.title();
    let block = popup_block(&title, ACCENT).title_bottom(
        Line::from(Span::styled(format!(" {} ", t!("ui.review_keys")), Style::new().fg(DIM))).centered(),
    );
    let inner = block.inner(r);
    f.render_widget(block, r);
    let items: Vec<ListItem> = rv
        .items
        .iter()
        .map(|it| {
            let (mark, style) = match it.status {
                Status::Open => ("  ", Style::new()),
                Status::Booked => ("✓ ", Style::new().fg(OK)),
                Status::Skipped => ("– ", Style::new().fg(DIM).add_modifier(Modifier::CROSSED_OUT)),
            };
            let detail_style = if it.tag.is_none() && it.status == Status::Open { Style::new().fg(WARN) } else { Style::new().fg(DIM) };
            ListItem::new(vec![
                Line::from(vec![
                    Span::styled(mark, style),
                    Span::styled(format!("{:>5}  ", fmt_hm(it.hours)), style.bold()),
                    Span::styled(it.label.clone(), style),
                ]),
                Line::from(Span::styled(format!("         {}", it.detail), detail_style)),
            ])
        })
        .collect();
    let list = List::new(items).highlight_style(Style::new().add_modifier(Modifier::REVERSED)).highlight_symbol("▌");
    let mut state = ListState::default().with_selected(Some(rv.selected));
    f.render_stateful_widget(list, inner, &mut state);
}

/// The panel is shown from this terminal width on.
pub const PANEL_MIN_WIDTH: u16 = 104;
const PANEL_WIDTH: u16 = 36;

fn signed_hm(h: f64) -> String {
    format!("{}{}", if h < 0.0 { "−" } else { "+" }, fmt_hm(h.abs()))
}

/// `text` cut to `width` columns, with `…` when cut.
fn fit(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        if out.width() + c.to_string().width() + 1 > width {
            break;
        }
        out.push(c);
    }
    format!("{out}…")
}

fn draw_panel(f: &mut Frame, app: &App, area: Rect) {
    let b = app.week_breakdown();
    let legend = Line::from(vec![
        Span::styled(format!(" {}", t!("panel.under")), Style::new().fg(WARN)),
        Span::styled(" · ", Style::new().fg(DIM)),
        Span::styled(t!("panel.on_plan"), Style::new().fg(OK)),
        Span::styled(" · ", Style::new().fg(DIM)),
        Span::styled(format!("{} ", t!("panel.over")), Style::new().fg(ERR)),
    ]);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM))
        .title(Span::styled(format!(" {} ", t!("panel.title", week = app.date.iso_week().week())), Style::new().fg(ACCENT).bold()))
        .title_bottom(legend.centered())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let w = inner.width as usize;

    // totals at the bottom
    let mut foot: Vec<Line> = vec![Line::from(Span::styled("─".repeat(w), Style::new().fg(DIM)))];
    for (label, h) in &b.leave {
        foot.push(two_cols(&fit(label, w.saturating_sub(7)), Span::styled(fmt_hm(*h), Style::new().fg(LEAVE)), w));
    }
    let target = app.week_target();
    let total_style = if b.booked > target + 0.01 {
        Style::new().fg(OVER).bold()
    } else if b.booked >= target - 0.01 {
        Style::new().fg(OK).bold()
    } else {
        Style::new().bold()
    };
    foot.push(two_cols(&t!("panel.booked"), Span::styled(format!("{} / {}", fmt_hm(b.booked), fmt_hm(target)), total_style), w));
    let planned = match (b.planned, b.planning_failed) {
        (Some(p), _) if p > 0.0 => Span::styled(fmt_hm(p), Style::new().fg(Color::White)),
        (Some(_), _) => Span::styled(t!("panel.nothing"), Style::new().fg(DIM)),
        (None, true) => Span::styled(t!("panel.unavailable"), Style::new().fg(DIM)),
        (None, false) => Span::styled("…", Style::new().fg(DIM)),
    };
    foot.push(two_cols(&t!("panel.planned"), planned, w));

    let room = (inner.height as usize).saturating_sub(foot.len());
    // two lines per project when they fit, else one
    let roomy = b.rows.len() * 2 <= room;
    let mut lines: Vec<Line> = Vec::new();
    for r in &b.rows {
        let color = match r.balance() {
            Balance::NotPlanned => Color::White,
            Balance::Under => WARN,
            Balance::OnPlan => OK,
            Balance::Over => ERR,
        };
        let numbers = match r.planned {
            Some(p) => format!("{} / {}", fmt_hm(r.booked), fmt_hm(p)),
            None => fmt_hm(r.booked),
        };
        if roomy {
            lines.push(Line::from(Span::styled(fit(&r.name, w), Style::new().fg(Color::White))));
            let mut spans = vec![Span::styled(format!("  {numbers}"), Style::new().fg(color).bold())];
            match r.planned {
                Some(p) if r.balance() != Balance::OnPlan => spans.push(Span::styled(format!("  {}", signed_hm(r.booked - p)), Style::new().fg(color))),
                Some(_) => spans.push(Span::styled("  ✓", Style::new().fg(OK))),
                None => spans.push(Span::styled(format!("  {}", t!("panel.not_planned")), Style::new().fg(DIM))),
            }
            lines.push(Line::from(spans));
        } else {
            let name = fit(&r.name, w.saturating_sub(numbers.width() + 1));
            lines.push(two_cols(&name, Span::styled(numbers, Style::new().fg(color).bold()), w));
        }
    }
    if b.rows.is_empty() {
        lines.push(Line::from(Span::styled(t!("panel.nothing_booked"), Style::new().fg(DIM))));
    }
    if lines.len() > room {
        let hidden = lines.len() - room + 1;
        lines.truncate(room.saturating_sub(1));
        lines.push(Line::from(Span::styled(t!("panel.more_lines", count = hidden), Style::new().fg(DIM))));
    }
    lines.resize(room, Line::raw(""));
    lines.extend(foot);
    f.render_widget(Paragraph::new(lines), inner);
}

/// `left` and `right` on one line, `right` flush with the edge.
fn two_cols(left: &str, right: Span<'static>, width: usize) -> Line<'static> {
    let gap = width.saturating_sub(left.width() + right.content.width()).max(1);
    Line::from(vec![Span::styled(left.to_string(), Style::new().fg(DIM)), Span::raw(" ".repeat(gap)), right])
}

fn popup_block(title: &str, color: Color) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Span::styled(title, Style::new().fg(color).bold()))
        .padding(Padding::horizontal(1))
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width.saturating_sub(2));
    let h = h.min(area.height.saturating_sub(2));
    Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h }
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let bg = Style::new().bg(Color::Black);
    f.render_widget(Block::new().style(bg), area);
    let rel = match (app.today - app.date).num_days() {
        0 => t!("ui.today"),
        1 => t!("ui.yesterday"),
        n => t!("ui.days_ago", count = n),
    };
    let date = Span::styled(crate::i18n::date(app.date, "%A %-d %B %Y"), Style::new().fg(Color::White).bold());
    let day = Span::styled(format!("  {rel} "), Style::new().fg(DIM));
    let lang = Span::styled(format!(" {} ", crate::i18n::current().code().to_uppercase()), Style::new().fg(DIM));

    let tag = Span::styled(" ◷ Lazy ", Style::new().fg(Color::Black).bg(ACCENT).bold());
    let dry = app.dry_run.then(|| Span::styled("  DRY-RUN ", Style::new().fg(Color::Black).bg(WARN).bold()));
    let updated = app
        .updated_to
        .as_ref()
        .map(|version| Span::styled(format!("  ↻ {} ", t!("update.header", version = version)), Style::new().fg(Color::Black).bg(OK).bold()));
    // when it's tight the name gives way first, then the relative day ("3 days ago"): the
    // badges, the date and the language stay whole
    let width = area.width as usize;
    let fixed: usize = [Some(&tag), dry.as_ref(), updated.as_ref()].into_iter().flatten().map(|s| s.width()).sum();
    let day = if fixed + date.width() + day.width() + lang.width() < width { day } else { Span::raw(" ") };
    let right = Line::from(vec![date, day, lang]);
    let room = width.saturating_sub(fixed + right.width() + 1);
    let (who, style) = match &app.employee {
        Some(e) => (e.name.clone(), Style::new().fg(Color::White)),
        None if app.init_error => (t!("ui.offline"), Style::new().fg(ERR)),
        None => (t!("ui.connecting"), Style::new().fg(DIM)),
    };
    // a name with no room is left out, not shown as "…"
    let who = (room >= 6).then(|| Span::styled(format!("  {}", fit(&who, room - 2)), style));
    let mut left = vec![tag];
    left.extend(who);
    left.extend(dry);
    left.extend(updated);
    f.render_widget(Paragraph::new(Line::from(left)), area);
    f.render_widget(Paragraph::new(right).alignment(Alignment::Right), area);
}

/// The colour of a day's hours: green when done, orange today, red for a missed day.
fn state_color(state: DayState) -> Option<Color> {
    match state {
        DayState::Done => Some(OK),
        DayState::Over => Some(OVER),
        DayState::Due => Some(WARN),
        DayState::Missed => Some(ERR),
        DayState::Inactive | DayState::Dismissed | DayState::Open => None,
    }
}

fn bar(width: usize, target: f64, work: f64, leave: f64, work_color: Color) -> Vec<Span<'static>> {
    // a day with no target (a weekend) that has hours: the bar is the hours
    let base = if target > 0.0 { target } else { (work + leave).max(0.01) };
    let scale = |h: f64| ((h / base) * width as f64).round() as usize;
    let w = scale(work).min(width);
    let l = scale(leave).min(width - w);
    let rest = width - w - l;
    vec![
        Span::styled("━".repeat(w), Style::new().fg(work_color)),
        Span::styled("━".repeat(l), Style::new().fg(LEAVE)),
        Span::styled("─".repeat(rest), Style::new().fg(DIM)),
    ]
}

fn draw_week(f: &mut Frame, app: &App, area: Rect, tick: usize) {
    let monday = app.monday();
    let (mut week_work, mut week_leave) = (0.0, 0.0);
    for i in 0..7 {
        let (w, l) = app.day_split(monday + Duration::days(i)).unwrap_or_default();
        week_work += w;
        week_leave += l;
    }
    let total = week_work + week_leave;
    let week_target = app.week_target();
    let total_color = if total > week_target + 0.01 { OVER } else { Color::Reset };
    let mut right = vec![Span::styled(format!(" {} ", fmt_hm(total)), Style::new().fg(total_color).bold())];
    right.push(Span::styled(format!("/ {} ", fmt_hm(app.week_target())), Style::new().fg(DIM)));
    if app.loading_week() {
        right.insert(0, Span::styled(SPINNER[tick % SPINNER.len()], Style::new().fg(ACCENT)));
    }
    let missed = app.underbooked_this_week();
    if missed > 0 {
        right.insert(0, Span::styled(format!(" {} ·", t!("ui.underbooked", count = missed)), Style::new().fg(ERR)));
    }
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM))
        .title(Span::styled(format!(" {} ", t!("ui.week", week = app.date.iso_week().week())), Style::new().fg(ACCENT).bold()))
        .title(Line::from(right).right_aligned())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let cols = Layout::horizontal([Constraint::Ratio(1, 7); 7]).spacing(1).split(inner);
    for (i, col) in cols.iter().enumerate() {
        let d = monday + Duration::days(i as i64);
        let (work, leave) = app.day_split(d).unwrap_or_default();
        let selected = d == app.date;
        let future = d > app.today;
        let state = app.day_state(d);
        let inactive = state == DayState::Inactive;
        let label = format!("{} {}", crate::i18n::date(d, "%a"), d.day());
        let label_style = if selected {
            Style::new().fg(Color::Black).bg(ACCENT).bold()
        } else if d == app.today {
            Style::new().fg(ACCENT).bold()
        } else if inactive || future {
            Style::new().fg(DIM)
        } else {
            Style::new()
        };
        let width = col.width as usize;
        let label = format!("{label:^width$}");
        let total = work + leave;
        let flag = state_color(state);
        let amount = if total > 0.0 {
            let color = flag.unwrap_or(if future || (leave > 0.0 && work == 0.0) { LEAVE } else { DIM });
            Span::styled(format!("{:^width$}", fmt_hm(total)), Style::new().fg(color).bold())
        } else {
            Span::styled(format!("{:^width$}", "·"), Style::new().fg(flag.filter(|_| !future).unwrap_or(DIM)))
        };
        // no bar for a day that isn't worked, or is still to come with nothing booked (only
        // leave can be: that isn't underbooked, it just isn't there yet)
        let bar_line = if (inactive || future) && total <= 0.0 {
            Line::from(" ".repeat(width))
        } else {
            Line::from(bar(width, app.day_target(d), work, leave, flag.unwrap_or(if future { LEAVE } else { DIM })))
        };
        let lines = vec![Line::from(Span::styled(label, label_style)), bar_line, Line::from(amount)];
        f.render_widget(Paragraph::new(lines), *col);
    }
}

fn draw_entries(f: &mut Frame, app: &App, area: Rect, tick: usize) {
    let entries = app.day_entries();
    let (work, leave) = app.day_split(app.date).unwrap_or_default();
    let total = work + leave;
    let state = app.day_state(app.date);
    let target = app.day_target(app.date);
    let status = match state {
        DayState::Done => Line::from(vec![
            Span::styled(" ✓ ", Style::new().fg(OK).bold()),
            Span::styled(format!("{} ", t!("ui.logged", hours = fmt_hm(total))), Style::new().fg(OK)),
        ]),
        DayState::Over => Line::from(Span::styled(format!(" {} ", t!("ui.logged", hours = fmt_hm(total))), Style::new().fg(OVER))),
        DayState::Inactive => Line::from(Span::styled(format!(" {} ", t!("ui.logged", hours = fmt_hm(total))), Style::new().bold())),
        _ => {
            let color = state_color(state).unwrap_or(DIM);
            let mut spans = vec![
                Span::styled(format!(" {}", t!("ui.logged", hours = fmt_hm(total))), Style::new().bold()),
                Span::styled(format!(" · {} ", t!("ui.to_go", hours = fmt_hm(target - total))), Style::new().fg(color)),
            ];
            match state {
                DayState::Missed => spans.push(Span::styled(format!("· {} ", t!("ui.dismiss_key")), Style::new().fg(DIM))),
                DayState::Dismissed => spans.push(Span::styled(format!("· {} ", t!("ui.dismissed_key")), Style::new().fg(DIM))),
                _ => {}
            }
            Line::from(spans)
        }
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(DIM))
        .title(Span::styled(format!(" {} ", crate::i18n::date(app.date, "%A %-d %b")), Style::new().fg(ACCENT).bold()))
        .title(status.right_aligned())
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    f.render_widget(block, area);

    if entries.is_empty() {
        let msg = if app.week_hours().is_none() {
            Line::from(vec![
                Span::styled(SPINNER[tick % SPINNER.len()], Style::new().fg(ACCENT)),
                Span::styled(format!(" {}", t!("ui.loading_hours")), Style::new().fg(DIM)),
            ])
        } else {
            Line::from(vec![
                Span::styled(format!("{} ", t!("ui.nothing_logged_try")), Style::new().fg(DIM)),
                Span::styled(example_line(app), Style::new().fg(ACCENT)),
            ])
        };
        let y = inner.y + inner.height.saturating_sub(1) / 2;
        f.render_widget(Paragraph::new(msg).alignment(Alignment::Center), Rect { y, height: 1, ..inner });
        return;
    }

    let wide = inner.width >= 110;
    let editing_id = app.editing.as_ref().map(|h| h.id.as_str());
    let rows: Vec<Row> = entries
        .iter()
        .map(|h| {
            let leave = h.is_leave();
            let (tag, summary) = match h.tag_and_summary() {
                Some((t, s)) => (t, s),
                None => (app.tag_for_entry(h).map(|t| format!("{t}?")).unwrap_or_default(), h.note.clone()),
            };
            let badge = match (leave, h.billable) {
                (true, _) => Span::styled("◆", Style::new().fg(LEAVE)),
                (false, Some(true)) => Span::styled("●", Style::new().fg(OK)),
                _ => Span::styled("○", Style::new().fg(DIM)),
            };
            let base = if leave { Style::new().fg(LEAVE).add_modifier(Modifier::ITALIC) } else { Style::new() };
            let base = if Some(h.id.as_str()) == editing_id { base.fg(WARN) } else { base };
            let hours = Cell::from(Line::from(fmt_hm(h.hours)).right_aligned()).style(base.bold());
            let tag = Cell::from(Span::styled(tag, Style::new().fg(if leave { LEAVE } else { ACCENT }).bold()));
            let mut cells = Vec::new();
            if app.show_start_times {
                let start = h.start().map(|s| s.format("%H:%M").to_string()).unwrap_or_default();
                cells.push(Cell::from(Span::styled(start, Style::new().fg(DIM))));
            }
            cells.extend([hours, Cell::from(badge), tag]);
            if wide {
                cells.push(Cell::from(h.project_name().to_string()).style(base));
                cells.push(Cell::from(h.service_name().to_string()).style(base));
                cells.push(Cell::from(h.type_label().to_string()).style(Style::new().fg(DIM)));
            } else {
                let proj = Line::from(vec![
                    Span::styled(h.project_name().to_string(), base),
                    Span::styled(format!(" › {}", h.service_name()), Style::new().fg(DIM)),
                ]);
                cells.push(Cell::from(proj));
            }
            cells.push(Cell::from(summary).style(base));
            Row::new(cells)
        })
        .collect();

    let mut widths: Vec<Constraint> = Vec::new();
    if app.show_start_times {
        widths.push(Constraint::Length(5));
    }
    widths.extend(if wide {
        vec![
            Constraint::Length(5),
            Constraint::Length(1),
            Constraint::Length(9),
            Constraint::Fill(3),
            Constraint::Fill(3),
            Constraint::Length(18),
            Constraint::Fill(3),
        ]
    } else {
        vec![Constraint::Length(5), Constraint::Length(1), Constraint::Length(9), Constraint::Fill(3), Constraint::Fill(2)]
    });
    let table = Table::new(rows, widths)
        .column_spacing(1)
        .row_highlight_style(Style::new().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▌")
        .highlight_spacing(ratatui::widgets::HighlightSpacing::Always);
    let mut state = TableState::default().with_selected(app.selected);
    f.render_stateful_widget(table, inner, &mut state);
}

fn example_line(app: &App) -> String {
    match app.cache.tags_by_recency().first() {
        Some(t) => {
            let s = &app.cache.tags[*t].summary;
            let what = if s.is_empty() { t!("ui.example_what") } else { s.clone() };
            format!("{} 1.30 {what}", t.to_lowercase()).trim().to_string()
        }
        None => format!("tech 1.30 {}", t!("ui.example_review")),
    }
}

fn draw_input(f: &mut Frame, app: &App, area: Rect, tick: usize) {
    let (title, color) = if app.editing.is_some() {
        (format!(" {} ", t!("ui.edit_entry")), WARN)
    } else {
        (format!(" {} ", t!("ui.log_hours")), ACCENT)
    };
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(color))
        .title(Span::styled(title, Style::new().fg(color).bold()))
        .padding(Padding::horizontal(1));
    if app.date != app.today {
        block = block.title(
            Line::from(Span::styled(format!(" {} ", t!("ui.on_day", day = crate::i18n::date(app.date, "%a %-d %b"))), Style::new().fg(WARN).bold()))
                .right_aligned(),
        );
    }
    let inner = block.inner(area);
    f.render_widget(block, area);

    let text = app.input.text();
    let prompt = "❯ ";
    let mut spans = vec![Span::styled(prompt, Style::new().fg(color).bold())];
    // colour the tag token
    let trimmed_start = text.len() - text.trim_start().len();
    let tag_end = text[trimmed_start..].find(char::is_whitespace).map(|i| i + trimmed_start).unwrap_or(text.len());
    spans.push(Span::raw(text[..trimmed_start].to_string()));
    spans.push(Span::styled(text[trimmed_start..tag_end].to_string(), Style::new().fg(ACCENT).bold()));
    spans.push(Span::raw(text[tag_end..].to_string()));
    if let Some(g) = app.ghost() {
        spans.push(Span::styled(g, Style::new().fg(DIM)));
    }
    let input_line = Line::from(spans);

    let preview = if let Some(b) = &app.busy {
        Line::from(vec![
            Span::styled(format!("{} ", SPINNER[tick % SPINNER.len()]), Style::new().fg(ACCENT)),
            Span::raw(format!("{b}…")),
        ])
    } else {
        preview_line(app)
    };
    f.render_widget(Paragraph::new(vec![input_line, preview]), inner);

    if matches!(app.mode, Mode::Normal) {
        let before: String = text.chars().take(app.input.cursor()).collect();
        let x = inner.x + (prompt.width() + before.width()) as u16;
        f.set_cursor_position(Position { x: x.min(inner.right().saturating_sub(1)), y: inner.y });
    }
}

pub(crate) fn preview_line(app: &App) -> Line<'static> {
    let dim = Style::new().fg(DIM);
    let Some(p) = app.parsed() else {
        return Line::from(vec![
            Span::raw(t!("ui.syntax")),
            Span::styled(format!("   {} ", t!("ui.eg")), dim),
            Span::styled(example_line(app), Style::new().fg(ACCENT)),
            Span::styled(format!("   ⇥ {}", t!("ui.tab_completes")), dim),
        ]);
    };
    let mut spans: Vec<Span> = vec![];
    // while typing a tag, describe what tab-completion would give
    let mut p = p;
    if !p.tag_done
        && p.ticket.is_none()
        && !p.force
        && !app.cache.tags.contains_key(&p.tag)
        && let Some(c) = app.completions(&p.tag).into_iter().next()
    {
        spans.push(Span::styled("⇥ ", Style::new().fg(ACCENT)));
        spans.push(Span::styled(format!("{c} "), Style::new().fg(ACCENT).bold()));
        p.tag = c;
    }
    match &p.hours {
        Some(Ok(h)) => spans.push(Span::styled(format!("{} ", fmt_hm(*h)), Style::new().fg(OK).bold())),
        Some(Err(e)) => spans.push(Span::styled(format!("✗ {e}  "), Style::new().fg(ERR))),
        None => {}
    }
    spans.push(Span::styled("→ ", dim));
    if let Some(m) = app.memo(&p.tag).filter(|_| !p.force) {
        let badge = match m.billable {
            Some(true) => Span::styled("● ", Style::new().fg(OK)),
            _ => Span::styled("○ ", dim),
        };
        spans.push(badge);
        if !m.project.project_number.is_empty() {
            spans.push(Span::styled(format!("{} ", m.project.project_number), dim));
        }
        spans.push(Span::styled(m.project.name.clone(), Style::new().bold()));
        if let Some(q) = &p.service {
            spans.extend(service_hint(app, &p.tag, q));
        } else {
            if let Some(s) = &m.service {
                spans.push(Span::raw(format!(" › {}", s.name)));
            }
            if let Some(t) = &m.hourtype {
                spans.push(Span::styled(format!(" › {}", t.label), dim));
            }
        }
        if p.summary.is_empty() && !m.summary.is_empty() && p.hours.is_some() && p.ticket.is_none() {
            spans.push(Span::styled(format!("  “{}”", m.summary), dim.add_modifier(Modifier::ITALIC)));
        }
    } else if p.force {
        spans.push(Span::styled(t!("preview.force", tag = p.tag), Style::new().fg(WARN)));
    } else if let Some(lk) = app.lookups.get(&p.tag) {
        if lk.fallback {
            spans.push(Span::styled(t!("preview.no_match", tag = p.tag), Style::new().fg(WARN)));
        } else if lk.candidates.len() == 1 {
            let c = &lk.candidates[0];
            spans.push(Span::styled(format!("{} ", c.project_number), dim));
            spans.push(Span::styled(c.name.clone(), Style::new().bold()));
            if let Some(q) = &p.service {
                spans.extend(service_hint(app, &p.tag, q));
            }
            spans.push(Span::styled(format!("  ({})", t!("preview.new_tag")), dim));
        } else {
            spans.push(Span::styled(t!("preview.matches", tag = p.tag, count = lk.candidates.len()), Style::new().fg(WARN)));
        }
    } else {
        let hint = match app.configured_number(&p.tag) {
            Some(n) => t!("preview.from_config", tag = p.tag, number = n),
            None => t!("preview.will_search", tag = p.tag),
        };
        spans.push(Span::styled(hint, dim));
    }
    if let Some(t) = app.jira_title(p.ticket.as_deref()) {
        spans.push(match t {
            JiraTitle::Found(title) => Span::styled(
                format!("  “{}”", crate::jira::describe(title, &p.summary)),
                Style::new().fg(ACCENT).add_modifier(Modifier::ITALIC),
            ),
            JiraTitle::Pending(_) => Span::styled(format!("  {}", t!("preview.jira_reading")), dim),
            JiraTitle::Missing => Span::styled(format!("  {}", t!("preview.jira_missing")), Style::new().fg(WARN)),
            JiraTitle::Failed(_) => Span::styled(format!("  {}", t!("preview.jira_failed")), Style::new().fg(WARN)),
        });
    }
    Line::from(spans)
}

/// Preview of a `tag/service` query.
fn service_hint(app: &App, tag: &str, q: &str) -> Vec<Span<'static>> {
    let Some(list) = app.open_services_for_tag(tag) else {
        return vec![Span::styled(format!(" › {q}…"), Style::new().fg(DIM))];
    };
    let found = crate::complete::match_services(&list, q);
    match found.len() {
        0 => vec![Span::styled(format!(" › ✗ {}", t!("preview.no_service", query = q)), Style::new().fg(ERR))],
        1 => vec![Span::styled(format!(" › {}", found[0].name), Style::new().fg(ACCENT))],
        n => vec![Span::styled(format!(" › {}", t!("preview.services_match", count = n, query = q)), Style::new().fg(WARN))],
    }
}

fn draw_dropdown(f: &mut Frame, app: &App, input: Rect) {
    let items = app.dropdown();
    if items.is_empty() {
        return;
    }
    let Some((start, _, tok)) = app.first_token() else { return };
    let services = tok.contains('/');
    let area = f.area();
    // anchor under the first token, just above the input box
    let x = input.x + 4 + start as u16;
    let h = items.len() as u16 + 2;
    let want = items.iter().map(|c| c.label.width() + c.detail.width() + 8).max().unwrap_or(30) as u16;
    let w = want.clamp(36, 96).min(area.width.saturating_sub(x).max(20));
    let x = x.min(area.width.saturating_sub(w));
    let y = input.y.saturating_sub(h);
    let r = Rect { x, y, width: w, height: h.min(input.y) };
    if r.height < 3 {
        return;
    }
    f.render_widget(Clear, r);
    let title = if services {
        let tag = crate::complete::resolve_tag(tok.split('/').next().unwrap_or(""));
        let name = app
            .project_id_for_tag(&tag)
            .and_then(|pid| app.memo(&tag).map(|m| m.project.name.clone()).or_else(|| app.open_projects.iter().find(|p| p.id == pid).map(|p| p.name.clone())))
            .unwrap_or_default();
        format!(" {} · {name} ", t!("dropdown.services"))
    } else {
        format!(" {} ", t!("dropdown.tags"))
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Span::styled(title, Style::new().fg(ACCENT)))
        .title_bottom(Line::from(Span::styled(format!(" {} ", t!("dropdown.keys")), Style::new().fg(DIM))).right_aligned());
    let inner = block.inner(r);
    f.render_widget(block, r);
    let rows: Vec<ListItem> = items
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let marker = if app.dd_sel.is_none() && i == 0 { "⇥ " } else { "  " };
            let mut spans = vec![Span::styled(marker, Style::new().fg(DIM))];
            match c.billable {
                Some(true) => spans.push(Span::styled("● ", Style::new().fg(OK))),
                Some(false) => spans.push(Span::styled("○ ", Style::new().fg(DIM))),
                None if c.kind == crate::complete::Kind::Project => spans.push(Span::styled("+ ", Style::new().fg(DIM))),
                None => spans.push(Span::raw("  ")),
            }
            let label_style = match c.kind {
                crate::complete::Kind::Tag => Style::new().fg(ACCENT).bold(),
                _ => Style::new(),
            };
            spans.push(Span::styled(c.label.clone(), label_style));
            if !c.detail.is_empty() {
                spans.push(Span::styled(format!("  {}", c.detail), Style::new().fg(DIM)));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list = List::new(rows).highlight_style(Style::new().add_modifier(Modifier::REVERSED));
    let mut state = ListState::default().with_selected(app.dd_sel);
    f.render_stateful_widget(list, inner, &mut state);
}

fn key_hint(k: &str, label: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(format!(" {k} "), Style::new().fg(Color::Black).bg(Color::Gray)),
        Span::styled(format!(" {label}  "), Style::new().fg(DIM)),
    ]
}

fn draw_footer(f: &mut Frame, app: &App, area: Rect, _tick: usize) {
    if let Some(t) = &app.toast
        && t.at.elapsed().as_secs() < if t.level == Level::Error { 10 } else { 5 }
    {
        let (icon, color) = match t.level {
            Level::Info => ("•", ACCENT),
            Level::Success => ("✓", OK),
            Level::Error => ("✗", ERR),
        };
        let line = Line::from(vec![
            Span::styled(format!(" {icon} "), Style::new().fg(color).bold()),
            Span::styled(t.text.clone(), Style::new().fg(color)),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }
    let mut spans = vec![];
    let hints: Vec<(&str, String)> = if app.selected.is_some() {
        vec![("⏎", t!("footer.edit")), ("^E", t!("footer.edit")), ("^D", t!("footer.delete")), ("esc", t!("footer.deselect")), ("F1", t!("footer.help"))]
    } else {
        vec![
            ("⏎", t!("footer.log")),
            ("PgUp/PgDn", t!("footer.day")),
            ("^P", t!("footer.planned")),
            ("^O", t!("footer.calendar")),
            ("F1", t!("footer.help")),
            ("esc", t!("footer.quit")),
        ]
    };
    // too wide (long words in some languages): drop hints from the middle, keeping
    // the first (what Enter does) and the last two (help, quit)
    let mut hints = hints;
    let width = |h: &[(&str, String)]| h.iter().map(|(k, l)| key_hint(k, l).iter().map(|s| s.content.width()).sum::<usize>()).sum::<usize>();
    while width(&hints) > area.width as usize && hints.len() > 3 {
        hints.remove(hints.len() - 3);
    }
    for (k, l) in &hints {
        spans.extend(key_hint(k, l));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn draw_picker(f: &mut Frame, p: &Picker, area: Rect) {
    let h = (p.items.len() as u16 + 6).clamp(9, 24);
    let r = centered(area, 96, h);
    f.render_widget(Clear, r);
    let title = format!(" {} ", p.title);
    let block = popup_block(&title, ACCENT)
        .title(Line::from(Span::styled(format!(" {} ", t!("picker.choose", kind = p.subtitle)), Style::new().fg(DIM))).right_aligned())
        .title_bottom(
            Line::from(Span::styled(format!(" {} ", t!("picker.keys")), Style::new().fg(DIM))).centered(),
        );
    let inner = block.inner(r);
    f.render_widget(block, r);
    let [filter, _, list] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(1)]).areas(inner);

    let ftext = p.filter.text();
    let fline = Line::from(vec![
        Span::styled(format!("{} ❯ ", t!("picker.filter")), Style::new().fg(ACCENT)),
        Span::raw(ftext.clone()),
        Span::styled(format!("   {}/{}", p.visible.len(), p.items.len()), Style::new().fg(DIM)),
    ]);
    f.render_widget(Paragraph::new(fline), filter);
    f.set_cursor_position(Position { x: filter.x + 9 + ftext.width() as u16, y: filter.y });

    let numbered = p.items.len() <= 9 && ftext.is_empty();
    let items: Vec<ListItem> = p
        .visible
        .iter()
        .enumerate()
        .map(|(n, &i)| {
            let it = &p.items[i];
            let mut spans = vec![];
            if numbered {
                spans.push(Span::styled(format!("{} ", n + 1), Style::new().fg(DIM)));
            }
            match it.badge {
                Some(true) => spans.push(Span::styled("● ", Style::new().fg(OK))),
                Some(false) => spans.push(Span::styled("○ ", Style::new().fg(DIM))),
                None => {}
            }
            spans.push(Span::styled(it.label.clone(), Style::new()));
            if !it.detail.is_empty() {
                spans.push(Span::styled(format!("  {}", it.detail), Style::new().fg(DIM)));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let list_w = List::new(items)
        .highlight_style(Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD))
        .highlight_symbol("▌ ");
    let mut state = ListState::default().with_selected(if p.visible.is_empty() { None } else { Some(p.selected) });
    f.render_stateful_widget(list_w, list, &mut state);
}

fn draw_help(f: &mut Frame, area: Rect) {
    let r = centered(area, 70, 26);
    f.render_widget(Clear, r);
    let k = |k: &str, d: &str| {
        Line::from(vec![
            Span::styled(format!("{}{k}  ", " ".repeat(16usize.saturating_sub(k.width()))), Style::new().fg(ACCENT).bold()),
            Span::raw(d.to_string()),
        ])
    };
    let h = |t: &str| Line::from(Span::styled(t.to_string(), Style::new().fg(WARN).bold()));
    let lines = vec![
        h(&t!("help.logging")),
        k(&t!("help.syntax"), &t!("help.syntax_desc")),
        k("tag! …  / ⌥⏎", &t!("help.force")),
        k("⇥  ↑↓", &t!("help.complete")),
        k("tag/service …", &t!("help.service")),
        k("^P  ^O", &t!("help.planning_calendar")),
        k("F2  F3", &t!("help.panel_language")),
        k("F4  F7  F5  F6", &t!("help.work_week_dismiss")),
        h(&t!("help.hours")),
        k("1  1.30  1:30", "1h · 1h30 · 1h30"),
        k(".20  20  90m", &t!("help.minutes")),
        h(&t!("help.navigation")),
        k("PgUp PgDn  ⌥←→", &t!("help.prev_next_day")),
        k("⌥↑ ⌥↓", &t!("help.prev_next_week")),
        k("^T", &t!("help.today")),
        k("↑ ↓", &t!("help.select")),
        k("⏎  ^E", &t!("help.edit")),
        k("^D", &t!("help.delete")),
        k("^R", &t!("help.refresh")),
        k("esc  ^C", &t!("help.quit")),
    ];
    f.render_widget(Paragraph::new(lines).block(popup_block(&format!(" {} ", t!("help.title")), ACCENT)), r);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FakeBackend;
    use crate::app::App;
    use crate::cache::Cache;
    use crate::config::Config;
    use crate::worker::{self, Event};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn app() -> (App, FakeBackend) {
        let cfg = Config { user: "Jane Doe".into(), ..Default::default() };
        let mut b = FakeBackend::demo();
        b.delay = None;
        let mut app = App::new(cfg, Cache::default(), chrono::Local::now().date_naive());
        while !app.outbox.is_empty() {
            for job in app.outbox.drain(..).collect::<Vec<_>>() {
                let ev = worker::run(&mut b, &app.cfg, job.clone()).unwrap_or_else(|e| Event::Failed { job, error: e.to_string() });
                app.on_event(ev);
            }
        }
        (app, b)
    }

    pub fn dump(app: &App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app, 0)).unwrap();
        let buf = t.backend().buffer().clone();
        let mut s = String::new();
        for y in 0..h {
            for x in 0..w {
                s.push_str(buf[(x, y)].symbol());
            }
            s.push('\n');
        }
        s
    }

    #[test]
    fn renders_at_80x24_and_wide() {
        let (mut app, _) = app();
        app.input.set("rensa 1.30");
        let small = dump(&app, 80, 24);
        assert!(small.contains("Demo User"), "the name comes from Simplicate");
        assert!(small.contains("RENSA"));
        assert!(small.contains("1:30"));
        let wide = dump(&app, 140, 30);
        assert!(wide.contains("Backend developer"));
        if std::env::var("DUMP").is_ok() {
            println!("{small}\n{wide}");
        }
    }

    #[test]
    fn renders_picker() {
        let (mut app, _) = app();
        app.cache.tags.remove("ACME");
        app.input.set("acme 1");
        app.submit();
        let mut b = FakeBackend::demo();
        b.delay = None;
        while !app.outbox.is_empty() {
            for job in app.outbox.drain(..).collect::<Vec<_>>() {
                let ev = worker::run(&mut b, &app.cfg, job.clone()).unwrap();
                app.on_event(ev);
            }
        }
        let s = dump(&app, 80, 24);
        assert!(s.contains("ACME matches 2 projects"));
        if std::env::var("DUMP").is_ok() {
            println!("{s}");
        }
    }

    #[test]
    fn renders_review_and_question() {
        let (mut app, _) = app();
        app.cal_enabled = true;
        app.start_review(crate::review::Source::Calendar);
        let day = app.cal_outbox.pop().unwrap();
        app.on_calendar(crate::calendar::Event::Events { day, result: Ok(crate::calendar::demo_events(day)) });
        let s = dump(&app, 80, 24);
        assert!(s.contains("Calendar ·") && s.contains("Weekly team sync") && s.contains("no project yet"), "{s}");
        if std::env::var("DUMP").is_ok() {
            println!("{s}");
        }
        app.mode = Mode::Ask(crate::review::Ask::SkipSeries { key: "series:x".into(), subject: "Weekly team sync".into() });
        let s = dump(&app, 80, 24);
        assert!(s.contains("Skip every occurrence"), "{s}");
        let _ = dump(&app, 30, 8);
        if std::env::var("DUMP").is_ok() {
            println!("{s}");
        }
    }

    #[test]
    fn renders_the_side_panel_when_wide() {
        let (mut app, _) = app();
        let s = dump(&app, 120, 30);
        if std::env::var("DUMP").is_ok() {
            println!("{s}");
        }
        assert!(s.contains("by project") && s.contains("booked") && s.contains("planned"), "{s}");
        assert!(s.contains("Rensa - Development Fase"), "{s}");
        // too narrow, or turned off with F2: no panel
        assert!(!dump(&app, 100, 30).contains("by project"));
        app.panel = false;
        assert!(!dump(&app, 120, 30).contains("by project"));
        app.panel = true;
        // short terminal: one line per project
        let s = dump(&app, 120, 18);
        assert!(s.contains("by project"), "{s}");
    }

    #[test]
    fn every_language_fits_80x24() {
        use crate::i18n::{self, Lang};
        for lang in Lang::ALL {
            i18n::set(lang);
            let (mut app, _) = app();
            let s = dump(&app, 80, 24);
            // the footer's last hint still fits
            assert!(s.contains(&crate::t!("footer.quit")), "{lang:?}: footer cut off:\n{s}");
            app.mode = Mode::Help;
            let s = dump(&app, 80, 24);
            assert!(s.contains(&crate::t!("help.quit")), "{lang:?}: help cut off:\n{s}");
            app.mode = Mode::Language(0);
            let s = dump(&app, 80, 24);
            assert!(s.contains("Nederlands") && s.contains("Español"), "{lang:?}:\n{s}");
            let _ = dump(&app, 120, 30);
        }
        i18n::set(Lang::En);
    }

    #[test]
    fn the_update_badge_fits_the_header_in_every_language() {
        use crate::i18n::{self, Lang};
        let jan1 = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
        for lang in Lang::ALL {
            i18n::set(lang);
            // whatever day the test runs: the widest date of a year in this language, shown on
            // that day itself and twelve days later ("il y a 12 jours")
            let widest = (0..365).map(|i| jan1 + Duration::days(i)).max_by_key(|d| i18n::date(*d, "%A %-d %B %Y").width()).unwrap();
            for today in [widest, widest + Duration::days(12)] {
                let (mut app, _) = app();
                app.employee = Some(crate::api::Employee { id: "e".into(), name: "Maximiliaan van der Westhuizen".into() });
                app.updated_to = Some("10.20.30".into());
                app.today = today;
                app.date = widest;
                let s = dump(&app, 80, 24);
                let header = s.lines().next().unwrap();
                let badge = crate::t!("update.header", version = "10.20.30");
                assert!(header.contains(&badge), "{lang:?}: the badge is cut off or overwritten:\n{header}");
                // the date and the language on the right are still whole
                assert!(header.trim_end().ends_with(&lang.code().to_uppercase()), "{lang:?}: {header}");
                assert!(header.contains(&i18n::date(widest, "%A %-d %B %Y")), "{lang:?}: {header}");
            }
        }
        i18n::set(Lang::En);
    }

    #[test]
    fn the_header_keeps_the_name_and_the_day_when_there_is_room() {
        let (mut app, _) = app();
        app.employee = Some(crate::api::Employee { id: "e".into(), name: "Jane Doe".into() });
        let header = dump(&app, 120, 24).lines().next().unwrap().to_string();
        assert!(header.contains("Jane Doe") && header.contains(&crate::t!("ui.today")), "{header}");
        app.updated_to = Some("1.4.0".into());
        let header = dump(&app, 120, 24).lines().next().unwrap().to_string();
        assert!(header.contains("Jane Doe") && header.contains(&crate::t!("ui.today")), "{header}");
    }

    #[test]
    fn help_fits_80x24() {
        let (mut app, _) = app();
        app.mode = Mode::Help;
        let s = dump(&app, 80, 24);
        assert!(s.contains("cancel / quit") && s.contains("F2"), "{s}");
    }

    #[test]
    fn tiny_terminal_does_not_panic() {
        let (app, _) = app();
        for (w, h) in [(20, 5), (40, 10), (1, 1)] {
            dump(&app, w, h);
        }
    }
}
