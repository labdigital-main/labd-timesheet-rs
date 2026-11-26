//! First-run setup: creates `~/.timesheet` when it is missing.
//!
//! Default: log in with your Simplicate account in the browser (OAuth). An
//! API key/secret is the alternative (Ctrl+K).

use crate::api::{Backend, HttpBackend};
use crate::config::{self, Auth, Config, DEFAULT_URL};
use crate::input::LineInput;
use crate::oauth;
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;
use ratatui::layout::{Alignment, Position, Rect};
use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph, Wrap};
use std::path::Path;
use std::time::Duration;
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
    /// API key/secret instead of the browser login
    pub use_key: bool,
    /// browser login in progress
    pub pending: Option<oauth::Pending>,
}

impl Form {
    fn values(&self) -> [String; 3] {
        self.fields.clone().map(|f| f.text().trim().to_string())
    }
    /// Fields in use: just the name for the browser login.
    fn count(&self) -> usize {
        if self.use_key { 3 } else { 1 }
    }
    fn complete(&self) -> bool {
        self.values().iter().take(self.count()).all(|v| !v.is_empty())
    }
    fn next_empty(&self) -> usize {
        let v = self.values();
        let n = self.count();
        (1..=n).map(|d| (self.focus + d) % n).find(|&i| v[i].is_empty()).unwrap_or(self.focus)
    }
}

/// Run the setup form. `None` when the user quits.
pub fn run(terminal: &mut DefaultTerminal, path: &Path) -> Result<Option<Config>> {
    let mut form = Form::default();
    loop {
        if form.pending.is_none() {
            terminal.draw(|f| draw(f, &form, path))?;
        }

        // browser login finished?
        if let Some(outcome) = form.pending.as_ref().and_then(|p| p.poll()) {
            form.pending = None;
            back_to_form(terminal)?;
            match outcome.and_then(|s| s.save(&oauth::Session::path())) {
                Ok(()) => {
                    if let Some(cfg) = verify_and_save(terminal, &mut form, path)? {
                        return Ok(Some(cfg));
                    }
                }
                Err(e) => form.error = Some(format!("{e:#}")),
            }
            continue;
        }
        if !event::poll(Duration::from_millis(100))? {
            continue;
        }
        let Event::Key(key) = event::read()? else { continue };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if let Some(p) = &form.pending {
            // waiting for the browser (on the plain screen): copy the link or cancel
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Char('c') if ctrl => {}
                KeyCode::Char('c') => {
                    let msg = match copy_to_clipboard(&p.url) {
                        Some(how) => format!("  ✓ link copied ({how})"),
                        None => "  ✗ no clipboard tool found — select the link above instead".into(),
                    };
                    print_plain(&format!("{msg}\n"))?;
                    continue;
                }
                _ => continue,
            }
            form.pending = None;
            form.error = Some("login cancelled".into());
            back_to_form(terminal)?;
            continue;
        }
        let n = form.count();
        let focus = form.focus;
        match key.code {
            KeyCode::Esc => return Ok(None),
            KeyCode::Char('c') if ctrl => return Ok(None),
            KeyCode::Char('k') if ctrl => {
                form.use_key = !form.use_key;
                form.focus = 0;
                form.error = None;
            }
            KeyCode::Char('s') if ctrl && form.use_key && form.complete() => {
                return save(&form, path, None).map(Some);
            }
            KeyCode::Tab | KeyCode::Down => form.focus = (form.focus + 1) % n,
            KeyCode::BackTab | KeyCode::Up => form.focus = (form.focus + n - 1) % n,
            KeyCode::Enter if !form.complete() => form.focus = form.next_empty(),
            KeyCode::Enter if form.use_key => {
                if let Some(cfg) = verify_and_save(terminal, &mut form, path)? {
                    return Ok(Some(cfg));
                }
            }
            KeyCode::Enter => {
                form.error = None;
                // already logged in (e.g. a retry after a wrong name): just check
                match ensure_login(&mut form) {
                    Ok(true) => {
                        if let Some(cfg) = verify_and_save(terminal, &mut form, path)? {
                            return Ok(Some(cfg));
                        }
                    }
                    Ok(false) => {
                        // browser login started: show the link where it can be copied
                        if let Some(p) = &form.pending {
                            show_login_link(&p.url)?;
                        }
                    }
                    Err(e) => form.error = Some(format!("{e:#}")),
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

/// Write `text` to the terminal in raw mode (`\n` -> `\r\n`).
fn print_plain(text: &str) -> Result<()> {
    use std::io::Write;
    let mut out = std::io::stdout();
    out.write_all(text.replace('\n', "\r\n").as_bytes())?;
    out.flush()?;
    Ok(())
}

/// While the browser login runs, leave the full-screen form and print the
/// link on the normal screen as one line: the terminal wraps it itself, so a
/// selection copies it whole (in the TUI it would pick up borders and breaks).
fn show_login_link(url: &str) -> Result<()> {
    crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen)?;
    print_plain(&format!(
        "\n  ◷ timesheet · log in to Simplicate\n\n         \x20 Your browser should show the Simplicate login. If it didn't, open this link:\n\n         {url}\n\n         \x20 c copy link    esc cancel        waiting for you to log in…\n\n"
    ))
}

/// Back to the full-screen form after the browser login.
fn back_to_form(terminal: &mut DefaultTerminal) -> Result<()> {
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    terminal.clear()?;
    Ok(())
}

/// Put `text` on the clipboard with the first tool that works; falls back to
/// the OSC 52 escape (many terminals support it, also over ssh). Returns how.
fn copy_to_clipboard(text: &str) -> Option<&'static str> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let tools: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
    };
    for (cmd, args) in tools {
        let Ok(mut child) = Command::new(cmd).args(*args).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
        else {
            continue;
        };
        let wrote = child.stdin.take().is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
        if wrote && child.wait().is_ok_and(|s| s.success()) {
            return Some(cmd);
        }
    }
    use base64::Engine;
    let osc = format!("\x1b]52;c;{}\x07", base64::engine::general_purpose::STANDARD.encode(text));
    print_plain(&osc).ok().map(|_| "via the terminal, if it supports OSC 52")
}

/// A usable stored login (refreshed if needed) -> `true`; else start the
/// browser login (`form.pending`) -> `false`. Never blocks on the browser.
pub(crate) fn ensure_login(form: &mut Form) -> Result<bool> {
    let http = crate::api::http_client()?;
    let origin = oauth::origin(DEFAULT_URL)?;
    let path = oauth::Session::path();
    let mut have = oauth::Session::load(&path, &origin);
    if let Some(s) = have.as_mut()
        && s.ensure_fresh(&http, &path)? == oauth::Fresh::Ready
    {
        return Ok(true);
    }
    form.pending = Some(oauth::start_login(&http, &origin, have.as_ref(), oauth::SIMPLICATE)?);
    Ok(false)
}

/// Check the name (and credentials) with Simplicate; on success write the config.
fn verify_and_save(terminal: &mut DefaultTerminal, form: &mut Form, path: &Path) -> Result<Option<Config>> {
    form.checking = true;
    form.error = None;
    terminal.draw(|f| draw(f, form, path))?;
    form.checking = false;
    match check(form) {
        Ok(name) => save(form, path, Some(&name)).map(Some),
        Err(e) => {
            form.error = Some(e);
            Ok(None)
        }
    }
}

fn cfg_from(form: &Form) -> Config {
    let [user, key, secret] = form.values();
    if form.use_key {
        Config { user, url: DEFAULT_URL.into(), key, secret, ..Default::default() }
    } else {
        Config { user, url: DEFAULT_URL.into(), oauth: true, ..Default::default() }
    }
}

/// Verify the credentials; returns the employee name as Simplicate knows it.
pub(crate) fn check(form: &Form) -> Result<String, String> {
    let cfg = cfg_from(form);
    let mut b = HttpBackend::new(cfg.clone(), true).map_err(|e| e.to_string())?;
    match b.employee(&cfg.user) {
        Ok(e) => Ok(if e.name.is_empty() { cfg.user } else { e.name }),
        Err(e) => {
            let msg = format!("{e:#}");
            Err(if msg.contains("401") || msg.contains("403") {
                if form.use_key { "Simplicate rejected the API key/secret".into() } else { "Simplicate rejected the login".into() }
            } else if msg.contains("no simplicate employee") {
                format!("no employee named “{}” in Simplicate — use your full name", cfg.user)
            } else {
                format!("could not reach Simplicate: {msg}")
            })
        }
    }
}

pub(crate) fn save(form: &Form, path: &Path, verified_name: Option<&str>) -> Result<Config> {
    let mut cfg = cfg_from(form);
    if let Some(n) = verified_name {
        cfg.user = n.to_string();
    }
    let auth = if cfg.oauth { Auth::OAuth } else { Auth::Key { key: &cfg.key, secret: &cfg.secret } };
    let text = config::initial_config(&cfg.user, &cfg.url, auth);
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
    let h = 19.min(area.height);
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
    for i in 0..form.count() {
        let text = form.fields[i].text();
        let shown = if i == 2 { "•".repeat(text.chars().count()) } else { text };
        let mark = if values[i].is_empty() { Span::raw("") } else { Span::styled("  ✓", Style::new().fg(Color::Green)) };
        lines.push(Line::from(vec![label(LABELS[i], form.focus == i && form.pending.is_none()), Span::raw(shown), mark]));
    }
    if !form.use_key {
        lines.push(Line::from(vec![
            label("Sign in", false),
            Span::raw("with your Simplicate account, in the browser"),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(HINTS[form.focus], Style::new().fg(DIM))));
    lines.push(Line::raw(""));
    lines.push(match (&form.pending, &form.error, form.checking) {
        (Some(_), _, _) => Line::from(Span::styled("waiting for you to log in in the browser…", Style::new().fg(ACCENT))),
        (_, _, true) => Line::from(Span::styled("checking with Simplicate…", Style::new().fg(ACCENT))),
        (_, Some(e), _) => Line::from(Span::styled(format!("✗ {e}"), Style::new().fg(Color::Red))),
        _ => Line::raw(""),
    });
    lines.push(Line::raw(""));
    let hint = |k: &str, l: &str| {
        vec![
            Span::styled(format!(" {k} "), Style::new().fg(Color::Black).bg(Color::Gray)),
            Span::styled(format!(" {l}  "), Style::new().fg(DIM)),
        ]
    };
    let keys = if form.pending.is_some() {
        hint("esc", "cancel login")
    } else {
        let enter = match (form.complete(), form.use_key) {
            (false, _) => "next",
            (true, true) => "check & save",
            (true, false) => "log in",
        };
        let mut keys = hint("⏎", enter);
        if form.use_key {
            keys.extend(hint("⇥", "field"));
        }
        keys.extend(hint("^K", if form.use_key { "browser login" } else { "use API key" }));
        if form.use_key && form.error.is_some() {
            keys.extend(hint("^S", "save unchecked"));
        }
        keys.extend(hint("esc", "quit"));
        keys
    };
    lines.push(Line::from(keys));
    f.render_widget(Paragraph::new(lines).alignment(Alignment::Left).wrap(Wrap { trim: false }), inner);

    // cursor in the focused field
    if form.pending.is_none() {
        let fi = &form.fields[form.focus];
        let before: String = fi.text().chars().take(fi.cursor()).collect();
        let before_w = if form.focus == 2 { before.chars().count() } else { before.width() };
        f.set_cursor_position(Position { x: inner.x + (LABEL_W + before_w) as u16, y: inner.y + 3 + form.focus as u16 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn screen(form: &Form) -> String {
        let mut t = Terminal::new(TestBackend::new(80, 22)).unwrap();
        t.draw(|f| draw(f, form, Path::new("/home/jane/.timesheet"))).unwrap();
        let buf = t.backend().buffer().clone();
        (0..22).flat_map(|y| (0..80).map(move |x| (x, y))).map(|p| buf[p].symbol().to_string()).collect()
    }

    #[test]
    fn browser_login_is_the_default() {
        let mut form = Form::default();
        form.fields[0].set("Jane Doe");
        assert!(form.complete());
        let s = screen(&form);
        assert!(s.contains("Jane Doe") && s.contains("in the browser") && s.contains("log in"));
        assert!(!s.contains("API secret"));
        assert!(cfg_from(&form).oauth);
    }

    #[test]
    fn key_mode_masks_secret() {
        let mut form = Form { use_key: true, ..Default::default() };
        form.fields[0].set("Jane Doe");
        form.fields[2].set("topsecret");
        form.focus = 1;
        assert_eq!(form.next_empty(), 1);
        assert!(!form.complete());
        let s = screen(&form);
        assert!(s.contains("Jane Doe"));
        assert!(s.contains("•••••••••"));
        assert!(!s.contains("topsecret"));
        assert!(s.contains(DEFAULT_URL));
        assert!(!cfg_from(&form).oauth);
    }
}
