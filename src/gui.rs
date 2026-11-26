//! The desktop window (the default: `timesheet`, and the Mac app): the same [`App`] as the
//! terminal UI, drawn with egui.
//!
//! Accessibility: every control is a real widget with a text label (exposed to
//! VoiceOver / Orca through AccessKit), everything works from the keyboard (Tab
//! moves focus, the terminal UI's shortcuts work with Cmd on macOS and Ctrl
//! elsewhere), nothing is told by colour alone, and the window follows the
//! system's light or dark mode.

use crate::app::{App, Balance, DAY_TARGET, Level, Mode};
use crate::hours::fmt_hm;
use crate::review::Status;
use crate::runtime::Runtime;
use anyhow::{Result, anyhow};
use chrono::{Datelike, Duration};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use eframe::egui::{self, Color32, Key, RichText};

/// Open the window: first-run setup and the Simplicate login happen in it too.
pub fn run(demo: bool, dry_run: bool) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Timesheet")
            .with_app_id("timesheet")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(std::sync::Arc::new(icon())),
        ..Default::default()
    };
    eframe::run_native(
        "Timesheet",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(theme());
            Gui::style(&cc.egui_ctx);
            #[cfg(target_os = "linux")]
            if theme() == egui::ThemePreference::System {
                follow_linux_theme(cc.egui_ctx.clone());
            }
            Ok(Box::new(Shell::new(demo, dry_run)))
        }),
    )
    .map_err(|e| anyhow!("cannot open the window: {e}"))
}

/// The app icon (also used for the Linux menu entry).
pub const ICON_PNG: &[u8] = include_bytes!("../packaging/icon-256.png");

fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(ICON_PNG).unwrap_or_default()
}

/// Light, dark, or (default) the system's choice; `TIMESHEET_THEME=light|dark` overrides it.
fn theme() -> egui::ThemePreference {
    match std::env::var("TIMESHEET_THEME").as_deref() {
        Ok("light") => egui::ThemePreference::Light,
        Ok("dark") => egui::ThemePreference::Dark,
        _ => egui::ThemePreference::System,
    }
}

struct Gui {
    app: App,
    rt: Runtime,
    /// the input field's text, kept in step with `app.input`
    line: String,
    /// `app.input` as last copied into `line`
    synced: String,
    /// the picker's filter field
    filter: String,
    focus_input: bool,
    /// the text style was set
    styled: bool,
    /// text typed while an entry is being logged, handed to the app afterwards
    held: bool,
}

/// Linux: follow the desktop's light/dark setting (the XDG desktop portal's
/// `org.freedesktop.appearance color-scheme`), which winit doesn't report on X11.
#[cfg(target_os = "linux")]
fn follow_linux_theme(ctx: egui::Context) {
    fn read(conn: &zbus::blocking::Connection) -> Option<egui::Theme> {
        let reply = conn
            .call_method(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                Some("org.freedesktop.portal.Settings"),
                "ReadOne",
                &("org.freedesktop.appearance", "color-scheme"),
            )
            .ok()?;
        let value: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
        let scheme = u32::try_from(&value).ok().or_else(|| match zbus::zvariant::Value::from(value) {
            // some portals wrap it in another variant
            zbus::zvariant::Value::Value(inner) => u32::try_from(&*inner).ok(),
            _ => None,
        })?;
        // 1: prefer dark, 2: prefer light, 0: no preference (light)
        Some(if scheme == 1 { egui::Theme::Dark } else { egui::Theme::Light })
    }
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let mut last = None;
        loop {
            if let Some(theme) = read(&conn)
                && last != Some(theme)
            {
                last = Some(theme);
                ctx.set_theme(theme);
                ctx.request_repaint();
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
}

// ---------------------------------------------------------------- startup

/// What the window shows before the timesheet itself.
enum Stage {
    Setup(Box<SetupView>),
    /// waiting for the Simplicate login in the browser
    Login { loaded: Box<crate::start::Loaded>, pending: crate::oauth::Pending },
    Failed(String),
    /// loading the config and checking the login, off the window's thread
    Connecting(std::sync::mpsc::Receiver<Connected>),
    /// setup: checking the name with Simplicate
    Checking(Box<SetupView>, std::sync::mpsc::Receiver<Result<String, String>>),
    Main(Box<Gui>),
}

/// What connecting found.
enum Connected {
    Ready(Box<crate::start::Loaded>),
    Login(Box<crate::start::Loaded>, crate::oauth::Pending),
    Failed(String),
}

struct Shell {
    stage: Stage,
    demo: bool,
    dry_run: bool,
}

#[derive(Default)]
struct SetupView {
    form: crate::setup::Form,
    key: String,
    secret: String,
}

impl Shell {
    fn new(demo: bool, dry_run: bool) -> Shell {
        let mut s = Shell { stage: Stage::Failed(String::new()), demo, dry_run };
        s.stage = if !demo && !crate::config::config_path().exists() { Stage::Setup(Box::default()) } else { s.connect() };
        s
    }

    /// Load the config and check the login on a thread (it may refresh over the network).
    fn connect(&self) -> Stage {
        let (demo, dry_run) = (self.demo, self.dry_run);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = match crate::start::load(demo, dry_run) {
                Err(e) => Connected::Failed(format!("{e:#}")),
                Ok(loaded) => match &loaded.conn {
                    crate::start::Conn::Http(b) if loaded.cfg.oauth => {
                        match b.needs_login().and_then(|need| if need { b.start_login().map(Some) } else { Ok(None) }) {
                            Ok(Some(pending)) => Connected::Login(Box::new(loaded), pending),
                            Ok(None) => Connected::Ready(Box::new(loaded)),
                            Err(e) => Connected::Failed(format!("{e:#}")),
                        }
                    }
                    _ => Connected::Ready(Box::new(loaded)),
                },
            };
            let _ = tx.send(outcome);
        });
        Stage::Connecting(rx)
    }
}

impl eframe::App for Shell {
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        if let Stage::Main(g) = &mut self.stage {
            return g.logic(ctx, frame);
        }
        // connecting or checking finished?
        if let Stage::Connecting(rx) = &self.stage
            && let Ok(c) = rx.try_recv()
        {
            self.stage = match c {
                Connected::Ready(loaded) => {
                    let (app, rt) = loaded.start();
                    Stage::Main(Box::new(Gui::new(app, rt)))
                }
                Connected::Login(loaded, pending) => Stage::Login { loaded, pending },
                Connected::Failed(e) => Stage::Failed(e),
            };
        }
        if let Stage::Checking(_, rx) = &self.stage
            && let Ok(result) = rx.try_recv()
            && let Stage::Checking(mut v, _) = std::mem::replace(&mut self.stage, Stage::Failed(String::new()))
        {
            self.stage = match result.and_then(|name| {
                crate::setup::save(&v.form, &crate::config::config_path()).map(|_| name).map_err(|e| format!("cannot write ~/.timesheet: {e:#}"))
            }) {
                Ok(_) => self.connect(),
                Err(e) => {
                    v.form.error = Some(e);
                    Stage::Setup(v)
                }
            };
        }
        // a browser login finished?
        let done = match &mut self.stage {
            Stage::Login { pending, .. } => pending.poll(),
            Stage::Setup(v) => v.form.pending.as_ref().and_then(|p| p.poll()),
            _ => None,
        };
        if let Some(outcome) = done {
            self.stage = match std::mem::replace(&mut self.stage, Stage::Failed(String::new())) {
                Stage::Login { loaded, .. } => {
                    let r = outcome.and_then(|s| match &loaded.conn {
                        crate::start::Conn::Http(b) => b.finish_login(s),
                        crate::start::Conn::Demo(_) => Ok(()),
                    });
                    match r {
                        Ok(()) => {
                            let (app, rt) = loaded.start();
                            Stage::Main(Box::new(Gui::new(app, rt)))
                        }
                        Err(e) => Stage::Failed(format!("Logging in to Simplicate failed: {e:#}")),
                    }
                }
                Stage::Setup(mut v) => {
                    v.form.pending = None;
                    match outcome.and_then(|s| s.save(&crate::oauth::Session::path())) {
                        Ok(()) => self.finish_setup(v),
                        Err(e) => {
                            v.form.error = Some(format!("{e:#}"));
                            Stage::Setup(v)
                        }
                    }
                }
                other => other,
            };
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(200));
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if let Stage::Main(g) = &mut self.stage {
            return g.ui(ui, frame);
        }
        let mut next = None;
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.set_max_width(560.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| match &mut self.stage {
                    Stage::Setup(v) => next = setup_view(ui, v),
                    Stage::Login { pending, .. } => {
                        ui.heading("Log in to Simplicate");
                        ui.add_space(8.0);
                        ui.label("Your browser has opened Simplicate's login page. Log in there; this window continues by itself.");
                        login_link(ui, &pending.url);
                        if ui.button("Quit").clicked() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                    Stage::Failed(msg) => {
                        ui.heading("Timesheet can't start");
                        ui.add_space(8.0);
                        ui.colored_label(tone(ui, Tone::Err), format!("Error: {msg}"));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui.button("Try again").clicked() {
                                next = Some(Next::Connect);
                            }
                            if ui.button("Quit").clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    }
                    Stage::Connecting(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Connecting to Simplicate…");
                        });
                    }
                    Stage::Checking(..) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Checking your name with Simplicate…");
                        });
                    }
                    Stage::Main(_) => {}
                });
            });
        });
        match next {
            Some(Next::Connect) => self.stage = self.connect(),
            Some(Next::Save) => {
                if let Stage::Setup(v) = std::mem::replace(&mut self.stage, Stage::Failed(String::new())) {
                    self.stage = self.finish_setup(v);
                }
            }
            None => {}
        }
    }
}

enum Next {
    Connect,
    Save,
}

impl Shell {
    /// Check the name with Simplicate (on a thread); then write `~/.timesheet` and connect.
    fn finish_setup(&self, v: Box<SetupView>) -> Stage {
        let mut form = crate::setup::Form { use_key: v.form.use_key, ..Default::default() };
        form.fields = v.form.fields.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::setup::check(&form));
        });
        Stage::Checking(v, rx)
    }
}

/// The login page's address, to open again or copy (the browser may not have opened).
fn login_link(ui: &mut egui::Ui, url: &str) {
    ui.add_space(8.0);
    ui.label("If the browser didn't open, open this link yourself:");
    let mut text = url.to_string();
    let label = ui.label(RichText::new("Login link").weak());
    ui.add(egui::TextEdit::multiline(&mut text).desired_rows(2).desired_width(f32::INFINITY).interactive(true)).labelled_by(label.id);
    ui.horizontal(|ui| {
        if ui.button("Open in browser").clicked() {
            crate::oauth::open_browser(url);
        }
        if ui.button("Copy link").clicked() {
            ui.ctx().copy_text(url.to_string());
        }
    });
    ui.add_space(8.0);
}

/// First run: who you are and how to log in; writes `~/.timesheet`.
fn setup_view(ui: &mut egui::Ui, v: &mut SetupView) -> Option<Next> {
    ui.heading("Welcome to Timesheet");
    ui.add_space(6.0);
    ui.label("Timesheet logs your hours in Simplicate. Connect it to your Simplicate account; who you are comes from there. The settings are saved in ~/.timesheet.");
    ui.add_space(12.0);
    if let Some(p) = &v.form.pending {
        ui.strong("Log in to Simplicate in your browser");
        ui.label("Your browser has opened Simplicate's login page. Log in there; this window continues by itself.");
        let url = p.url.clone();
        login_link(ui, &url);
        if ui.button("Cancel").clicked() {
            v.form.pending = None;
            v.form.error = Some("login cancelled".into());
        }
        return None;
    }
    ui.label("How to connect");
    ui.radio_value(&mut v.form.use_key, false, "Log in with my Simplicate account in the browser (recommended)");
    ui.radio_value(&mut v.form.use_key, true, "Use an API key and secret");
    if v.form.use_key {
        let l = ui.label("API key (with \"MCP usage\" enabled in Simplicate)");
        ui.add(egui::TextEdit::singleline(&mut v.key).desired_width(f32::INFINITY)).labelled_by(l.id);
        let l = ui.label("API secret");
        ui.add(egui::TextEdit::singleline(&mut v.secret).password(true).desired_width(f32::INFINITY)).labelled_by(l.id);
    }
    if let Some(e) = &v.form.error {
        ui.add_space(6.0);
        ui.colored_label(tone(ui, Tone::Err), format!("Error: {e}"));
    }
    ui.add_space(12.0);
    let ready = !v.form.use_key || (!v.key.trim().is_empty() && !v.secret.trim().is_empty());
    let go = ui.add_enabled(ready, egui::Button::new("Continue")).clicked();
    if !go {
        return None;
    }
    v.form.fields[0].set(v.key.trim());
    v.form.fields[1].set(v.secret.trim());
    v.form.error = None;
    if v.form.use_key {
        return Some(Next::Save);
    }
    match crate::setup::ensure_login(&mut v.form) {
        Ok(true) => Some(Next::Save),
        Ok(false) => None, // the browser login is pending
        Err(e) => {
            v.form.error = Some(format!("{e:#}"));
            None
        }
    }
}

// ---------------------------------------------------------------- timesheet

impl Gui {
    fn new(app: App, rt: Runtime) -> Gui {
        Gui { app, rt, line: String::new(), synced: String::new(), filter: String::new(), focus_input: true, styled: false, held: false }
    }

    /// Text a little larger than egui's default, for legibility.
    fn style(ctx: &egui::Context) {
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.style_mut_of(theme, |s| {
                // a little larger than egui's default, for legibility
                for (style, font) in s.text_styles.iter_mut() {
                    font.size = match style {
                        egui::TextStyle::Heading => 20.0,
                        egui::TextStyle::Small => 12.0,
                        _ => 15.0,
                    };
                }
                // outline controls at rest, so empty text fields stand out from the background
                let edge = if theme == egui::Theme::Light { Color32::from_gray(140) } else { Color32::from_gray(110) };
                s.visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, edge);
                // body text at 7:1 or more
                s.visuals.widgets.noninteractive.fg_stroke.color =
                    if theme == egui::Theme::Light { Color32::from_gray(30) } else { Color32::from_gray(220) };
                // dimmed text (hints, "not planned", the preview) still readable: at least 4.5:1
                s.visuals.weak_text_color = Some(if theme == egui::Theme::Light { Color32::from_gray(95) } else { Color32::from_gray(160) });
            });
        }
    }
}

/// Colours that keep enough contrast in both themes.
fn tone(ui: &egui::Ui, kind: Tone) -> Color32 {
    let dark = ui.visuals().dark_mode;
    match (kind, dark) {
        (Tone::Ok, true) => Color32::from_rgb(110, 210, 120),
        (Tone::Ok, false) => Color32::from_rgb(20, 120, 40),
        (Tone::Warn, true) => Color32::from_rgb(240, 200, 90),
        (Tone::Warn, false) => Color32::from_rgb(150, 95, 0),
        (Tone::Err, true) => Color32::from_rgb(255, 120, 110),
        (Tone::Err, false) => Color32::from_rgb(180, 30, 30),
        (Tone::Leave, true) => Color32::from_rgb(220, 140, 230),
        (Tone::Leave, false) => Color32::from_rgb(130, 40, 140),
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Ok,
    Warn,
    Err,
    Leave,
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

impl eframe::App for Gui {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.styled {
            Gui::style(ctx);
            self.styled = true;
        }
        self.rt.pump(&mut self.app);
        self.shortcuts(ctx);
        self.rt.pump(&mut self.app);
        if self.app.quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // the background threads don't wake the window: look for their answers,
        // often while something is in progress
        let busy = self.app.busy.is_some()
            || self.app.draft.is_some()
            || !self.app.inflight.is_empty()
            || self.app.want_review.is_some()
            || self.app.jira.values().any(|t| matches!(t, crate::app::JiraTitle::Pending(_)));
        ctx.request_repaint_after(std::time::Duration::from_millis(if busy { 100 } else { 1000 }));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // app -> field (cleared after logging, filled for editing)
        let text = self.app.input.text();
        if text != self.synced {
            if self.held {
                // typed while an entry was posting: keep it (the app cleared its copy)
                self.app.input.set(&self.line);
                self.synced = self.line.clone();
                self.held = false;
            } else {
                self.line = text.clone();
                self.synced = text;
                self.focus_input = true;
            }
        } else if self.held && self.app.draft.is_none() {
            self.app.input.set(&self.line);
            self.synced = self.line.clone();
            self.held = false;
        }

        egui::Panel::top("header").show(ui, |ui| self.header(ui));
        egui::Panel::bottom("input").show(ui, |ui| self.input(ui));
        if self.app.panel {
            egui::Panel::right("week_panel").resizable(true).default_size(300.0).min_size(240.0).show(ui, |ui| self.week_panel(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| {
            self.week(ui);
            ui.separator();
            self.day(ui);
        });
        self.dialogs(ui.ctx());
    }
}

impl Gui {
    // ------------------------------------------------------------ keyboard

    /// The terminal UI's shortcuts, with Cmd on macOS (Ctrl elsewhere).
    fn shortcuts(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        let typing = ctx.memory(|m| m.focused()).is_some_and(|id| id == egui::Id::unique("entry_line") || id == egui::Id::unique("picker_filter"));
        let modal = !matches!(self.app.mode, Mode::Normal);
        for ev in events {
            let egui::Event::Key { key: k, pressed: true, modifiers, .. } = ev else { continue };
            let cmd = modifiers.command;
            let mapped = match k {
                Key::P if cmd => Some(ctrl('p')),
                Key::O if cmd => Some(ctrl('o')),
                Key::T if cmd => Some(ctrl('t')),
                Key::R if cmd => Some(ctrl('r')),
                Key::E if cmd => Some(ctrl('e')),
                Key::D if cmd => Some(ctrl('d')),
                Key::F1 => Some(key(KeyCode::F(1))),
                Key::F2 => Some(key(KeyCode::F(2))),
                Key::PageUp if !modal && modifiers.shift => Some(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)),
                Key::PageDown if !modal && modifiers.shift => Some(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)),
                Key::PageUp if !modal => Some(key(KeyCode::PageUp)),
                Key::PageDown if !modal => Some(key(KeyCode::PageDown)),
                Key::ArrowUp if modal => Some(key(KeyCode::Up)),
                Key::ArrowDown if modal => Some(key(KeyCode::Down)),
                // Enter in a dialog: unless a button has focus (it handles Enter itself)
                Key::Enter if modal && (typing || ctx.memory(|m| m.focused()).is_none()) => Some(key(KeyCode::Enter)),
                // single-key answers in the review and questions
                Key::Y | Key::N | Key::E if !cmd && matches!(self.app.mode, Mode::Review | Mode::Ask(_) | Mode::ConfirmDelete(_)) => {
                    let c = match k {
                        Key::Y => 'y',
                        Key::N => 'n',
                        _ => 'e',
                    };
                    Some(key(KeyCode::Char(c)))
                }
                _ => None,
            };
            if let Some(ev) = mapped {
                self.app.on_key(ev);
            }
        }
    }

    // ------------------------------------------------------------ header

    fn header(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.heading("Timesheet");
            match &self.app.employee {
                Some(e) => ui.label(&e.name),
                None if self.app.init_error => ui.colored_label(tone(ui, Tone::Err), "offline: press Refresh to retry"),
                None => ui.label("connecting…"),
            };
            if self.app.dry_run {
                ui.label(RichText::new(" DRY-RUN: nothing is saved ").strong().background_color(tone(ui, Tone::Warn)).color(Color32::BLACK));
            }
            ui.separator();
            let date = self.app.date;
            if ui.button("Previous day").on_hover_text("Page Up").clicked() {
                self.app.set_date(date - Duration::days(1));
            }
            if ui.button("Today").on_hover_text(shortcut("T")).clicked() {
                self.app.set_date(self.app.today);
            }
            let next = ui.add_enabled(date < self.app.today, egui::Button::new("Next day")).on_hover_text("Page Down");
            if next.clicked() {
                self.app.set_date(date + Duration::days(1));
            }
            ui.separator();
            if ui.button("Planned…").on_hover_text(format!("Book what's planned for the day ({})", shortcut("P"))).clicked() {
                self.app.on_key(ctrl('p'));
            }
            if ui.button("Calendar…").on_hover_text(format!("Book the day's Outlook meetings ({})", shortcut("O"))).clicked() {
                self.app.on_key(ctrl('o'));
            }
            if ui.button("Refresh").on_hover_text(shortcut("R")).clicked() {
                self.app.on_key(ctrl('r'));
            }
            let panel = if self.app.panel { "Hide week panel" } else { "Show week panel" };
            if ui.button(panel).on_hover_text("F2").clicked() {
                self.app.panel = !self.app.panel;
            }
            if ui.button("Help").on_hover_text("F1").clicked() {
                self.app.mode = Mode::Help;
            }
        });
        ui.add_space(4.0);
    }

    // ------------------------------------------------------------ week

    fn week(&mut self, ui: &mut egui::Ui) {
        let monday = self.app.monday();
        let total: f64 = self.app.week_hours().map(|w| w.iter().map(|h| h.hours).sum()).unwrap_or(0.0);
        ui.horizontal(|ui| {
            ui.heading(format!("Week {}", self.app.date.iso_week().week()));
            ui.label(format!("{} of {} booked", fmt_hm(total), fmt_hm(DAY_TARGET * 5.0)));
            if self.app.loading_week() {
                ui.spinner();
            }
        });
        ui.columns(7, |cols| {
            for (i, col) in cols.iter_mut().enumerate() {
                let d = monday + Duration::days(i as i64);
                let (work, leave) = self.day_totals(d);
                let hours = work + leave;
                let future = d > self.app.today;
                let label = format!("{}\n{}", d.format("%a %-d"), if hours > 0.0 { fmt_hm(hours) } else { "–".into() });
                let resp = col.add_enabled(!future, egui::Button::selectable(d == self.app.date, label).min_size(egui::vec2(col.available_width(), 44.0)));
                let resp = resp.on_hover_text(format!("{}: {} logged", d.format("%A %-d %B"), fmt_hm(hours)));
                if resp.clicked() {
                    self.app.set_date(d);
                }
                if d.weekday().number_from_monday() <= 5 || hours > 0.0 {
                    let frac = (hours / DAY_TARGET).min(1.0) as f32;
                    let mut bar = egui::ProgressBar::new(frac).desired_height(6.0);
                    if hours >= DAY_TARGET - 0.01 {
                        bar = bar.fill(tone(col, Tone::Ok));
                    }
                    col.add(bar);
                }
            }
        });
    }

    fn day_totals(&self, d: chrono::NaiveDate) -> (f64, f64) {
        let mut work = 0.0;
        let mut leave = 0.0;
        for h in self.app.day_entries_on(d) {
            if h.is_leave() { leave += h.hours } else { work += h.hours }
        }
        (work, leave)
    }

    // ------------------------------------------------------------ day

    fn day(&mut self, ui: &mut egui::Ui) {
        let (work, leave) = self.day_totals(self.app.date);
        let total = work + leave;
        ui.horizontal(|ui| {
            ui.heading(self.app.date.format("%A %-d %B").to_string());
            if total >= DAY_TARGET - 0.01 {
                ui.colored_label(tone(ui, Tone::Ok), format!("{} logged: day complete", fmt_hm(total)));
            } else {
                ui.label(format!("{} logged · {} to go", fmt_hm(total), fmt_hm(DAY_TARGET - total)));
            }
        });
        let entries: Vec<_> = self.app.day_entries().into_iter().cloned().collect();
        if entries.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Nothing logged on this day yet.").weak());
            return;
        }
        let mut clicked = None;
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            egui::Grid::new("entries").num_columns(5).striped(true).spacing([16.0, 6.0]).show(ui, |ui| {
                ui.strong("Hours");
                ui.strong("Tag");
                ui.strong("Project › service › type");
                ui.strong("Note");
                ui.label("");
                ui.end_row();
                for (i, h) in entries.iter().enumerate() {
                    let selected = self.app.selected == Some(i);
                    let (tag, note) = h.tag_and_summary().unwrap_or_default();
                    let what_short = format!("{} {} {}", fmt_hm(h.hours), if tag.is_empty() { h.project_name().to_string() } else { tag.clone() }, note);
                    let hours = ui.add(egui::Button::selectable(selected, fmt_hm(h.hours)));
                    let hours = hours.on_hover_text(format!("Select the entry {what_short}"));
                    if hours.clicked() {
                        clicked = Some(i);
                    }
                    ui.label(tag);
                    let mut what = format!("{} › {} › {}", h.project_name(), h.service_name(), h.type_label());
                    if h.billable == Some(true) {
                        what.push_str("  (billable)");
                    }
                    if h.is_leave() {
                        ui.colored_label(tone(ui, Tone::Leave), format!("{what}  (leave)"));
                    } else {
                        ui.label(what);
                    }
                    ui.label(if note.is_empty() { h.note.clone() } else { note });
                    ui.horizontal(|ui| {
                        if h.editable() {
                            if ui.small_button("Edit").on_hover_text(format!("Edit the entry {what_short} ({})", shortcut("E"))).clicked() {
                                self.app.selected = Some(i);
                                self.app.on_key(ctrl('e'));
                            }
                            if ui.small_button("Delete").on_hover_text(format!("Delete the entry {what_short} ({})", shortcut("D"))).clicked() {
                                self.app.selected = Some(i);
                                self.app.on_key(ctrl('d'));
                            }
                        } else {
                            ui.label(RichText::new("locked").weak());
                        }
                    });
                    ui.end_row();
                }
            });
        });
        if let Some(i) = clicked {
            self.app.selected = if self.app.selected == Some(i) { None } else { Some(i) };
        }
    }

    // ------------------------------------------------------------ input

    fn input(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        let label = ui.label(RichText::new("Log hours: tag hours [note]").strong());
        let mut submit = false;
        let mut alt = false;
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.line)
                .id(egui::Id::unique("entry_line"))
                .hint_text("e.g. rensa 1.30 api work")
                .desired_width(ui.available_width() - 90.0);
            let resp = ui.add(edit).labelled_by(label.id);
            if self.focus_input && matches!(self.app.mode, Mode::Normal) {
                resp.request_focus();
                self.focus_input = false;
            }
            if resp.changed() && self.app.draft.is_some() {
                self.held = true;
            } else if resp.changed() {
                let space = self.line.ends_with(' ') || self.line.ends_with('/');
                self.app.input.set(&self.line);
                self.synced = self.line.clone();
                self.app.dd_sel = None;
                if space {
                    self.app.prefetch();
                }
            }
            if resp.has_focus() {
                let (up, down, tab) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown), i.key_pressed(Key::Tab)));
                if up || down {
                    self.app.on_key(key(if up { KeyCode::Up } else { KeyCode::Down }));
                }
                // Tab completes while suggestions are shown; otherwise it moves focus as usual
                if tab && !self.app.dropdown().is_empty() {
                    self.app.on_key(key(KeyCode::Tab));
                    self.focus_input = true;
                }
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                // Alt+Enter: choose project, service and type again (like `tag!`)
                alt = ui.input(|i| i.modifiers.alt);
                submit = true;
                self.focus_input = true;
            }
            if ui.button("Log").on_hover_text("Enter").clicked() {
                submit = true;
            }
        });
        if submit && matches!(self.app.mode, Mode::Normal) {
            let mods = if alt { KeyModifiers::ALT } else { KeyModifiers::NONE };
            self.app.on_key(KeyEvent::new(KeyCode::Enter, mods));
        }

        // suggestions while typing the tag
        let dd = self.app.dropdown();
        if !dd.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Suggestions:").weak());
                for (i, c) in dd.iter().enumerate() {
                    let text = plain(&if c.detail.is_empty() { c.label.clone() } else { format!("{} — {}", c.label, c.detail) });
                    if ui.add(egui::Button::selectable(self.app.dd_sel == Some(i), text)).clicked() {
                        self.app.accept(c.clone());
                        self.focus_input = true;
                    }
                }
            });
        }

        // what the entry will be logged as (same words as the terminal UI)
        let preview: String = match &self.app.busy {
            Some(b) => plain(&format!("{b}…")),
            None => plain(&crate::ui::preview_line(&self.app).spans.iter().map(|s| s.content.as_ref()).collect::<String>()),
        };
        let mut cancel = false;
        ui.horizontal(|ui| {
            if self.app.busy.is_some() {
                ui.spinner();
            }
            ui.label(RichText::new(preview).weak());
            // stop a booking in progress, or waiting for the planning or calendar
            if (self.app.draft.is_some() && !self.app.inflight.contains("post")) || self.app.want_review.is_some() {
                cancel = ui.button("Cancel").on_hover_text("Stop what's in progress").clicked();
            }
        });
        if cancel {
            // Esc cancels these (and only these, so it never quits here)
            self.app.on_key(key(KeyCode::Esc));
        }

        // a Jira or Outlook login waiting in the browser: its page, to open again or copy
        if let Some((service, url)) = self.app.login_link.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("Log in to {service} in your browser to continue."));
                if ui.button(format!("Open {service} login page")).clicked() {
                    crate::oauth::open_browser(&url);
                }
                if ui.button(format!("Copy {service} login link")).clicked() {
                    ui.ctx().copy_text(url.clone());
                }
                if ui.button("Dismiss").on_hover_text("Hide this; the login keeps waiting").clicked() {
                    self.app.login_link = None;
                }
            });
        }

        // messages: icon and words, not colour alone
        if let Some(t) = &self.app.toast
            && t.at.elapsed().as_secs() < if t.level == Level::Error { 10 } else { 5 }
        {
            let (icon, c) = match t.level {
                Level::Info => ("", ui.visuals().text_color()),
                Level::Success => ("Done: ", tone(ui, Tone::Ok)),
                Level::Error => ("Error: ", tone(ui, Tone::Err)),
            };
            let text = plain(&t.text);
            let text = text.split(" (or quit and run").next().unwrap_or(&text);
            let text = text.split(" — run `timesheet").next().unwrap_or(text).to_string();
            ui.colored_label(c, format!("{icon}{text}"));
        } else {
            ui.label(" ");
        }
        ui.add_space(4.0);
    }

    // ------------------------------------------------------------ week panel

    fn week_panel(&mut self, ui: &mut egui::Ui) {
        let b = self.app.week_breakdown();
        ui.add_space(4.0);
        ui.heading(format!("Week {} by project", self.app.date.iso_week().week()));
        ui.label(RichText::new("Booked against planned in Simplicate").weak());
        ui.add_space(6.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            if b.rows.is_empty() {
                ui.label(RichText::new("Nothing booked yet.").weak());
            }
            for r in &b.rows {
                ui.label(RichText::new(&r.name).strong());
                let (status, t) = match (r.balance(), r.planned) {
                    (Balance::NotPlanned, _) => ("not planned".to_string(), None),
                    (Balance::OnPlan, _) => ("on plan".to_string(), Some(Tone::Ok)),
                    (Balance::Under, Some(p)) => (format!("under by {}", fmt_hm(p - r.booked)), Some(Tone::Warn)),
                    (Balance::Over, Some(p)) => (format!("over by {}", fmt_hm(r.booked - p)), Some(Tone::Err)),
                    _ => (String::new(), None),
                };
                let numbers = match r.planned {
                    Some(p) => format!("{} of {} planned", fmt_hm(r.booked), fmt_hm(p)),
                    None => format!("{} booked", fmt_hm(r.booked)),
                };
                ui.horizontal(|ui| {
                    ui.label(numbers);
                    match t {
                        Some(t) => ui.colored_label(tone(ui, t), status),
                        None => ui.label(RichText::new(status).weak()),
                    };
                });
                if let Some(p) = r.planned.filter(|p| *p > 0.0) {
                    ui.add(egui::ProgressBar::new((r.booked / p).min(1.0) as f32).desired_height(5.0));
                }
                ui.add_space(6.0);
            }
        });
        ui.separator();
        for (label, h) in &b.leave {
            ui.colored_label(tone(ui, Tone::Leave), format!("{label}: {}", fmt_hm(*h)));
        }
        let target = DAY_TARGET * 5.0;
        ui.label(RichText::new(format!("Booked: {} of {}", fmt_hm(b.booked), fmt_hm(target))).strong());
        let planned = match (b.planned, b.planning_failed) {
            (Some(p), _) => format!("Planned: {}", fmt_hm(p)),
            (None, true) => "Planned: unavailable".to_string(),
            (None, false) => "Planned: loading…".to_string(),
        };
        ui.label(planned);
    }

    // ------------------------------------------------------------ dialogs

    fn dialogs(&mut self, ctx: &egui::Context) {
        match self.app.mode.clone() {
            Mode::Normal => {}
            Mode::Help => {
                let r = egui::Modal::new(egui::Id::unique("help")).show(ctx, |ui| {
                    ui.heading("Keyboard");
                    let rows = [
                        ("Enter", "log the entry in the input field"),
                        ("tag! … / Alt+Enter", "choose project, service and type again"),
                        ("tag/service …", "log on a specific service, e.g. rensa/hosting 1"),
                        ("Up / Down, Tab", "pick a suggestion while typing the tag"),
                        (&shortcut("P"), "book what's planned for the day"),
                        (&shortcut("O"), "book the day's Outlook meetings"),
                        ("Page Up / Page Down", "previous / next day"),
                        ("Shift+Page Up / Down", "previous / next week"),
                        (&shortcut("T"), "today"),
                        (&shortcut("E"), "edit the selected entry"),
                        (&shortcut("D"), "delete the selected entry"),
                        (&shortcut("R"), "refresh from Simplicate"),
                        ("F2", "show or hide the week panel"),
                        ("Tab / Shift+Tab", "move between controls"),
                    ];
                    egui::Grid::new("help_keys").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                        for (k, d) in rows {
                            ui.strong(k);
                            ui.label(d);
                            ui.end_row();
                        }
                    });
                    ui.add_space(8.0);
                    ui.label("Hours: 1 · 1.30 / 1:30 / 1h30 · .20 / 20 / 20m (minutes) · 90m");
                    ui.add_space(8.0);
                    ui.button("Close").clicked()
                });
                if r.inner || r.should_close() {
                    self.app.mode = Mode::Normal;
                }
            }
            Mode::ConfirmDelete(h) => {
                let r = egui::Modal::new(egui::Id::unique("confirm_delete")).show(ctx, |ui| {
                    ui.heading("Delete this entry?");
                    ui.label(format!("{}  {}", fmt_hm(h.hours), h.project_name()));
                    ui.label(RichText::new(&h.note).weak());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let del = ui.button(RichText::new("Delete").color(tone(ui, Tone::Err))).clicked();
                        let keep = ui.button("Keep").clicked();
                        (del, keep)
                    })
                    .inner
                });
                let (del, keep) = r.inner;
                if del {
                    self.app.on_key(key(KeyCode::Char('y')));
                } else if keep || r.should_close() {
                    self.app.on_key(key(KeyCode::Char('n')));
                }
            }
            Mode::Ask(a) => {
                let r = egui::Modal::new(egui::Id::unique("ask")).show(ctx, |ui| {
                    ui.heading("Remember?");
                    ui.label(plain(&a.question()));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| (ui.button("Yes").clicked(), ui.button("No").clicked())).inner
                });
                let (yes, no) = r.inner;
                if yes {
                    self.app.on_key(key(KeyCode::Char('y')));
                } else if no || r.should_close() {
                    self.app.on_key(key(KeyCode::Char('n')));
                }
            }
            Mode::Review => self.review_dialog(ctx),
            Mode::Picker(p) => self.picker_dialog(ctx, p),
        }
    }

    fn review_dialog(&mut self, ctx: &egui::Context) {
        let Some(rv) = self.app.review.clone() else { return };
        enum Act {
            Select(usize),
            Book,
            Skip,
            Edit,
            Close,
        }
        let mut act = None;
        let r = egui::Modal::new(egui::Id::unique("review")).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.heading(rv.title().trim());
            ui.label(RichText::new("Book or skip each one. Nothing is logged until you choose Book.").weak());
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for (i, it) in rv.items.iter().enumerate() {
                    let state = match it.status {
                        Status::Open => "",
                        Status::Booked => "Booked: ",
                        Status::Skipped => "Skipped: ",
                    };
                    let text = plain(&format!("{state}{}  {}\n{}", fmt_hm(it.hours), it.label, it.detail));
                    let resp = ui.add(egui::Button::selectable(rv.selected == i, text).min_size(egui::vec2(ui.available_width(), 0.0)));
                    if resp.clicked() {
                        act = Some(Act::Select(i));
                    }
                    if resp.double_clicked() {
                        act = Some(Act::Book);
                    }
                }
            });
            ui.add_space(8.0);
            let open = rv.items.get(rv.selected).is_some_and(|i| i.status == Status::Open);
            ui.horizontal(|ui| {
                if ui.add_enabled(open, egui::Button::new("Book")).on_hover_text("Enter or Y").clicked() {
                    act = Some(Act::Book);
                }
                if ui.add_enabled(open, egui::Button::new("Skip")).on_hover_text("N").clicked() {
                    act = Some(Act::Skip);
                }
                if ui.add_enabled(open, egui::Button::new("Edit first")).on_hover_text("E: put it in the input field to change it").clicked() {
                    act = Some(Act::Edit);
                }
                if ui.button("Close").on_hover_text("Esc").clicked() {
                    act = Some(Act::Close);
                }
            });
        });
        if r.should_close() && act.is_none() {
            act = Some(Act::Close);
        }
        match act {
            Some(Act::Select(i)) => {
                if let Some(r) = self.app.review.as_mut() {
                    r.selected = i;
                }
            }
            Some(Act::Book) => self.app.on_key(key(KeyCode::Enter)),
            Some(Act::Skip) => self.app.on_key(key(KeyCode::Char('n'))),
            Some(Act::Edit) => self.app.on_key(key(KeyCode::Char('e'))),
            Some(Act::Close) => self.app.on_key(key(KeyCode::Esc)),
            None => {}
        }
    }

    fn picker_dialog(&mut self, ctx: &egui::Context, p: crate::app::Picker) {
        // picker filter field <-> app
        let filter_now = p.filter.text();
        if filter_now != self.filter && !ctx.memory(|m| m.has_focus(egui::Id::unique("picker_filter"))) {
            self.filter = filter_now;
        }
        let mut choose = None;
        let mut cancel = false;
        let r = egui::Modal::new(egui::Id::unique("picker")).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.heading(plain(&p.title));
            let label = ui.label(format!("Search {}:", p.subtitle));
            let resp = ui.add(egui::TextEdit::singleline(&mut self.filter).id(egui::Id::unique("picker_filter")).desired_width(f32::INFINITY)).labelled_by(label.id);
            if !resp.has_focus() && ui.memory(|m| m.focused().is_none()) {
                resp.request_focus();
            }
            ui.label(RichText::new(format!("{} of {} shown. Up and Down to move, Enter to choose.", p.visible.len(), p.items.len())).weak());
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                for (n, &i) in p.visible.iter().enumerate() {
                    let it = &p.items[i];
                    let mut text = plain(&it.label);
                    match it.badge {
                        Some(true) => text.push_str("  (billable)"),
                        Some(false) => text.push_str("  (not billable)"),
                        None => {}
                    }
                    if !it.detail.is_empty() {
                        text.push_str(&format!(" — {}", plain(&it.detail)));
                    }
                    let resp = ui.add(egui::Button::selectable(n == p.selected, text).min_size(egui::vec2(ui.available_width(), 0.0)));
                    if n == p.selected {
                        resp.scroll_to_me(None);
                    }
                    if resp.clicked() {
                        choose = Some(n);
                    }
                }
            });
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!p.visible.is_empty(), egui::Button::new("Choose")).clicked() {
                    choose = Some(p.selected);
                }
                if ui.button("Cancel").clicked() {
                    cancel = true;
                }
            });
        });
        // filter typed here -> app's picker
        if let Mode::Picker(ap) = &mut self.app.mode
            && ap.filter.text() != self.filter
        {
            ap.filter.set(&self.filter);
            ap.refilter();
        }
        if let Some(n) = choose {
            if let Mode::Picker(ap) = &mut self.app.mode {
                ap.selected = n;
            }
            self.app.on_key(key(KeyCode::Enter));
        } else if cancel || r.should_close() {
            self.app.on_key(key(KeyCode::Esc));
        }
        if !matches!(self.app.mode, Mode::Picker(_)) {
            self.filter.clear();
        }
    }
}

/// The terminal UI's symbols in words, for fonts without them and for screen readers.
fn plain(text: &str) -> String {
    text.replace("⇥ ", "Tab: ")
        .replace("⇥", "Tab")
        .replace("● ", "billable: ")
        .replace("○ ", "")
        .replace("✗ ", "Error: ")
        .replace("✓", "")
        .replace("↻", "(recurring)")
        .replace("›", ">")
        .replace(" → ", " on ")
        .replace("→ ", "on ")
        .replace("→", "on")
        .replace("⏎", "Enter")
}

/// `Cmd+X` on macOS, `Ctrl+X` elsewhere: in words, as egui's font has no `⌘`
/// (and screen readers say it better).
fn shortcut(k: &str) -> String {
    shortcut_on(cfg!(target_os = "macos"), k)
}

fn shortcut_on(mac: bool, k: &str) -> String {
    if mac { format!("Cmd+{k}") } else { format!("Ctrl+{k}") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FakeBackend;
    use crate::cache::Cache;
    use crate::config::Config;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    fn harness() -> Harness<'static, Gui> {
        let mut b = FakeBackend::demo();
        b.delay = None;
        let cfg = Config { user: "Demo User".into(), ..Default::default() };
        let mut app = App::new(cfg.clone(), Cache::default(), chrono::Local::now().date_naive());
        let rt = Runtime::start(&mut app, Box::new(b), cfg, true, false);
        let mut h = Harness::builder().with_size(egui::vec2(1200.0, 800.0)).build_eframe(|_| Gui::new(app, rt));
        wait(&mut h, "connected", |g| g.app.employee.is_some() && g.app.week_hours().is_some());
        h
    }

    /// Step the window until `done` (the threads answer asynchronously).
    fn wait(h: &mut Harness<'static, Gui>, what: &str, done: impl Fn(&Gui) -> bool) {
        for _ in 0..300 {
            h.step();
            if done(h.state()) {
                settle(h);
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("timed out waiting for: {what}");
    }

    /// New windows and dialogs take a frame or two to appear (egui sizes them first).
    fn settle<S>(h: &mut Harness<'static, S>) {
        for _ in 0..3 {
            h.step();
        }
    }

    fn toast(g: &Gui) -> String {
        g.app.toast.as_ref().map(|t| t.text.clone()).unwrap_or_default()
    }

    #[test]
    fn every_control_has_an_accessible_name() {
        let mut h = harness();
        h.check_accessibility();
        // the dialogs too
        h.get_by_label("Help").click();
        settle(&mut h);
        h.check_accessibility();
        h.get_by_label("Close").click();
        settle(&mut h);
        h.get_by_label("Planned…").click();
        wait(&mut h, "planning review", |g| matches!(g.app.mode, Mode::Review));
        h.check_accessibility();
    }

    #[test]
    fn every_dialog_has_accessible_names() {
        let mut h = harness();
        // suggestions while typing a tag
        let field = h.get_by_label("Log hours: tag hours [note]");
        field.focus();
        field.type_text("re");
        settle(&mut h);
        assert!(!h.state().app.dropdown().is_empty());
        h.check_accessibility();
        h.state_mut().app.input.clear();
        settle(&mut h);

        // delete confirmation
        h.get_by_label("Delete").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::ConfirmDelete(_)));
        h.check_accessibility();
        h.get_by_label("Keep").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::Normal));

        // calendar review, the project search and the remember question
        h.get_by_label("Calendar…").click();
        wait(&mut h, "calendar review", |g| matches!(g.app.mode, Mode::Review));
        h.check_accessibility();
        h.get_by_label_contains("Weekly team sync").click();
        settle(&mut h);
        h.get_by_label("Book").click();
        wait(&mut h, "project search", |g| matches!(g.app.mode, Mode::Picker(_)));
        h.get_by_label("Search project:").type_text("internal");
        settle(&mut h);
        h.get_by_label("Choose").click();
        wait(&mut h, "remember question", |g| matches!(g.app.mode, Mode::Ask(_)));
        h.check_accessibility();
        h.get_by_label("No").click();
        wait(&mut h, "back to the review", |g| matches!(g.app.mode, Mode::Review));
        h.get_by_label("Close").click();
        wait(&mut h, "review closed", |g| matches!(g.app.mode, Mode::Normal));
        h.check_accessibility();
    }

    #[test]
    fn setup_and_error_screens_have_accessible_names() {
        for stage in [Stage::Setup(Box::default()), Stage::Failed("cannot read ~/.timesheet".into())] {
            let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|_| Shell { stage, demo: true, dry_run: false });
            settle(&mut h);
            h.check_accessibility();
        }
        // the API key fields appear when chosen
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|_| Shell { stage: Stage::Setup(Box::default()), demo: true, dry_run: false });
        settle(&mut h);
        h.get_by_label("Use an API key and secret").click();
        settle(&mut h);
        h.get_by_label("API secret");
        h.check_accessibility();
    }

    /// WCAG contrast ratio of two colours.
    fn contrast(a: Color32, b: Color32) -> f32 {
        let lum = |c: Color32| {
            let ch = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * ch(c.r()) + 0.7152 * ch(c.g()) + 0.0722 * ch(c.b())
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn shortcut_hints_are_plain_text_on_every_platform() {
        // the Mac variant isn't drawn by the tests on Linux: check it here
        for mac in [false, true] {
            let hint = shortcut_on(mac, "P");
            assert!(hint.is_ascii(), "{hint}");
        }
    }

    #[test]
    fn colours_have_enough_contrast_in_both_themes() {
        for dark in [false, true] {
            let ctx = egui::Context::default();
            ctx.set_theme(if dark { egui::Theme::Dark } else { egui::Theme::Light });
            Gui::style(&ctx);
            let mut checked = 0;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let bg = ui.visuals().panel_fill;
                for t in [Tone::Ok, Tone::Warn, Tone::Err, Tone::Leave] {
                    let c = contrast(tone(ui, t), bg);
                    assert!(c >= 4.5, "tone too faint (dark={dark}): {c:.2}");
                    checked += 1;
                }
                let weak = contrast(ui.visuals().weak_text_color(), bg);
                assert!(weak >= 4.5, "dimmed text too faint (dark={dark}): {weak:.2}");
                let text = contrast(ui.visuals().text_color(), bg);
                assert!(text >= 7.0, "text too faint (dark={dark}): {text:.2}");
            });
            out.textures_delta.clear();
            assert_eq!(checked, 4);
        }
    }

    #[test]
    fn logs_an_entry_from_the_input_field() {
        let mut h = harness();
        let field = h.get_by_label("Log hours: tag hours [note]");
        field.focus();
        field.type_text("rensa 1 from the window");
        h.step();
        assert_eq!(h.state().app.input.text(), "rensa 1 from the window");
        h.get_by_label("Log").click();
        wait(&mut h, "logged", |g| toast(g).starts_with("logged"));
        assert!(toast(h.state()).contains("1:00 on RENSA"), "{}", toast(h.state()));
        // the field is cleared for the next entry
        wait(&mut h, "cleared", |g| g.line.is_empty());
    }

    #[test]
    fn books_planned_work_with_buttons() {
        let mut h = harness();
        h.get_by_label("Planned…").click();
        wait(&mut h, "planning review", |g| matches!(g.app.mode, Mode::Review));
        h.get_by_label("Book").click();
        wait(&mut h, "booked", |g| g.app.review.as_ref().is_some_and(|r| r.items[0].status == Status::Booked));
        h.get_by_label("Skip").click();
        wait(&mut h, "review closed", |g| g.app.review.is_none());
        assert!(matches!(h.state().app.mode, Mode::Normal));
    }

    #[test]
    fn chooses_a_project_in_the_picker() {
        let mut h = harness();
        h.state_mut().app.cache.tags.remove("ACME");
        let field = h.get_by_label("Log hours: tag hours [note]");
        field.focus();
        field.type_text("acme 1 picked");
        h.step();
        h.get_by_label("Log").click();
        wait(&mut h, "project picker", |g| matches!(g.app.mode, Mode::Picker(_)));
        h.check_accessibility();
        // narrow the list by typing, then choose
        h.get_by_label("Search project:").type_text("webshop");
        // the dialog shrinks to the shorter list and re-centres a frame later
        settle(&mut h);
        h.get_by_label("Choose").click();
        wait(&mut h, "logged", |g| toast(g).starts_with("logged"));
        assert!(toast(h.state()).contains("ACME"));
    }
}
