//! First-run setup: creates `~/.timesheet` when it is missing.
//!
//! Default: log in with your Simplicate account in the browser (OAuth). An
//! API key/secret is the alternative (Ctrl+K).

use crate::api::{Backend, HttpBackend};
use crate::config::{self, Auth, Config, DEFAULT_URL};
use crate::input::LineInput;
use crate::oauth;
use crate::t;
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
fn labels() -> [String; 2] {
    [t!("setup.api_key"), t!("setup.api_secret")]
}

fn hints() -> [String; 2] {
    [t!("setup.api_key_hint"), t!("setup.api_secret_hint")]
}

/// Width of the label column: the longest label (in this language), plus room.
fn label_w() -> usize {
    let mut all = labels().to_vec();
    all.extend(["Simplicate".to_string(), t!("setup.sign_in")]);
    all.iter().map(|l| l.width()).max().unwrap_or(0) + 3
}

#[derive(Default)]
pub struct Form {
    /// API key and secret (when `use_key`)
    pub fields: [LineInput; 2],
    pub focus: usize,
    pub error: Option<String>,
    pub checking: bool,
    /// API key/secret instead of the browser login
    pub use_key: bool,
    /// browser login in progress
    pub pending: Option<oauth::Pending>,
}

impl Form {
    fn values(&self) -> [String; 2] {
        self.fields.clone().map(|f| f.text().trim().to_string())
    }
    /// Fields in use: none for the browser login.
    fn count(&self) -> usize {
        if self.use_key { 2 } else { 0 }
    }
    fn complete(&self) -> bool {
        self.values().iter().take(self.count()).all(|v| !v.is_empty())
    }
    fn next_empty(&self) -> usize {
        let v = self.values();
        let n = self.count().max(1);
        (1..=n).map(|d| (self.focus + d) % n).find(|&i| v.get(i).is_some_and(String::is_empty)).unwrap_or(self.focus)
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
                        Some(how) => format!("  ✓ {}", t!("setup.link_copied", how = how)),
                        None => format!("  ✗ {}", t!("setup.no_clipboard")),
                    };
                    print_plain(&format!("{msg}\n"))?;
                    continue;
                }
                _ => continue,
            }
            form.pending = None;
            form.error = Some(t!("setup.login_cancelled"));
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
                return save(&form, path).map(Some);
            }
            KeyCode::Tab | KeyCode::Down if n > 0 => form.focus = (form.focus + 1) % n,
            KeyCode::BackTab | KeyCode::Up if n > 0 => form.focus = (form.focus + n - 1) % n,
            KeyCode::Enter if !form.complete() => form.focus = form.next_empty(),
            KeyCode::Enter if form.use_key => {
                if let Some(cfg) = verify_and_save(terminal, &mut form, path)? {
                    return Ok(Some(cfg));
                }
            }
            KeyCode::Enter => {
                form.error = None;
                // already logged in (e.g. a retry): just check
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
            // the browser login has no fields to type in
            _ if n == 0 => {}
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
        "\n  ◷ timesheet · {}\n\n           {}\n\n         {url}\n\n           c {}    esc {}        {}\n\n",
        t!("setup.login_title"),
        t!("setup.login_link_hint"),
        t!("setup.copy_link"),
        t!("setup.cancel"),
        t!("setup.waiting"),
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
    print_plain(&osc).ok().map(|_| "OSC 52")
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
        Ok(_) => save(form, path).map(Some),
        Err(e) => {
            form.error = Some(e);
            Ok(None)
        }
    }
}

fn cfg_from(form: &Form) -> Config {
    let [key, secret] = form.values();
    if form.use_key {
        Config { url: DEFAULT_URL.into(), key, secret, ..Default::default() }
    } else {
        Config { url: DEFAULT_URL.into(), oauth: true, ..Default::default() }
    }
}

/// Verify the credentials; returns who they belong to, as Simplicate knows it.
pub(crate) fn check(form: &Form) -> Result<String, String> {
    let cfg = cfg_from(form);
    let mut b = HttpBackend::new(cfg.clone(), true).map_err(|e| e.to_string())?;
    match b.current_employee() {
        Ok(e) => Ok(e.name),
        Err(e) => {
            let msg = format!("{e:#}");
            Err(if e.downcast_ref::<crate::api::KeyCannotIdentify>().is_some() {
                t!("setup.key_needs_mcp")
            } else if msg.contains("401") || msg.contains("403") {
                if form.use_key { t!("setup.key_rejected") } else { t!("setup.login_rejected") }
            } else {
                t!("setup.unreachable", error = msg)
            })
        }
    }
}

pub(crate) fn save(form: &Form, path: &Path) -> Result<Config> {
    let cfg = cfg_from(form);
    let auth = if cfg.oauth { Auth::OAuth } else { Auth::Key { key: &cfg.key, secret: &cfg.secret } };
    let text = config::initial_config(&cfg.url, auth);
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
        .title(Span::styled(format!(" ◷ timesheet · {} ", t!("setup.title")), Style::new().fg(ACCENT).bold()))
        .padding(Padding::new(2, 2, 1, 0));
    let inner = block.inner(r);
    f.render_widget(block, r);

    let label = |s: &str, focused: bool| {
        let st = if focused { Style::new().fg(ACCENT).bold() } else { Style::new() };
        Span::styled(format!("{s:<w$}", w = label_w()), st)
    };
    let mut lines = vec![
        Line::from(vec![
            Span::raw(format!("{} ", t!("setup.no_file_before"))),
            Span::styled(
                match dirs::home_dir().and_then(|h| path.strip_prefix(h).ok().map(|r| format!("~/{}", r.display()))) {
                    Some(p) => p,
                    None => path.display().to_string(),
                },
                Style::new().bold(),
            ),
            Span::raw(format!(" {}", t!("setup.no_file_after"))),
        ]),
        Line::raw(""),
        Line::from(vec![label("Simplicate", false), Span::styled(DEFAULT_URL, Style::new().fg(DIM))]),
    ];
    let labels = labels();
    for (i, value) in form.values().iter().enumerate().take(form.count()) {
        let text = form.fields[i].text();
        let shown = if i == 1 { "•".repeat(text.chars().count()) } else { text };
        let mark = if value.is_empty() { Span::raw("") } else { Span::styled("  ✓", Style::new().fg(Color::Green)) };
        lines.push(Line::from(vec![label(&labels[i], form.focus == i && form.pending.is_none()), Span::raw(shown), mark]));
    }
    if !form.use_key {
        lines.push(Line::from(vec![
            label(&t!("setup.sign_in"), false),
            Span::raw(t!("setup.sign_in_how")),
        ]));
    }
    lines.push(Line::raw(""));
    let hint = if form.use_key { hints()[form.focus.min(1)].clone() } else { t!("setup.who_from_login") };
    lines.push(Line::from(Span::styled(hint, Style::new().fg(DIM))));
    lines.push(Line::raw(""));
    lines.push(match (&form.pending, &form.error, form.checking) {
        (Some(_), _, _) => Line::from(Span::styled(t!("setup.waiting_browser"), Style::new().fg(ACCENT))),
        (_, _, true) => Line::from(Span::styled(t!("setup.checking"), Style::new().fg(ACCENT))),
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
        hint("esc", &t!("setup.cancel_login"))
    } else {
        let enter = match (form.complete(), form.use_key) {
            (false, _) => t!("setup.next"),
            (true, true) => t!("setup.check_save"),
            (true, false) => t!("setup.log_in"),
        };
        let mut keys = hint("⏎", &enter);
        if form.use_key {
            keys.extend(hint("⇥", &t!("setup.field")));
        }
        keys.extend(hint("^K", &if form.use_key { t!("setup.browser_login") } else { t!("setup.use_key") }));
        if form.use_key && form.error.is_some() {
            keys.extend(hint("^S", &t!("setup.save_unchecked")));
        }
        keys.extend(hint("esc", &t!("setup.quit")));
        keys
    };
    lines.push(Line::from(keys));
    f.render_widget(Paragraph::new(lines).alignment(Alignment::Left).wrap(Wrap { trim: false }), inner);

    // cursor in the focused field
    if form.pending.is_none() && form.use_key {
        let fi = &form.fields[form.focus];
        let before: String = fi.text().chars().take(fi.cursor()).collect();
        let before_w = if form.focus == 1 { before.chars().count() } else { before.width() };
        f.set_cursor_position(Position { x: inner.x + (label_w() + before_w) as u16, y: inner.y + 3 + form.focus as u16 });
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
        let form = Form::default();
        // nothing to fill in: who you are comes from the login
        assert!(form.complete());
        let s = screen(&form);
        assert!(s.contains("in the browser") && s.contains("log in"));
        assert!(!s.contains("API secret") && !s.contains("Your name"));
        let cfg = cfg_from(&form);
        assert!(cfg.oauth && cfg.user.is_empty());
    }

    #[test]
    fn key_mode_masks_secret() {
        let mut form = Form { use_key: true, ..Default::default() };
        form.fields[1].set("topsecret");
        form.focus = 1;
        assert_eq!(form.next_empty(), 0);
        assert!(!form.complete());
        let s = screen(&form);
        assert!(s.contains("•••••••••"));
        assert!(!s.contains("topsecret"));
        assert!(s.contains(DEFAULT_URL));
        assert!(!cfg_from(&form).oauth);
    }
}
