//! The desktop window (the default: `timesheet`, and the Mac app): the same [`App`] as the
//! terminal UI, drawn with egui.
//!
//! Accessibility: every control is a real widget with a text label (exposed to
//! VoiceOver / Orca through AccessKit), everything works from the keyboard (Tab
//! moves focus, the terminal UI's shortcuts work with Cmd on macOS and Ctrl
//! elsewhere), nothing is told by colour alone, and the window follows the
//! system's light or dark mode.

use crate::app::{App, Balance, DayState, Level, Mode, ProjectRow};
use crate::hours::fmt_hm;
use crate::review::Status;
use crate::runtime::Runtime;
use crate::t;
use anyhow::{Result, anyhow};
use chrono::{Datelike, Duration};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use eframe::egui::{self, Color32, Key, RichText};

/// Open the window: first-run setup and the Simplicate login happen in it too.
pub fn run(demo: bool, dry_run: bool) -> Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Lazy")
            .with_app_id("timesheet")
            .with_inner_size([1180.0, 760.0])
            .with_min_inner_size([760.0, 520.0])
            .with_icon(std::sync::Arc::new(icon())),
        ..Default::default()
    };
    eframe::run_native(
        "Lazy",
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
    .map_err(|e| anyhow!("{}", t!("gui.cannot_open", error = e)))
}

/// The app's name, in full.
pub const TAGLINE: &str = "Log Automatically, Zero Yawns";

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
    /// the hours dialog's field
    hours_text: String,
    /// the work week popup's field; None until it opens (then it starts as the current week)
    work_week_text: Option<String>,
    day_start_text: Option<String>,
    /// where the input field is (the suggestions open above it)
    field_rect: Option<egui::Rect>,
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
    /// the language, choosable on these screens too
    language: crate::i18n::Choice,
    /// a problem to mention at the top (the language couldn't be saved)
    notice: Option<String>,
}

#[derive(Default)]
struct SetupView {
    form: crate::setup::Form,
    key: String,
    secret: String,
}

impl Shell {
    fn new(demo: bool, dry_run: bool) -> Shell {
        let mut s = Shell { stage: Stage::Failed(String::new()), demo, dry_run, language: crate::i18n::load_choice(), notice: None };
        s.stage = if !demo && !crate::config::config_path().exists() { Stage::Setup(Box::default()) } else { s.connect() };
        s
    }

    /// The timesheet itself, in the language chosen on these screens (which, in
    /// dry-run or demo, isn't saved for it to read back).
    fn open(&self, loaded: crate::start::Loaded) -> Stage {
        let (mut app, rt) = loaded.start();
        app.language = self.language;
        Stage::Main(Box::new(Gui::new(app, rt)))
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
                Connected::Ready(loaded) => self.open(*loaded),
                Connected::Login(loaded, pending) => Stage::Login { loaded, pending },
                Connected::Failed(e) => Stage::Failed(e),
            };
        }
        if let Stage::Checking(_, rx) = &self.stage
            && let Ok(result) = rx.try_recv()
            && let Stage::Checking(mut v, _) = std::mem::replace(&mut self.stage, Stage::Failed(String::new()))
        {
            self.stage = match result.and_then(|name| {
                crate::setup::save(&v.form, &crate::config::config_path()).map(|_| name).map_err(|e| t!("gui.cannot_write_config", error = format!("{e:#}")))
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
                        Ok(()) => self.open(*loaded),
                        Err(e) => Stage::Failed(t!("gui.login_failed", error = format!("{e:#}"))),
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
        egui::Panel::top("shell_header").show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut choice = self.language;
                // no F3 here: these screens have no shortcuts
                if language_menu_at_right(ui, &mut choice, false) {
                    self.language = choice;
                    crate::i18n::set(choice.lang());
                    self.notice = None;
                    if !self.demo
                        && !self.dry_run
                        && let Err(e) = crate::i18n::save_choice(choice)
                    {
                        self.notice = Some(t!("toast.language_not_saved", error = format!("{e:#}")));
                    }
                }
            });
            if let Some(n) = &self.notice {
                ui.colored_label(tone(ui, Tone::Err), t!("gui.error", message = n));
            }
        });
        egui::CentralPanel::default().show(ui, |ui| {
            ui.add_space(24.0);
            ui.vertical_centered(|ui| {
                ui.set_max_width(560.0);
                ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| match &mut self.stage {
                    Stage::Setup(v) => next = setup_view(ui, v),
                    Stage::Login { pending, .. } => {
                        ui.heading(t!("gui.login_heading"));
                        ui.add_space(8.0);
                        ui.label(t!("gui.login_waiting"));
                        login_link(ui, &pending.url);
                        if ui.button(t!("gui.quit")).clicked() {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    }
                    Stage::Failed(msg) => {
                        ui.heading(t!("gui.cannot_start"));
                        ui.add_space(8.0);
                        ui.colored_label(tone(ui, Tone::Err), t!("gui.error", message = msg));
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if ui.button(t!("gui.try_again")).clicked() {
                                next = Some(Next::Connect);
                            }
                            if ui.button(t!("gui.quit")).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                            }
                        });
                    }
                    Stage::Connecting(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(t!("gui.connecting"));
                        });
                    }
                    Stage::Checking(..) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label(t!("gui.checking"));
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

/// The language menu: one dropdown and nothing else. Closed, it shows the chosen
/// language (flag and its own name); open, each language is a row with its flag
/// and name, the chosen one highlighted. "System (…)" first. `f3`: mention the F3
/// shortcut (where it works). True when the choice changed.
fn language_menu(ui: &mut egui::Ui, choice: &mut crate::i18n::Choice, f3: bool) -> bool {
    let before = *choice;
    let name = t!("lang.title");
    let menu = egui::ComboBox::from_id_salt("language")
        .selected_text(flagged_text(crate::app::language_label(before)))
        .width(LANGUAGE_MENU_WIDTH)
        .show_ui(ui, |ui| {
            for c in crate::app::language_options() {
                let row = ui.selectable_value(choice, c, flagged_text(crate::app::language_label(c)));
                flag_at(ui, flag_rect(&row, ui.spacing().button_padding.x), c.lang());
            }
        });
    // the flag inside the closed dropdown
    flag_at(ui, flag_rect(&menu.response, ui.spacing().button_padding.x), before.lang());
    // the visible label is gone; screen readers still hear what this is
    let menu = menu.response.on_hover_text(if f3 { "F3".to_string() } else { name.clone() });
    menu.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, &name));
    *choice != before
}

const LANGUAGE_MENU_WIDTH: f32 = 190.0;
const FLAG_SIZE: egui::Vec2 = egui::vec2(21.0, 14.0);

/// Text with room reserved before it, where a flag is painted over it.
fn flagged_text(text: String) -> egui::WidgetText {
    let mut job = egui::text::LayoutJob::default();
    job.append(&text, FLAG_SIZE.x + 8.0, egui::TextFormat::default());
    job.into()
}

/// Where the flag goes: the left end of a widget, centred vertically.
fn flag_rect(r: &egui::Response, pad: f32) -> egui::Rect {
    egui::Rect::from_min_size(
        egui::pos2(r.rect.left() + pad, r.rect.center().y - FLAG_SIZE.y / 2.0),
        FLAG_SIZE,
    )
}

/// The left part of a row that keeps `right_width` free at its right end: it wraps inside
/// what's left, so what is at the right stays at the edge however narrow the window gets.
/// Use inside `ui.horizontal_top`, then add the right part.
fn wrapping_left(ui: &mut egui::Ui, right_width: f32, add: impl FnOnce(&mut egui::Ui)) {
    let width = (ui.available_width() - right_width - ui.spacing().item_spacing.x).max(120.0);
    let layout = egui::Layout::left_to_right(egui::Align::Center).with_main_wrap(true);
    ui.allocate_ui_with_layout(egui::vec2(width, ui.spacing().interact_size.y), layout, |ui| {
        // the whole width, not only what's in it: that is what keeps the right part at the edge
        ui.set_min_width(width);
        add(ui);
    });
}

/// [`language_menu`] at the right end of the current row: pushed right with
/// space, so it's still built after what's left of it (reading order). On its
/// own line when the row has no room.
fn language_menu_at_right(ui: &mut egui::Ui, choice: &mut crate::i18n::Choice, f3: bool) -> bool {
    let gap = ui.spacing().item_spacing.x;
    let width = LANGUAGE_MENU_WIDTH;
    // what's left of this row (in a wrapping row, `available_width` is the whole row),
    // less the gap egui puts before the menu
    let room = ui.max_rect().right() - ui.cursor().left() - width - gap;
    if room >= 0.0 {
        ui.add_space(room);
    } else {
        ui.end_row();
    }
    language_menu(ui, choice, f3)
}

/// Text in the semibold face (egui's "strong" is only a colour, which can't be told from the body text).
fn semibold(text: &str, size: f32) -> RichText {
    // the heading style is the semibold face once the app's fonts are in
    RichText::new(text).text_style(egui::TextStyle::Heading).size(size)
}

/// A panel's card: a rounded band with a hairline edge, to set one project off from the next.
fn card(ui: &egui::Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(6)
        .inner_margin(egui::Margin::same(10))
}

/// One project in the side panel: name, hours against the plan, the verdict, a bar. `grouped`:
/// under a heading that already says it isn't planned, so the card needn't.
fn project_card(ui: &mut egui::Ui, r: &ProjectRow, grouped: bool) {
    card(ui).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(semibold(&r.name, 15.0));
        let (status, t) = match (r.balance(), r.planned) {
            (Balance::NotPlanned, _) if grouped => (String::new(), None),
            (Balance::NotPlanned, _) => (t!("panel.not_planned"), None),
            (Balance::OnPlan, _) => (t!("panel.on_plan"), Some(Tone::Ok)),
            (Balance::Under, Some(p)) => (t!("gui.under_by", hours = fmt_hm(p - r.booked)), Some(Tone::Warn)),
            (Balance::Over, Some(p)) => (t!("gui.over_by", hours = fmt_hm(r.booked - p)), Some(Tone::Err)),
            _ => (String::new(), None),
        };
        let numbers = match r.planned {
            Some(p) => t!("gui.of_planned", booked = fmt_hm(r.booked), planned = fmt_hm(p)),
            None => t!("gui.booked_only", booked = fmt_hm(r.booked)),
        };
        ui.horizontal(|ui| {
            ui.label(numbers);
            // the verdict at the right, in its colour
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match t {
                Some(t) => ui.label(RichText::new(status).color(tone(ui, t)).strong()),
                None => ui.label(RichText::new(status).weak()),
            });
        });
        if let Some(p) = r.planned.filter(|p| *p > 0.0) {
            let mut bar = egui::ProgressBar::new((r.booked / p).min(1.0) as f32).desired_height(6.0);
            if let Some(t) = t {
                bar = bar.fill(tone(ui, t));
            }
            ui.add(bar);
        }
    });
}

/// How wide a button with this text is.
fn button_width(ui: &egui::Ui, text: &str) -> f32 {
    let label = egui::WidgetText::from(text.to_string())
        .into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button)
        .size()
        .x;
    label + 2.0 * ui.spacing().button_padding.x
}

/// The login page's address, to open again or copy (the browser may not have opened).
fn login_link(ui: &mut egui::Ui, url: &str) {
    ui.add_space(8.0);
    ui.label(t!("gui.open_link_yourself"));
    let mut text = url.to_string();
    let label = ui.label(RichText::new(t!("gui.login_link")).weak());
    ui.add(egui::TextEdit::multiline(&mut text).desired_rows(2).desired_width(f32::INFINITY).interactive(true)).labelled_by(label.id);
    ui.horizontal(|ui| {
        if ui.button(t!("gui.open_in_browser")).clicked() {
            crate::oauth::open_browser(url);
        }
        if ui.button(t!("gui.copy_link")).clicked() {
            ui.ctx().copy_text(url.to_string());
        }
    });
    ui.add_space(8.0);
}

/// First run: who you are and how to log in; writes `~/.timesheet`.
fn setup_view(ui: &mut egui::Ui, v: &mut SetupView) -> Option<Next> {
    ui.heading(t!("gui.welcome"));
    ui.add_space(6.0);
    ui.label(t!("gui.welcome_text"));
    ui.add_space(12.0);
    if let Some(p) = &v.form.pending {
        ui.strong(t!("gui.login_in_browser"));
        ui.label(t!("gui.login_waiting"));
        let url = p.url.clone();
        login_link(ui, &url);
        if ui.button(t!("gui.cancel")).clicked() {
            v.form.pending = None;
            v.form.error = Some(t!("setup.login_cancelled"));
        }
        return None;
    }
    ui.label(t!("gui.how_to_connect"));
    ui.radio_value(&mut v.form.use_key, false, t!("gui.use_browser"));
    ui.radio_value(&mut v.form.use_key, true, t!("gui.use_key"));
    if v.form.use_key {
        let l = ui.label(t!("gui.api_key"));
        ui.add(egui::TextEdit::singleline(&mut v.key).desired_width(f32::INFINITY)).labelled_by(l.id);
        let l = ui.label(t!("setup.api_secret"));
        ui.add(egui::TextEdit::singleline(&mut v.secret).password(true).desired_width(f32::INFINITY)).labelled_by(l.id);
    }
    if let Some(e) = &v.form.error {
        ui.add_space(6.0);
        ui.colored_label(tone(ui, Tone::Err), t!("gui.error", message = e));
    }
    ui.add_space(12.0);
    let ready = !v.form.use_key || (!v.key.trim().is_empty() && !v.secret.trim().is_empty());
    let go = ui.add_enabled(ready, egui::Button::new(t!("gui.continue"))).clicked();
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
        let mut app = app;
        app.in_window = true;
        Gui { app, rt, line: String::new(), synced: String::new(), filter: String::new(), focus_input: true, styled: false, held: false, hours_text: String::new(), work_week_text: None, day_start_text: None, field_rect: None }
    }

    /// Text a little larger than egui's default, for legibility.
    fn style(ctx: &egui::Context) {
        brand_fonts(ctx);
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            ctx.style_mut_of(theme, |s| {
                // a little larger than egui's default, for legibility; headings in Archivo SemiBold
                for (style, font) in s.text_styles.iter_mut() {
                    font.size = match style {
                        egui::TextStyle::Heading => 20.0,
                        egui::TextStyle::Small => 12.0,
                        _ => 15.0,
                    };
                    if *style == egui::TextStyle::Heading {
                        font.family = egui::FontFamily::Name("heading".into());
                    }
                }
                brand_visuals(&mut s.visuals, theme == egui::Theme::Dark);
            });
        }
    }
}

// ---------------------------------------------------------------- Lab Digital style

/// Lab Digital's colours (labdigital.nl).
mod brand {
    use eframe::egui::Color32;
    /// the signature green
    pub const GREEN: Color32 = Color32::from_rgb(0x02, 0xff, 0x5d);
    /// deep purple: dark backgrounds, text on light ones
    pub const PURPLE: Color32 = Color32::from_rgb(0x21, 0x02, 0x44);
    pub const LILAC: Color32 = Color32::from_rgb(0xbb, 0x9d, 0xfc);
    pub const YELLOW: Color32 = Color32::from_rgb(0xff, 0xd5, 0x00);
    /// muted purple used for secondary text on the site
    pub const MUTED: Color32 = Color32::from_rgb(0x4b, 0x40, 0x66);
}

/// Archivo (Lab Digital's body font; SIL Open Font License, see
/// packaging/fonts/Archivo-OFL.txt), egui's fonts behind it for other symbols.
fn brand_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "archivo".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../packaging/fonts/Archivo-Regular.ttf"))),
    );
    fonts.font_data.insert(
        "archivo-semibold".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!("../packaging/fonts/Archivo-SemiBold.ttf"))),
    );
    let fallback = fonts.families.get(&egui::FontFamily::Proportional).cloned().unwrap_or_default();
    fonts.families.insert(egui::FontFamily::Proportional, [vec!["archivo".to_string()], fallback.clone()].concat());
    fonts.families.insert(egui::FontFamily::Name("heading".into()), [vec!["archivo-semibold".to_string()], fallback].concat());
    ctx.set_fonts(fonts);
}

/// Lab Digital's colours, with enough contrast (tested): dark is deep purple with
/// the green as accent; light is white with deep-purple text and green selections.
fn brand_visuals(v: &mut egui::Visuals, dark: bool) {
    use brand::{GREEN, MUTED, PURPLE};
    let (bg, surface, field, stripe, text, weak, edge, button, hover, press) = if dark {
        (
            PURPLE,
            Color32::from_rgb(0x2b, 0x0b, 0x52),
            Color32::from_rgb(0x16, 0x01, 0x2e),
            Color32::from_rgb(0x2b, 0x0b, 0x52),
            Color32::from_rgb(0xf6, 0xf3, 0xff),
            Color32::from_rgb(0xc9, 0xbd, 0xe6),
            Color32::from_rgb(0x8a, 0x78, 0xb8),
            Color32::from_rgb(0x3a, 0x1a, 0x66),
            Color32::from_rgb(0x4b, 0x2a, 0x80),
            Color32::from_rgb(0x5c, 0x3a, 0x99),
        )
    } else {
        (
            Color32::WHITE,
            Color32::from_rgb(0xfa, 0xfa, 0xfa),
            Color32::WHITE,
            Color32::from_rgb(0xf3, 0xf0, 0xfa),
            PURPLE,
            MUTED,
            Color32::from_rgb(0x8c, 0x80, 0xa8),
            Color32::from_rgb(0xf0, 0xeb, 0xfa),
            Color32::from_rgb(0xe2, 0xd8, 0xfa),
            Color32::from_rgb(0xd2, 0xc4, 0xf7),
        )
    };
    v.panel_fill = bg;
    v.window_fill = surface;
    v.extreme_bg_color = field;
    v.faint_bg_color = stripe;
    v.window_stroke = egui::Stroke::new(1.0, edge);
    v.weak_text_color = Some(weak);
    v.hyperlink_color = if dark { GREEN } else { PURPLE };
    // selections, progress, focus: the green, with deep purple on it
    v.selection.bg_fill = GREEN;
    v.selection.stroke = egui::Stroke::new(1.0, PURPLE);
    let w = &mut v.widgets;
    w.noninteractive.fg_stroke.color = text;
    w.noninteractive.bg_stroke.color = edge;
    w.noninteractive.bg_fill = bg;
    for (state, fill) in [(&mut w.inactive, button), (&mut w.hovered, hover), (&mut w.active, press), (&mut w.open, hover)] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.fg_stroke.color = text;
        // outlined at rest too, so empty fields stand out from the background
        state.bg_stroke = egui::Stroke::new(1.0, edge);
    }
    w.hovered.bg_stroke = egui::Stroke::new(1.0, if dark { GREEN } else { PURPLE });
    w.active.bg_stroke = egui::Stroke::new(1.5, if dark { GREEN } else { PURPLE });
}

/// A small flag for a language (drawn: egui's fonts have no flag emoji). Decorative:
/// the language's name next to it is what screen readers read.
fn flag(ui: &mut egui::Ui, lang: crate::i18n::Lang) {
    let (rect, _) = ui.allocate_exact_size(FLAG_SIZE, egui::Sense::hover());
    flag_at(ui, rect, lang);
}

/// [`flag`], painted into a given rectangle (over a widget's text, say).
fn flag_at(ui: &egui::Ui, rect: egui::Rect, lang: crate::i18n::Lang) {
    use crate::i18n::Lang;
    let p = ui.painter_at(rect);
    let rgb = |c: u32| Color32::from_rgb((c >> 16) as u8, (c >> 8) as u8, c as u8);
    let bands = |colors: &[(u32, f32)], vertical: bool| {
        let total: f32 = colors.iter().map(|c| c.1).sum();
        let mut at = 0.0;
        for &(c, part) in colors {
            let (a, b) = (at / total, (at + part) / total);
            let r = if vertical {
                egui::Rect::from_x_y_ranges(rect.left() + a * rect.width()..=rect.left() + b * rect.width(), rect.y_range())
            } else {
                egui::Rect::from_x_y_ranges(rect.x_range(), rect.top() + a * rect.height()..=rect.top() + b * rect.height())
            };
            p.rect_filled(r, 0.0, rgb(c));
            at += part;
        }
    };
    match lang {
        Lang::Nl => bands(&[(0xae1c28, 1.0), (0xffffff, 1.0), (0x21468b, 1.0)], false),
        Lang::De => bands(&[(0x000000, 1.0), (0xdd0000, 1.0), (0xffce00, 1.0)], false),
        Lang::Fr => bands(&[(0x0055a4, 1.0), (0xffffff, 1.0), (0xef4135, 1.0)], true),
        Lang::Es => bands(&[(0xaa151b, 1.0), (0xf1bf00, 2.0), (0xaa151b, 1.0)], false),
        Lang::En => {
            // the Union Jack, simplified
            p.rect_filled(rect, 0.0, rgb(0x012169));
            let (lt, rb, rt, lb) = (rect.left_top(), rect.right_bottom(), rect.right_top(), rect.left_bottom());
            for (a, b) in [(lt, rb), (rt, lb)] {
                p.line_segment([a, b], egui::Stroke::new(3.0, Color32::WHITE));
                p.line_segment([a, b], egui::Stroke::new(1.2, rgb(0xc8102e)));
            }
            let c = rect.center();
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(rect.width(), 4.6)), 0.0, Color32::WHITE);
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(4.6, rect.height())), 0.0, Color32::WHITE);
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(rect.width(), 2.6)), 0.0, rgb(0xc8102e));
            p.rect_filled(egui::Rect::from_center_size(c, egui::vec2(2.6, rect.height())), 0.0, rgb(0xc8102e));
        }
    }
    // a hairline, so white parts stand out on a light background
    p.rect_stroke(rect, 1.0, egui::Stroke::new(1.0, Color32::from_black_alpha(60)), egui::StrokeKind::Inside);
}

/// The flag for a language choice (the system's: its language's flag).
fn choice_flag(ui: &mut egui::Ui, c: crate::i18n::Choice) {
    flag(ui, c.lang());
}

/// Status colours that keep enough contrast in both themes (Lab Digital's where they do).
fn tone(ui: &egui::Ui, kind: Tone) -> Color32 {
    let dark = ui.visuals().dark_mode;
    match (kind, dark) {
        (Tone::Ok, true) => brand::GREEN,
        (Tone::Ok, false) => Color32::from_rgb(0x0b, 0x7a, 0x3b),
        (Tone::Warn, true) => brand::YELLOW,
        (Tone::Warn, false) => Color32::from_rgb(0x8a, 0x5a, 0x00),
        (Tone::Err, true) => Color32::from_rgb(0xff, 0x8a, 0x80),
        (Tone::Err, false) => Color32::from_rgb(0xb4, 0x23, 0x18),
        (Tone::Leave, true) => brand::LILAC,
        (Tone::Leave, false) => Color32::from_rgb(0x6b, 0x2f, 0xb3),
        (Tone::Over, true) => Color32::from_rgb(0x5e, 0xd6, 0xd0),
        (Tone::Over, false) => Color32::from_rgb(0x0a, 0x6c, 0x7a),
    }
}

#[derive(Clone, Copy)]
enum Tone {
    Ok,
    Warn,
    Err,
    Leave,
    /// more than expected: close to green, but not the same
    Over,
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
        let typing = ctx.memory(|m| m.focused()).is_some_and(|id| {
            id == egui::Id::unique("entry_line") || id == egui::Id::unique("picker_filter") || id == egui::Id::unique("hours_field") || id == egui::Id::unique("work_week_field") || id == egui::Id::unique("day_start_field")
        });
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
                Key::F3 => Some(key(KeyCode::F(3))),
                Key::F4 => Some(key(KeyCode::F(4))),
                Key::F5 => Some(key(KeyCode::F(5))),
                Key::F6 => Some(key(KeyCode::F(6))),
                Key::F7 => Some(key(KeyCode::F(7))),
                Key::PageUp if !modal && modifiers.shift => Some(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT)),
                Key::PageDown if !modal && modifiers.shift => Some(KeyEvent::new(KeyCode::Down, KeyModifiers::ALT)),
                Key::PageUp if !modal => Some(key(KeyCode::PageUp)),
                Key::PageDown if !modal => Some(key(KeyCode::PageDown)),
                Key::ArrowUp if modal => Some(key(KeyCode::Up)),
                Key::ArrowDown if modal => Some(key(KeyCode::Down)),
                // Enter in a dialog: unless a button has focus (it handles Enter itself)
                Key::Enter if modal && (typing || ctx.memory(|m| m.focused()).is_none()) => Some(key(KeyCode::Enter)),
                // single-key answers in the review and questions
                Key::Y | Key::N | Key::E | Key::U if !cmd && matches!(self.app.mode, Mode::Review | Mode::Ask(_) | Mode::ConfirmDelete(_)) => {
                    let c = match k {
                        Key::Y => 'y',
                        Key::N => 'n',
                        Key::U => 'u',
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

    /// Two rows: who (and the language, at the right), then the buttons. Built in
    /// reading order, which is also the order of Tab and of screen readers.
    fn header(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        // the language stays at the right edge; who you are wraps in what's left
        ui.horizontal_top(|ui| {
            let menu = LANGUAGE_MENU_WIDTH;
            wrapping_left(ui, menu, |ui| {
                ui.heading("Lazy").on_hover_text(TAGLINE);
                match &self.app.employee {
                    Some(e) => ui.label(&e.name),
                    None if self.app.init_error => ui.colored_label(tone(ui, Tone::Err), t!("gui.offline")),
                    None => ui.label(t!("ui.connecting")),
                };
                if self.app.dry_run {
                    ui.label(RichText::new(format!(" {} ", t!("gui.dry_run"))).strong().background_color(tone(ui, Tone::Warn)).color(Color32::BLACK));
                }
                if let Some(version) = &self.app.updated_to {
                    ui.label(RichText::new(format!(" {} ", t!("update.header", version = version))).strong().background_color(tone(ui, Tone::Ok)).color(Color32::BLACK));
                }
            });
            let mut choice = self.app.language;
            if ui.horizontal(|ui| language_menu(ui, &mut choice, true)).inner {
                self.app.set_language(choice);
            }
        });
        ui.add_space(2.0);
        self.toolbar(ui);
        ui.add_space(4.0);
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        // Day start… and Work week… (settings, not something done every day) stay at the right
        // edge, below the language menu; the other buttons wrap in what's left
        ui.horizontal_top(|ui| {
            let (day_start, work_week) = (t!("gui.day_start"), t!("gui.work_week"));
            let right = button_width(ui, &day_start) + button_width(ui, &work_week) + ui.spacing().item_spacing.x;
            wrapping_left(ui, right, |ui| self.toolbar_buttons(ui));
            if ui.button(day_start).on_hover_text(t!("gui.day_start_hint", key = "F7")).clicked() {
                self.app.open_day_start();
            }
            if ui.button(work_week).on_hover_text(t!("gui.work_week_hint", key = "F4")).clicked() {
                self.app.open_work_week();
            }
        });
    }

    fn toolbar_buttons(&mut self, ui: &mut egui::Ui) {
        let date = self.app.date;
        if ui.button(t!("gui.previous_day")).on_hover_text("Page Up").clicked() {
            self.app.set_date(date - Duration::days(1));
        }
        if ui.button(t!("gui.today")).on_hover_text(shortcut("T")).clicked() {
            self.app.set_date(self.app.today);
        }
        let next = ui.add_enabled(date < self.app.today, egui::Button::new(t!("gui.next_day"))).on_hover_text("Page Down");
        if next.clicked() {
            self.app.set_date(date + Duration::days(1));
        }
        ui.separator();
        if ui.button(t!("gui.planned")).on_hover_text(t!("gui.planned_hint", key = shortcut("P"))).clicked() {
            self.app.on_key(ctrl('p'));
        }
        if ui.button(t!("gui.calendar")).on_hover_text(t!("gui.calendar_hint", key = shortcut("O"))).clicked() {
            self.app.on_key(ctrl('o'));
        }
        if ui.button(t!("gui.refresh")).on_hover_text(shortcut("R")).clicked() {
            self.app.on_key(ctrl('r'));
        }
        let panel = if self.app.panel { t!("gui.hide_panel") } else { t!("gui.show_panel") };
        if ui.button(panel).on_hover_text("F2").clicked() {
            self.app.panel = !self.app.panel;
        }
        if ui.button(t!("gui.help")).on_hover_text("F1").clicked() {
            self.app.mode = Mode::Help;
        }
    }

    // ------------------------------------------------------------ week

    fn week(&mut self, ui: &mut egui::Ui) {
        let monday = self.app.monday();
        let total: f64 = self.app.week_hours().map(|w| w.iter().map(|h| h.hours).sum()).unwrap_or(0.0);
        ui.horizontal(|ui| {
            self.week_arrows(ui);
            ui.heading(t!("gui.week", week = self.app.date.iso_week().week()));
            let target = self.app.week_target();
            let booked = t!("gui.week_booked", booked = fmt_hm(total), target = fmt_hm(target));
            if total > target + 0.01 {
                ui.colored_label(tone(ui, Tone::Over), booked);
            } else {
                ui.label(booked);
            }
            let missed = self.app.underbooked_this_week();
            if missed > 0 {
                let text = RichText::new(t!("ui.underbooked", count = missed)).color(tone(ui, Tone::Err));
                if ui.small_button(text).on_hover_text(t!("gui.underbooked_hint", key = "F6")).clicked() {
                    self.app.jump_underbooked();
                }
            }
            if self.app.loading_week() {
                ui.spinner();
            }
        });
        ui.columns(7, |cols| {
            for (i, col) in cols.iter_mut().enumerate() {
                let d = monday + Duration::days(i as i64);
                let (work, leave) = self.app.day_split(d).unwrap_or_default();
                let hours = work + leave;
                let future = d > self.app.today;
                let state = self.app.day_state(d);
                let target = self.app.day_target(d);
                // green when done, orange today, red when missed; a day off is dimmed
                let flag = match state {
                    DayState::Done => Some(Tone::Ok),
                    DayState::Over => Some(Tone::Over),
                    DayState::Due => Some(Tone::Warn),
                    DayState::Missed => Some(Tone::Err),
                    _ => None,
                };
                let label = format!("{}\n{}", crate::i18n::date(d, "%a %-d"), if hours > 0.0 { fmt_hm(hours) } else { "–".into() });
                let label = match (flag, state) {
                    (Some(t), DayState::Due | DayState::Missed | DayState::Over) => RichText::new(label).color(tone(col, t)),
                    (_, DayState::Inactive) => RichText::new(label).weak(),
                    _ => RichText::new(label),
                };
                let resp = col.add_enabled(!future, egui::Button::selectable(d == self.app.date, label).min_size(egui::vec2(col.available_width(), 44.0)));
                let mut tip = t!("gui.day_logged", day = crate::i18n::date(d, "%A %-d %B"), hours = fmt_hm(hours));
                if state == DayState::Inactive {
                    tip = format!("{tip} · {}", t!("gui.day_off"));
                }
                let resp = resp.on_hover_text(tip);
                if resp.clicked() {
                    self.app.set_date(d);
                }
                // no bar for a day still to come with nothing booked: it isn't underbooked, just not
                // here yet (only leave can be booked ahead)
                if (target > 0.0 || hours > 0.0) && !(future && hours <= 0.0) {
                    let frac = if target > 0.0 { (hours / target).min(1.0) as f32 } else { 1.0 };
                    let mut bar = egui::ProgressBar::new(frac).desired_height(6.0);
                    if let Some(t) = flag {
                        bar = bar.fill(tone(col, t));
                    } else if future {
                        bar = bar.fill(tone(col, Tone::Leave));
                    }
                    col.add(bar);
                }
            }
        });
    }

    /// `‹ ›` before the week number: a week back or on, the same weekday (as ⇧Page Up / Down).
    /// Not past today, nor further back than the app goes.
    fn week_arrows(&mut self, ui: &mut egui::Ui) {
        let (date, today) = (self.app.date, self.app.today);
        let oldest = today - Duration::days(crate::app::MAX_DAYS_BACK);
        let monday = crate::app::monday_of;
        let back = ui.add_enabled(monday(date) > monday(oldest), egui::Button::new("‹"));
        let back = back.on_hover_text(t!("gui.previous_week"));
        back.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, back.enabled(), t!("gui.previous_week")));
        if back.clicked() {
            self.app.set_date((date - Duration::days(7)).max(oldest));
        }
        let on = ui.add_enabled(monday(date) < monday(today), egui::Button::new("›"));
        let on = on.on_hover_text(t!("gui.next_week"));
        on.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, on.enabled(), t!("gui.next_week")));
        if on.clicked() {
            self.app.set_date((date + Duration::days(7)).min(today));
        }
    }

    // ------------------------------------------------------------ day

    fn day(&mut self, ui: &mut egui::Ui) {
        let (work, leave) = self.app.day_split(self.app.date).unwrap_or_default();
        let total = work + leave;
        let date = self.app.date;
        let state = self.app.day_state(date);
        let target = self.app.day_target(date);
        ui.horizontal(|ui| {
            ui.heading(crate::i18n::date(date, "%A %-d %B"));
            match state {
                DayState::Done => {
                    ui.colored_label(tone(ui, Tone::Ok), t!("gui.day_complete", hours = fmt_hm(total)));
                }
                DayState::Inactive => {
                    ui.label(t!("ui.logged", hours = fmt_hm(total)));
                }
                DayState::Over => {
                    ui.colored_label(tone(ui, Tone::Over), t!("ui.logged", hours = fmt_hm(total)));
                }
                _ => {
                    let text = format!("{} · {}", t!("ui.logged", hours = fmt_hm(total)), t!("ui.to_go", hours = fmt_hm(target - total)));
                    match state {
                        DayState::Due => ui.colored_label(tone(ui, Tone::Warn), text),
                        DayState::Missed => ui.colored_label(tone(ui, Tone::Err), text),
                        _ => ui.label(text),
                    };
                }
            }
            if state == DayState::Missed {
                if ui.button(t!("gui.dismiss_day")).on_hover_text(t!("gui.dismiss_day_hint", key = "F5")).clicked() {
                    self.app.toggle_dismiss(date);
                }
            } else if state == DayState::Dismissed {
                ui.label(RichText::new(t!("gui.dismissed")).weak());
                if ui.button(t!("gui.flag_again")).on_hover_text("F5").clicked() {
                    self.app.toggle_dismiss(date);
                }
            }
        });
        let entries: Vec<_> = self.app.day_entries().into_iter().cloned().collect();
        if entries.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new(t!("gui.nothing_logged")).weak());
            return;
        }
        let mut clicked = None;
        egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
            // the header row on a band of its own, in the semibold face (egui's "strong" is only a
            // colour, which the body text can't be told apart from); the entries striped below it
            let show_start = self.app.show_start_times;
            let grid = egui::Grid::new("entries").num_columns(if show_start { 6 } else { 5 }).spacing([16.0, 6.0]).with_row_color(|row, style| match row {
                0 => Some(style.visuals.widgets.inactive.weak_bg_fill),
                r if r % 2 == 0 => Some(style.visuals.faint_bg_color),
                _ => None,
            });
            grid.show(ui, |ui| {
                if show_start {
                    ui.label(semibold(&t!("gui.col_start"), 14.0));
                }
                for col in [t!("gui.col_hours"), t!("gui.col_tag"), t!("gui.col_what"), t!("gui.col_note")] {
                    ui.label(semibold(&col, 14.0));
                }
                ui.label("");
                ui.end_row();
                for (i, h) in entries.iter().enumerate() {
                    let selected = self.app.selected == Some(i);
                    let (tag, note) = h.tag_and_summary().unwrap_or_default();
                    let what_short = format!("{} {} {}", fmt_hm(h.hours), if tag.is_empty() { h.project_name().to_string() } else { tag.clone() }, note);
                    if show_start {
                        ui.label(h.start().map(|s| s.format("%H:%M").to_string()).unwrap_or_default());
                    }
                    let hours = ui.add(egui::Button::selectable(selected, fmt_hm(h.hours)));
                    let hours = hours.on_hover_text(t!("gui.select_entry", entry = what_short));
                    if hours.clicked() {
                        clicked = Some(i);
                    }
                    ui.label(tag);
                    let mut what = format!("{} › {} › {}", h.project_name(), h.service_name(), h.type_label());
                    if h.billable == Some(true) {
                        what.push_str(&format!("  ({})", t!("gui.billable")));
                    }
                    if h.is_leave() {
                        ui.colored_label(tone(ui, Tone::Leave), format!("{what}  ({})", t!("gui.leave")));
                    } else {
                        ui.label(what);
                    }
                    ui.label(if note.is_empty() { h.note.clone() } else { note });
                    ui.horizontal(|ui| {
                        if h.editable() {
                            if ui.small_button(t!("gui.edit")).on_hover_text(t!("gui.edit_entry", entry = what_short, key = shortcut("E"))).clicked() {
                                self.app.selected = Some(i);
                                self.app.on_key(ctrl('e'));
                            }
                            if ui.small_button(t!("gui.delete")).on_hover_text(t!("gui.delete_entry", entry = what_short, key = shortcut("D"))).clicked() {
                                self.app.selected = Some(i);
                                self.app.on_key(ctrl('d'));
                            }
                        } else {
                            ui.label(RichText::new(t!("gui.locked")).weak());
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
        let label = ui.label(RichText::new(t!("gui.input_label")).strong());
        let mut submit = false;
        let mut alt = false;
        let suggesting = !self.app.dropdown().is_empty();
        ui.horizontal(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.line)
                .id(egui::Id::unique("entry_line"))
                .hint_text(t!("gui.input_hint"))
                // while suggestions show, Tab completes (and stays here); otherwise it moves focus
                .lock_focus(suggesting)
                .desired_width(ui.available_width() - 90.0);
            let resp = ui.add(edit).labelled_by(label.id);
            self.field_rect = Some(resp.rect);
            // Tab (the field keeps the focus while suggesting): take the (first) suggestion
            if suggesting && resp.has_focus() && ui.input(|i| i.key_pressed(Key::Tab) && !i.modifiers.shift) {
                self.app.on_key(key(KeyCode::Tab));
                self.focus_input = true;
            }
            // Esc: close the suggestions, else clear the field (and stop editing an entry)
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                if suggesting {
                    self.app.on_key(key(KeyCode::Esc));
                } else {
                    self.app.input.clear();
                    self.app.editing = None;
                }
                self.focus_input = true;
            }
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
                let (up, down) = ui.input(|i| (i.key_pressed(Key::ArrowUp), i.key_pressed(Key::ArrowDown)));
                if up || down {
                    self.app.on_key(key(if up { KeyCode::Up } else { KeyCode::Down }));
                }
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                // Alt+Enter: choose project, service and type again (like `tag!`)
                alt = ui.input(|i| i.modifiers.alt);
                submit = true;
                self.focus_input = true;
            }
            if ui.button(t!("gui.log")).on_hover_text("Enter").clicked() {
                submit = true;
            }
        });
        if submit && matches!(self.app.mode, Mode::Normal) {
            let mods = if alt { KeyModifiers::ALT } else { KeyModifiers::NONE };
            self.app.on_key(KeyEvent::new(KeyCode::Enter, mods));
        }

        // suggestions while typing the tag: a dropdown just above the field
        let dd = self.app.dropdown();
        if let Some(field) = self.field_rect.filter(|_| !dd.is_empty() && matches!(self.app.mode, Mode::Normal)) {
            egui::Area::new(egui::Id::unique("suggestions"))
                .order(egui::Order::Foreground)
                .pivot(egui::Align2::LEFT_BOTTOM)
                .fixed_pos(field.left_top() - egui::vec2(0.0, 4.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_width(field.width().min(720.0));
                        ui.label(RichText::new(t!("gui.suggestions")).weak());
                        for (i, c) in dd.iter().enumerate() {
                            let text = plain(&if c.detail.is_empty() { c.label.clone() } else { format!("{} — {}", c.label, c.detail) });
                            // the first one is what Tab takes, until one is chosen with the arrows
                            let on = self.app.dd_sel == Some(i) || (self.app.dd_sel.is_none() && i == 0);
                            let resp = ui.add(egui::Button::selectable(on, text).min_size(egui::vec2(ui.available_width(), 0.0)));
                            if resp.clicked() {
                                self.app.accept(c.clone());
                                self.focus_input = true;
                            }
                        }
                    });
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
                cancel = ui.button(t!("gui.cancel")).on_hover_text(t!("gui.cancel_hint")).clicked();
            }
        });
        if cancel {
            // Esc cancels these (and only these, so it never quits here)
            self.app.on_key(key(KeyCode::Esc));
        }

        // a Jira or Outlook login waiting in the browser: its page, to open again or copy
        if let Some((service, url)) = self.app.login_link.clone() {
            ui.horizontal_wrapped(|ui| {
                ui.label(t!("gui.service_login", service = service));
                if ui.button(t!("gui.service_open", service = service)).clicked() {
                    crate::oauth::open_browser(&url);
                }
                if ui.button(t!("gui.service_copy", service = service)).clicked() {
                    ui.ctx().copy_text(url.clone());
                }
                if ui.button(t!("gui.dismiss")).on_hover_text(t!("gui.dismiss_hint")).clicked() {
                    self.app.login_link = None;
                }
            });
        }

        // messages: icon and words, not colour alone
        if let Some(t) = &self.app.toast
            && t.at.elapsed().as_secs() < if t.level == Level::Error { 10 } else { 5 }
        {
            let (icon, c) = match t.level {
                Level::Info => (String::new(), ui.visuals().text_color()),
                Level::Success => (format!("{} ", t!("gui.done")), tone(ui, Tone::Ok)),
                Level::Error => (format!("{} ", t!("gui.error_prefix")), tone(ui, Tone::Err)),
            };
            let text = plain(&t.text);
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
        ui.heading(t!("gui.panel_title", week = self.app.date.iso_week().week()));
        ui.add_space(4.0);
        ui.separator();
        ui.add_space(2.0);
        // the week's total first, on a band of its own: this is the answer, the rest is the detail
        let target = self.app.week_target();
        let band = ui.visuals().widgets.inactive.weak_bg_fill;
        egui::Frame::new().fill(band).corner_radius(6).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let booked = semibold(&t!("gui.total_booked", booked = fmt_hm(b.booked), target = fmt_hm(target)), 16.0);
            ui.label(if b.booked > target + 0.01 { booked.color(tone(ui, Tone::Over)) } else { booked });
            if target > 0.0 {
                ui.add(egui::ProgressBar::new((b.booked / target).min(1.0) as f32).desired_height(6.0));
            }
            for (label, h) in &b.leave {
                ui.label(RichText::new(format!("{label}: {}", fmt_hm(*h))).color(tone(ui, Tone::Leave)));
            }
            let planned = match (b.planned, b.planning_failed) {
                (Some(p), _) => t!("gui.total_planned", hours = fmt_hm(p)),
                (None, true) => t!("gui.total_planned", hours = t!("panel.unavailable")),
                (None, false) => t!("gui.total_planned", hours = "…"),
            };
            ui.label(RichText::new(planned).weak());
        });
        ui.add_space(6.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            if b.rows.is_empty() {
                ui.label(RichText::new(t!("gui.nothing_booked")).weak());
            }
            // planned work and the rest apart (with no planning to compare to, one list)
            if b.planned.is_some() {
                let (planned, other): (Vec<&ProjectRow>, Vec<&ProjectRow>) = b.rows.iter().partition(|r| r.planned.is_some());
                for (title, rows, plan) in [(t!("gui.group_planned"), planned, true), (t!("gui.group_unplanned"), other, false)] {
                    if rows.is_empty() {
                        continue;
                    }
                    let booked: f64 = rows.iter().map(|r| r.booked).sum();
                    let numbers = if plan {
                        t!("gui.of_planned", booked = fmt_hm(booked), planned = fmt_hm(rows.iter().filter_map(|r| r.planned).sum()))
                    } else {
                        t!("gui.booked_only", booked = fmt_hm(booked))
                    };
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(semibold(&title, 17.0));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(RichText::new(numbers).weak()));
                    });
                    ui.add_space(2.0);
                    for r in rows {
                        project_card(ui, r, true);
                        ui.add_space(4.0);
                    }
                }
            } else {
                for r in &b.rows {
                    project_card(ui, r, false);
                    ui.add_space(4.0);
                }
            }
        });
    }

    // ------------------------------------------------------------ dialogs

    fn dialogs(&mut self, ctx: &egui::Context) {
        match self.app.mode.clone() {
            Mode::Normal => {}
            Mode::Help => {
                let r = egui::Modal::new(egui::Id::unique("help")).show(ctx, |ui| {
                    ui.heading(t!("gui.keyboard"));
                    let rows: Vec<(String, String)> = vec![
                        ("Enter".into(), t!("gui.help_enter")),
                        ("tag! … / Alt+Enter".into(), t!("help.force")),
                        ("tag/service …".into(), t!("help.service")),
                        (t!("gui.key_updown_tab"), t!("gui.help_suggestion")),
                        (shortcut("P"), t!("gui.help_planned")),
                        (shortcut("O"), t!("gui.help_calendar")),
                        ("Page Up / Page Down".into(), t!("help.prev_next_day")),
                        ("Shift+Page Up / Down".into(), t!("help.prev_next_week")),
                        (shortcut("T"), t!("help.today")),
                        (shortcut("E"), t!("help.edit")),
                        (shortcut("D"), t!("help.delete")),
                        (shortcut("R"), t!("help.refresh")),
                        ("F2".into(), t!("gui.help_panel")),
                        ("F3".into(), t!("gui.help_language")),
                        ("F4".into(), t!("gui.help_work_week")),
                        ("F5".into(), t!("gui.help_dismiss")),
                        ("F6".into(), t!("help.next_underbooked")),
                        ("F7".into(), t!("gui.help_day_start")),
                        ("Tab / Shift+Tab".into(), t!("gui.help_tab")),
                    ];
                    egui::Grid::new("help_keys").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                        for (k, d) in rows {
                            ui.strong(k);
                            ui.label(d);
                            ui.end_row();
                        }
                    });
                    ui.add_space(8.0);
                    ui.label(t!("gui.help_hours"));
                    ui.add_space(8.0);
                    ui.button(t!("gui.close")).clicked()
                });
                if r.inner || r.should_close() {
                    self.app.mode = Mode::Normal;
                }
            }
            Mode::ConfirmDelete(h) => {
                let r = egui::Modal::new(egui::Id::unique("confirm_delete")).show(ctx, |ui| {
                    ui.heading(t!("gui.delete_q"));
                    ui.label(format!("{}  {}", fmt_hm(h.hours), h.project_name()));
                    ui.label(RichText::new(&h.note).weak());
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let del = ui.button(RichText::new(t!("gui.delete")).color(tone(ui, Tone::Err))).clicked();
                        let keep = ui.button(t!("gui.keep")).clicked();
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
                    ui.heading(t!("ui.remember_q"));
                    ui.label(plain(&a.question()));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| (ui.button(t!("gui.yes")).clicked(), ui.button(t!("gui.no")).clicked())).inner
                });
                let (yes, no) = r.inner;
                if yes {
                    self.app.on_key(key(KeyCode::Char('y')));
                } else if no || r.should_close() {
                    self.app.on_key(key(KeyCode::Char('n')));
                }
            }
            Mode::Review => self.review_dialog(ctx),
            Mode::Hours { tag, error, .. } => {
                let mut go = false;
                let mut cancel = false;
                let r = egui::Modal::new(egui::Id::unique("hours")).show(ctx, |ui| {
                    let label = ui.heading(t!("hours.title", tag = tag));
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.hours_text).id(egui::Id::unique("hours_field")).hint_text(t!("hours.hint")),
                    );
                    let resp = resp.labelled_by(label.id);
                    if !resp.has_focus() && ui.memory(|m| m.focused().is_none()) {
                        resp.request_focus();
                    }
                    if let Some(e) = &error {
                        ui.colored_label(tone(ui, Tone::Err), t!("gui.error", message = e));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        go = ui.button(t!("gui.log")).clicked();
                        cancel = ui.button(t!("gui.cancel")).clicked();
                    });
                });
                // the field -> the app (Enter in it reaches the app as a key)
                if let Mode::Hours { input, .. } = &mut self.app.mode
                    && input.text() != self.hours_text
                {
                    input.set(&self.hours_text);
                }
                if go {
                    let text = self.hours_text.clone();
                    self.app.confirm_hours(&text);
                } else if cancel || r.should_close() {
                    self.app.mode = Mode::Normal;
                }
                if !matches!(self.app.mode, Mode::Hours { .. }) {
                    self.hours_text.clear();
                }
            }
            Mode::WorkWeek { error, from, flag, .. } => {
                let mut flag = flag;
                let mut go = false;
                let mut cancel = false;
                let current = match &self.app.mode {
                    Mode::WorkWeek { input, .. } => input.text(),
                    _ => String::new(),
                };
                let text = self.work_week_text.get_or_insert(current);
                let r = egui::Modal::new(egui::Id::unique("work_week")).show(ctx, |ui| {
                    let label = ui.heading(t!("workweek.title"));
                    let resp = ui.add(egui::TextEdit::singleline(text).id(egui::Id::unique("work_week_field")).hint_text(t!("workweek.hint")));
                    let resp = resp.labelled_by(label.id);
                    if !resp.has_focus() && ui.memory(|m| m.focused().is_none()) {
                        resp.request_focus();
                    }
                    ui.label(RichText::new(t!("workweek.hint")).weak());
                    ui.label(RichText::new(t!("workweek.from", date = crate::i18n::date(from, "%-d %B"))).weak());
                    ui.checkbox(&mut flag, t!("workweek.flag"));
                    if let Some(e) = &error {
                        ui.colored_label(tone(ui, Tone::Err), t!("gui.error", message = e));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        go = ui.button(t!("gui.save")).clicked();
                        cancel = ui.button(t!("gui.cancel")).clicked();
                    });
                });
                let text = self.work_week_text.clone().unwrap_or_default();
                if let Mode::WorkWeek { input, flag: on, .. } = &mut self.app.mode {
                    *on = flag;
                    if input.text() != text {
                        input.set(&text);
                    }
                }
                if go {
                    self.app.confirm_work_week(&text);
                } else if cancel || r.should_close() {
                    self.app.mode = Mode::Normal;
                }
                if !matches!(self.app.mode, Mode::WorkWeek { .. }) {
                    self.work_week_text = None;
                }
            }
            Mode::DayStart { error, show, .. } => {
                let mut show = show;
                let mut go = false;
                let mut cancel = false;
                let current = match &self.app.mode {
                    Mode::DayStart { input, .. } => input.text(),
                    _ => String::new(),
                };
                let text = self.day_start_text.get_or_insert(current);
                let r = egui::Modal::new(egui::Id::unique("day_start")).show(ctx, |ui| {
                    let label = ui.heading(t!("daystart.title"));
                    let resp = ui.add(egui::TextEdit::singleline(text).id(egui::Id::unique("day_start_field")).hint_text("8:30"));
                    let resp = resp.labelled_by(label.id);
                    if !resp.has_focus() && ui.memory(|m| m.focused().is_none()) {
                        resp.request_focus();
                    }
                    ui.label(RichText::new(t!("daystart.hint")).weak());
                    ui.checkbox(&mut show, t!("daystart.show"));
                    if let Some(e) = &error {
                        ui.colored_label(tone(ui, Tone::Err), t!("gui.error", message = e));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        go = ui.button(t!("gui.save")).clicked();
                        cancel = ui.button(t!("gui.cancel")).clicked();
                    });
                });
                let text = self.day_start_text.clone().unwrap_or_default();
                if let Mode::DayStart { input, show: on, .. } = &mut self.app.mode {
                    *on = show;
                    if input.text() != text {
                        input.set(&text);
                    }
                }
                if go {
                    self.app.confirm_day_start(&text);
                } else if cancel || r.should_close() {
                    self.app.mode = Mode::Normal;
                }
                if !matches!(self.app.mode, Mode::DayStart { .. }) {
                    self.day_start_text = None;
                }
            }
            Mode::Language(sel) => {
                let mut chosen = None;
                let r = egui::Modal::new(egui::Id::unique("language")).show(ctx, |ui| {
                    ui.heading(t!("lang.title"));
                    for (i, c) in crate::app::language_options().into_iter().enumerate() {
                        let on = c == self.app.language;
                        ui.horizontal(|ui| {
                            choice_flag(ui, c);
                            let resp = ui.add(egui::Button::selectable(on || i == sel, crate::app::language_label(c)).min_size(egui::vec2(260.0, 0.0)));
                            if resp.clicked() {
                                chosen = Some(c);
                            }
                        });
                    }
                    ui.add_space(6.0);
                    ui.button(t!("gui.close")).clicked()
                });
                if let Some(c) = chosen {
                    self.app.mode = Mode::Normal;
                    self.app.set_language(c);
                } else if r.inner || r.should_close() {
                    self.app.mode = Mode::Normal;
                }
            }
            Mode::Picker(p) => self.picker_dialog(ctx, p),
        }
    }

    fn review_dialog(&mut self, ctx: &egui::Context) {
        let Some(rv) = self.app.review.clone() else { return };
        enum Act {
            Select(usize),
            Book,
            Skip,
            Unskip,
            Edit,
            Close,
        }
        let mut act = None;
        let r = egui::Modal::new(egui::Id::unique("review")).show(ctx, |ui| {
            ui.set_width(640.0);
            ui.heading(rv.title().trim());
            ui.label(RichText::new(t!("gui.review_intro")).weak());
            ui.add_space(6.0);
            egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                for (i, it) in rv.items.iter().enumerate() {
                    let state = match it.status {
                        Status::Open => String::new(),
                        Status::Booked => format!("{} ", t!("gui.status_booked")),
                        Status::Skipped => format!("{} ", t!("gui.status_skipped")),
                    };
                    let text = plain(&format!("{state}{}  {}\n{}", fmt_hm(it.hours), it.label, it.detail));
                    // skipped: struck through (and said in words, for screen readers)
                    let text = if it.status == Status::Skipped { RichText::new(text).strikethrough().weak() } else { RichText::new(text) };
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
            let skipped = rv.items.get(rv.selected).is_some_and(|i| i.status == Status::Skipped);
            ui.horizontal(|ui| {
                if ui.add_enabled(open, egui::Button::new(t!("gui.book"))).on_hover_text(t!("gui.book_hint")).clicked() {
                    act = Some(Act::Book);
                }
                if skipped {
                    if ui.button(t!("gui.unskip")).on_hover_text(t!("gui.unskip_hint")).clicked() {
                        act = Some(Act::Unskip);
                    }
                } else if ui.add_enabled(open, egui::Button::new(t!("gui.skip"))).on_hover_text("N").clicked() {
                    act = Some(Act::Skip);
                }
                if ui.add_enabled(open, egui::Button::new(t!("gui.edit_first"))).on_hover_text(t!("gui.edit_first_hint")).clicked() {
                    act = Some(Act::Edit);
                }
                if ui.button(t!("gui.close")).on_hover_text("Esc").clicked() {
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
            Some(Act::Unskip) => self.app.on_key(key(KeyCode::Char('u'))),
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
            let label = ui.label(t!("gui.search", kind = p.subtitle));
            let resp = ui.add(egui::TextEdit::singleline(&mut self.filter).id(egui::Id::unique("picker_filter")).desired_width(f32::INFINITY)).labelled_by(label.id);
            if !resp.has_focus() && ui.memory(|m| m.focused().is_none()) {
                resp.request_focus();
            }
            ui.label(RichText::new(t!("gui.shown", shown = p.visible.len(), total = p.items.len())).weak());
            ui.add_space(4.0);
            egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                for (n, &i) in p.visible.iter().enumerate() {
                    let it = &p.items[i];
                    let mut text = plain(&it.label);
                    match it.badge {
                        Some(true) => text.push_str(&format!("  ({})", t!("gui.billable"))),
                        Some(false) => text.push_str(&format!("  ({})", t!("gui.not_billable"))),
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
                if ui.add_enabled(!p.visible.is_empty(), egui::Button::new(t!("gui.choose"))).clicked() {
                    choose = Some(p.selected);
                }
                if ui.button(t!("gui.cancel")).clicked() {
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
    let on = t!("gui.arrow_on");
    text.replace("⇥ ", "Tab: ")
        .replace("⇥", "Tab")
        .replace("● ", &format!("{}: ", t!("gui.billable")))
        .replace("○ ", "")
        .replace("✗ ", &format!("{} ", t!("gui.error_prefix")))
        .replace("✓", "")
        .replace("↻", &format!("({})", t!("gui.recurring")))
        .replace("›", ">")
        .replace(" → ", &format!(" {on} "))
        .replace("→ ", &format!("{on} "))
        .replace("→", &on)
        .replace("⏎", "Enter")
        .replace("↑/↓", &t!("gui.key_updown"))
        .replace("↑↓", &t!("gui.key_updown"))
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
    use egui_kittest::kittest::{NodeT, Queryable};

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
            let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|_| Shell { stage, demo: true, dry_run: false, language: crate::i18n::Choice::Fixed(crate::i18n::Lang::En), notice: None });
            settle(&mut h);
            h.check_accessibility();
        }
        // the API key fields appear when chosen
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|_| Shell { stage: Stage::Setup(Box::default()), demo: true, dry_run: false, language: crate::i18n::Choice::Fixed(crate::i18n::Lang::En), notice: None });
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
                // Lab Digital green selections with deep purple text on them
                let sel = contrast(ui.visuals().selection.stroke.color, ui.visuals().selection.bg_fill);
                assert!(sel >= 7.0, "selected text too faint (dark={dark}): {sel:.2}");
                // button text on buttons, field text in fields
                let w = &ui.visuals().widgets;
                let button = contrast(w.inactive.fg_stroke.color, w.inactive.weak_bg_fill);
                assert!(button >= 4.5, "button text too faint (dark={dark}): {button:.2}");
                let field = contrast(ui.visuals().text_color(), ui.visuals().extreme_bg_color);
                assert!(field >= 7.0, "field text too faint (dark={dark}): {field:.2}");
                let text = contrast(ui.visuals().text_color(), bg);
                assert!(text >= 7.0, "text too faint (dark={dark}): {text:.2}");
            });
            out.textures_delta.clear();
            assert_eq!(checked, 4);
        }
    }

    // (the window's font has no ↻: a missing glyph is a panic there, so the badge is plain text)
    #[test]
    fn an_update_shows_a_badge_in_the_header_that_screen_readers_can_read() {
        use crate::i18n::{self, Lang};
        for lang in Lang::ALL {
            i18n::set(lang);
            let mut h = harness();
            assert!(h.query_by_label_contains("10.20.30").is_none());
            h.state_mut().app.on_update(crate::update::Event::Updated { version: "10.20.30".into() });
            settle(&mut h);
            let badge = t!("update.header", version = "10.20.30");
            assert!(h.query_by_label_contains(&badge).is_some(), "{lang:?}: no badge '{badge}'");
            h.check_accessibility();
        }
        i18n::set(Lang::En);
    }

    #[test]
    fn every_language_draws_and_is_accessible() {
        use crate::i18n::{self, Lang};
        for lang in Lang::ALL {
            i18n::set(lang);
            let mut h = harness();
            h.check_accessibility();
            h.get_by_label(&t!("gui.help")).click();
            settle(&mut h);
            h.check_accessibility();
            h.get_by_label(&t!("gui.close")).click();
            settle(&mut h);
            h.get_by_label(&t!("gui.planned")).click();
            wait(&mut h, "planning review", |g| matches!(g.app.mode, Mode::Review));
            h.check_accessibility();
            h.get_by_label(&t!("gui.close")).click();
            wait(&mut h, "review closed", |g| matches!(g.app.mode, Mode::Normal));
            h.state_mut().app.open_language();
            settle(&mut h);
            h.check_accessibility();
            for stage in [Stage::Setup(Box::default()), Stage::Failed("x".into())] {
                let mut s = Harness::builder()
                    .with_size(egui::vec2(900.0, 600.0))
                    .build_eframe(|_| Shell { stage, demo: true, dry_run: false, language: crate::i18n::Choice::Fixed(lang), notice: None });
                settle(&mut s);
                s.check_accessibility();
            }
        }
        i18n::set(Lang::En);
    }

    #[test]
    fn language_menu_switches_the_window() {
        let mut h = harness();
        h.get_by_label("Language").click();
        settle(&mut h);
        h.get_by_label("Deutsch").click();
        settle(&mut h);
        assert_eq!(h.state().app.language, crate::i18n::Choice::Fixed(crate::i18n::Lang::De));
        assert_eq!(crate::i18n::current(), crate::i18n::Lang::De);
        // the window is German now
        h.get_by_label(&t!("gui.today"));
        crate::i18n::set(crate::i18n::Lang::En);
    }

    /// The menu: one dropdown named "Language" (for screen readers), inside the window.
    fn language_menu_reads_in_order<S>(h: &Harness<'static, S>, width: f32) -> egui::Rect {
        let menu = h.get_by_label(&t!("lang.title")).rect();
        assert!(menu.right() <= width + 0.5, "inside the window: {menu:?} at {width}");
        menu
    }

    #[test]
    fn week_arrows_move_a_week_and_stop_at_the_ends() {
        let mut h = harness();
        let today = h.state().app.today;
        // in the current week: no way on, one way back
        assert!(h.get_by_label("Next week").accesskit_node().is_disabled());
        h.get_by_label("Previous week").click();
        settle(&mut h);
        assert_eq!(h.state().app.date, today - chrono::Duration::days(7), "the same weekday, a week earlier");
        h.get_by_label("Next week").click();
        settle(&mut h);
        assert_eq!(h.state().app.date, today);
        // as far back as the app goes: the last step lands on the oldest day, then it stops
        for _ in 0..12 {
            if h.get_by_label("Previous week").accesskit_node().is_disabled() {
                break;
            }
            h.get_by_label("Previous week").click();
            settle(&mut h);
        }
        let oldest = today - chrono::Duration::days(crate::app::MAX_DAYS_BACK);
        assert!(h.state().app.date >= oldest);
        assert!(h.get_by_label("Previous week").accesskit_node().is_disabled());
    }

    #[test]
    fn work_week_button_is_at_the_right_of_the_toolbar() {
        let mut h = harness();
        let button = h.get_by_label("Work week…").rect();
        let help = h.get_by_label("Help").rect();
        assert!(button.left() > help.right(), "after the other buttons: {button:?} {help:?}");
        assert!(button.right() > 1200.0 - 40.0, "at the right: {button:?}");
        h.get_by_label("Work week…").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::WorkWeek { .. }));
    }

    #[test]
    fn day_start_is_its_own_popup_next_to_work_week() {
        let mut h = harness();
        let day_start = h.get_by_label("Day start…").rect();
        let work_week = h.get_by_label("Work week…").rect();
        assert!(day_start.right() <= work_week.left(), "next to Work week…: {day_start:?} {work_week:?}");
        assert!((day_start.center().y - work_week.center().y).abs() < 2.0, "on the same row");
        h.get_by_label("Day start…").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::DayStart { .. }));
        h.get_by_label("Cancel").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::Normal));
    }

    #[test]
    fn start_times_are_a_column_when_the_checkbox_is_ticked() {
        let mut h = harness();
        assert!(!h.state().app.show_start_times);
        assert!(h.query_by_label("Start").is_none(), "no column by default");
        h.get_by_label("Day start…").click();
        settle(&mut h);
        h.get_by_label("Show start times in the day list").click();
        settle(&mut h);
        h.get_by_label("Save").click();
        settle(&mut h);
        assert!(h.state().app.show_start_times);
        let header = h.get_by_label("Start").rect();
        let hours = h.get_by_label("Hours").rect();
        assert!(header.right() <= hours.left(), "the column comes first: {header:?} {hours:?}");
        // the demo's entry of today was booked without a time
        assert!(h.query_by_label("00:00").is_some());
    }

    #[test]
    fn language_and_work_week_stay_right_while_the_other_buttons_wrap() {
        for width in [900.0, 640.0, 480.0, 380.0] {
            let mut h = Harness::builder().with_size(egui::vec2(width, 700.0)).build_eframe(|_| {
                let mut b = FakeBackend::demo();
                b.delay = None;
                let cfg = Config { user: "Demo User".into(), ..Default::default() };
                let mut app = App::new(cfg.clone(), Cache::default(), chrono::Local::now().date_naive());
                let rt = Runtime::start(&mut app, Box::new(b), cfg, true, false);
                Gui::new(app, rt)
            });
            wait(&mut h, "connected", |g| g.app.employee.is_some());
            let work_week = h.get_by_label("Work week…").rect();
            let day_start = h.get_by_label("Day start…").rect();
            assert!(!day_start.intersects(work_week), "{width}: {day_start:?} {work_week:?}");
            let help = h.get_by_label("Help").rect();
            let first = h.get_by_label("Previous day").rect();
            assert!(work_week.right() > width - 40.0, "{width}: Work week at the right: {work_week:?}");
            assert!(first.left() < 40.0, "{width}: the buttons start at the left: {first:?}");
            assert!(work_week.left() >= first.left(), "{width}: {work_week:?}");
            // never on top of one another
            let overlaps = |a: egui::Rect, b: egui::Rect| a.intersects(b);
            assert!(!overlaps(work_week, help), "{width}: {work_week:?} over {help:?}");
            if width <= 480.0 {
                assert!(help.top() > first.bottom() - 1.0, "{width}: Help wraps onto a later row: {help:?} {first:?}");
            }
        }
    }

    #[test]
    fn flagging_is_a_checkbox_in_the_work_week_popup() {
        let mut h = harness();
        assert!(!h.state().app.flag_underbooked, "off by default");
        h.get_by_label("Work week…").click();
        settle(&mut h);
        h.get_by_label("Flag underbooked days").click();
        settle(&mut h);
        h.get_by_label("Save").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::Normal));
        assert!(h.state().app.flag_underbooked);
    }

    #[test]
    fn language_menu_sits_at_the_right_and_reads_in_order() {
        use crate::i18n::{self, Choice, Lang};
        for lang in Lang::ALL {
            i18n::set(lang);
            for width in [1180.0, 760.0] {
                let mut h = Harness::builder().with_size(egui::vec2(width, 700.0)).build_eframe(|_| {
                    let mut b = FakeBackend::demo();
                    b.delay = None;
                    let cfg = Config::default();
                    let mut app = App::new(cfg.clone(), Cache::default(), chrono::Local::now().date_naive());
                    let rt = Runtime::start(&mut app, Box::new(b), cfg, true, false);
                    let mut g = Gui::new(app, rt);
                    g.app.language = Choice::Fixed(lang);
                    g
                });
                wait(&mut h, "connected", |g| g.app.employee.is_some());
                let menu = language_menu_reads_in_order(&h, width);
                // on the first row, with the app's name, at the right
                let name = h.get_by_label("Lazy").rect();
                assert!(menu.top() < name.bottom() && menu.bottom() > name.top(), "{lang:?} {width}: first row: {menu:?} vs {name:?}");
                assert!(menu.right() > width - 40.0, "{lang:?} {width}: at the right: {menu:?}");
                // the buttons are on the rows below, so Tab and screen readers meet the
                // language before them, as the eye does
                let previous = t!("gui.previous_day");
                let prev = h.get_by_label(&previous).rect();
                assert!(prev.top() >= menu.bottom() - 1.0, "{lang:?} {width}: buttons below the menu: {prev:?} {menu:?}");
            }
            // very narrow (or zoomed in): the menu moves to its own line, never over the name
            let mut h = Harness::builder().with_size(egui::vec2(360.0, 700.0)).build_eframe(|_| {
                let mut b = FakeBackend::demo();
                b.delay = None;
                let cfg = Config::default();
                let mut app = App::new(cfg.clone(), Cache::default(), chrono::Local::now().date_naive());
                let rt = Runtime::start(&mut app, Box::new(b), cfg, true, false);
                Gui::new(app, rt)
            });
            wait(&mut h, "connected", |g| g.app.employee.is_some());
            let title = t!("lang.title");
            let menu = h.get_by_label(&title).rect();
            let name = h.get_by_label("Lazy").rect();
            assert!(!menu.intersects(name), "{lang:?}: menu over the name: {menu:?} {name:?}");
            // the setup screens put it at the top right
            let mut s = Harness::builder()
                .with_size(egui::vec2(900.0, 600.0))
                .build_eframe(|_| Shell { stage: Stage::Setup(Box::default()), demo: true, dry_run: false, language: Choice::Fixed(lang), notice: None });
            settle(&mut s);
            let menu = language_menu_reads_in_order(&s, 900.0);
            assert!(menu.right() > 860.0, "{lang:?}: at the right: {menu:?}");
        }
        i18n::set(Lang::En);
    }

    #[test]
    fn a_language_chosen_before_the_timesheet_carries_over() {
        use crate::i18n::{Choice, Lang};
        // not the one saved on this machine (the timesheet reads that from disk)
        let saved = crate::i18n::load_choice().lang();
        let chosen = Lang::ALL.into_iter().find(|l| *l != saved && *l != Lang::En).unwrap();
        // in demo the choice isn't saved, so the timesheet can't read it back
        let mut h = Harness::builder().with_size(egui::vec2(900.0, 600.0)).build_eframe(|_| {
            let mut s = Shell { stage: Stage::Failed(String::new()), demo: true, dry_run: false, language: Choice::Fixed(chosen), notice: None };
            s.stage = s.connect();
            s
        });
        for _ in 0..300 {
            h.step();
            if matches!(h.state().stage, Stage::Main(_)) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let Stage::Main(g) = &h.state().stage else { panic!("the timesheet didn't open") };
        assert_eq!(g.app.language, Choice::Fixed(chosen));
    }

    #[test]
    fn tab_completes_and_esc_clears_the_input() {
        let mut h = harness();
        let field = h.get_by_label("Log hours: tag hours [note]");
        field.focus();
        field.type_text("ren");
        settle(&mut h);
        assert!(!h.state().app.dropdown().is_empty(), "suggestions show");
        h.check_accessibility();
        // Tab takes the first suggestion and keeps the focus in the field
        h.key_press(egui::Key::Tab);
        settle(&mut h);
        assert_eq!(h.state().app.input.text(), "rensa ");
        assert!(h.state().line.starts_with("rensa"));
        // Esc clears the field
        h.key_press(egui::Key::Escape);
        settle(&mut h);
        assert_eq!(h.state().app.input.text(), "");
        assert_eq!(h.state().line, "");
    }

    #[test]
    fn missing_hours_are_asked_in_a_dialog() {
        let mut h = harness();
        let field = h.get_by_label("Log hours: tag hours [note]");
        field.focus();
        field.type_text("tech");
        settle(&mut h);
        h.get_by_label("Log").click();
        settle(&mut h);
        assert!(matches!(h.state().app.mode, Mode::Hours { .. }));
        h.check_accessibility();
        h.get_by_label("How many hours on TECH?").type_text("45m");
        settle(&mut h);
        // the dialog's Log (the other one belongs to the input line behind it)
        h.get_all_by_label("Log").last().unwrap().click();
        wait(&mut h, "logged", |g| toast(g).starts_with("logged"));
        assert!(toast(h.state()).contains("0:45 on TECH"), "{}", toast(h.state()));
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
