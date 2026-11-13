//! First-run setup: creates `~/.timesheet` when it is missing.

use crate::api::{Backend, HttpBackend};
use crate::config::{self, Config, DEFAULT_URL};
use crate::input::LineInput;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};
use std::path::Path;
use unicode_width::UnicodeWidthStr;

const ACCENT: Color = Color::Cyan;
const DIM: Color = Color::DarkGray;
const LABELS: [&str; 3] = ["Your name", "API key", "API secret"];
const HINTS: [&str; 3] = [
    "your full name, exactly as shown in Simplicate",
    "the API key of your Simplicate account",
    "the API secret that belongs to the key",
];
const LABEL_W: usize = 14;

#[derive(Default)]
pub struct Form {
    pub fields: [LineInput; 3],
    pub focus: usize,
    pub error: Option<String>,
    pub checking: bool,
}

impl Form {
    fn values(&self) -> [String; 3] {
        self.fields.clone().map(|f| f.text().trim().to_string())
    }
    fn complete(&self) -> bool {
        self.values().iter().all(|v| !v.is_empty())
    }
    fn next_empty(&self) -> usize {
        let v = self.values();
        (1..=3).map(|d| (self.focus + d) % 3).find(|&i| v[i].is_empty()).unwrap_or(self.focus)
    }
}

/// Run the setup form. `None` when the user quits.
pub fn run(terminal: &mut DefaultTerminal, path: &Path) -> Result<Option<Config>> {
    let mut form = Form::default();
    loop {
        terminal.draw(|f| draw(f, &form, path))?;
        let Event::Key(key) = event::read()? else { continue };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let focus = form.focus;
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c') if ctrl => return Ok(None),
            KeyCode::Char('s') if ctrl && form.complete() => return save(&form, path, None).map(Some),
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % 3,
            KeyCode::BackTab | KeyCode::Up => form.focus = (form.focus + 2) % 3,
            KeyCode::Enter if !form.complete() => form.focus = form.next_empty(),
            KeyCode::Enter => {
                form.checking = true;
                form.error = None;
                terminal.draw(|f| draw(f, &form, path))?;
                form.checking = false;
                match check(&form) {
                    Ok(name) => return save(&form, path, Some(&name)).map(Some),
                    Err(e) => form.error = Some(e),
                }
            }
            KeyCode::Backspace => form.fields[focus].backspace(),
            KeyCode::Delete => form.fields[focus].delete(),
            KeyCode::Left => form.fields[focus].left(),
            KeyCode::Right => form.fields[focus].right(),
            KeyCode::Home => form.fields[focus].home(),
            KeyCode::End => form.fields[focus].end(),
            KeyCode::Char('u') if ctrl => form.fields[focus].clear(),
            KeyCode::Char(c) if !ctrl => form.fields[focus].insert(c),
            _ => {}
        }
    }
}

fn cfg_from(form: &Form) -> Config {
    let [user, key, secret] = form.values();
    Config { user, url: DEFAULT_URL.into(), key, secret, ..Default::default() }
}

/// Verify the credentials; returns the employee name as Simplicate knows it.
fn check(form: &Form) -> Result<String, String> {
    let cfg = cfg_from(form);
    let mut b = HttpBackend::new(cfg.clone(), true).map_err(|e| e.to_string())?;
    match b.employee(&cfg.user) {
        Ok(e) => Ok(if e.name.is_empty() { cfg.user } else { e.name }),
        Err(e) => {
            let msg = format!("{e:#}");
            Err(if msg.contains("401") || msg.contains("403") {
                "Simplicate rejected the API key/secret".into()
            } else if msg.contains("no simplicate employee") {
                format!("no employee named “{}” in Simplicate — use your full name", cfg.user)
            } else {
                format!("could not reach Simplicate: {msg}")
            })
        }
    }
}

fn save(form: &Form, path: &Path, verified_name: Option<&str>) -> Result<Config> {
    let mut cfg = cfg_from(form);
    if let Some(n) = verified_name {
        cfg.user = n.to_string();
    }
    let text = config::initial_config(&cfg.user, &cfg.url, &cfg.key, &cfg.secret);
    std::fs::write(path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Config::load()
}

fn draw(f: &mut ratatui::Frame, form: &Form, path: &Path) {
    let area = f.area();
    let w = 76.min(area.width);
    let h = 17.min(area.height);
    let r = Rect { x: (area.width - w) / 2, y: (area.height - h) / 2, width: w, height: h };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(ACCENT))
        .title(Span::styled(" ◷ timesheet · setup ", Style::new().fg(ACCENT).bold()))
        .padding(Padding::new(2, 2, 1, 0));
    let inner = block.inner(r);
    f.render_widget(block, r);

    let label = |s: &str, focused: bool| {
        let st = if focused { Style::new().fg(ACCENT).bold() } else { Style::new() };
        Span::styled(format!("{s:<LABEL_W$}"), st)
    };
    let mut lines = vec![
        Line::from(vec![
            Span::raw("No "),
            Span::styled(
                match dirs::home_dir().and_then(|h| path.strip_prefix(h).ok().map(|r| format!("~/{}", r.display()))) {
                    Some(p) => p,
                    None => path.display().to_string(),
                },
                Style::new().bold(),
            ),
            Span::raw(" yet — let's create it."),
        ]),
        Line::raw(""),
        Line::from(vec![label("Simplicate", false), Span::styled(DEFAULT_URL, Style::new().fg(DIM))]),
    ];
    let values = form.values();
    for i in 0..3 {
        let text = form.fields[i].text();
        let shown = if i == 2 { "•".repeat(text.chars().count()) } else { text };
        let mark = if values[i].is_empty() { Span::raw("") } else { Span::styled("  ✓", Style::new().fg(Color::Green)) };
        lines.push(Line::from(vec![label(LABELS[i], form.focus == i), Span::raw(shown), mark]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(HINTS[form.focus], Style::new().fg(DIM))));
    lines.push(Line::raw(""));
    lines.push(match (&form.error, form.checking) {
        (_, true) => Line::from(Span::styled("checking with Simplicate…", Style::new().fg(ACCENT))),
        (Some(e), _) => Line::from(Span::styled(format!("✗ {e}"), Style::new().fg(Color::Red))),
        (None, _) => Line::raw(""),
    });
    lines.push(Line::raw(""));
    let hint = |k: &str, l: &str| {
        vec![
            Span::styled(format!(" {k} "), Style::new().fg(Color::Black).bg(Color::Gray)),
            Span::styled(format!(" {l}  "), Style::new().fg(DIM)),
        ]
    };
    let save_label = if form.complete() { "check & save" } else { "next" };
    let mut keys = [hint("⏎", save_label), hint("⇥", "field")].concat();
    if form.error.is_some() {
        keys.extend(hint("^S", "save unchecked"));
    }
    keys.extend(hint("esc", "quit"));
    lines.push(Line::from(keys));
    f.render_widget(Paragraph::new(lines).alignment(Alignment::Left), inner);

    // cursor in the focused field
    let fi = &form.fields[form.focus];
    let before: String = fi.text().chars().take(fi.cursor()).collect();
    let before_w = if form.focus == 2 { before.chars().count() } else { before.width() };
    f.set_cursor_position(Position { x: inner.x + (LABEL_W + before_w) as u16, y: inner.y + 3 + form.focus as u16 });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn renders_and_masks_secret() {
        let mut form = Form::default();
        form.fields[0].set("Jane Doe");
        form.fields[2].set("topsecret");
        form.focus = 1;
        assert_eq!(form.next_empty(), 1);
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| draw(f, &form, Path::new("/home/jane/.timesheet"))).unwrap();
        let buf = t.backend().buffer().clone();
        let s: String = (0..20).flat_map(|y| (0..80).map(move |x| (x, y))).map(|p| buf[p].symbol().to_string()).collect();
        assert!(s.contains("Jane Doe"));
        assert!(s.contains("•••••••••"));
        assert!(!s.contains("topsecret"));
        assert!(s.contains(DEFAULT_URL));
    }
}
