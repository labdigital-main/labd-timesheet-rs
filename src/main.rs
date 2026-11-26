mod api;
mod app;
mod cache;
mod calendar;
mod complete;
mod config;
#[cfg(feature = "gui")]
mod gui;
mod hours;
mod input;
mod jira;
mod oauth;
mod resolve;
mod review;
mod runtime;
mod setup;
mod start;
mod ui;
mod worker;

use anyhow::Result;
use std::time::Duration;

const HELP: &str = "\
timesheet — quick encoding of hours in Simplicate

Opens a window; in a terminal without a desktop (e.g. over SSH) or with
--tui it runs in the terminal instead.

USAGE:
    timesheet [--dry-run] [--demo] [--tui | --gui]
    timesheet --ls [TAG]
    timesheet --jira-login
    timesheet --outlook-login

OPTIONS:
    -n, --dry-run, --dry
                read from Simplicate but never post or delete hours,
                and don't write ~/.timesheet or the cache
    --demo      run against built-in fake data (no network, no config needed)
    -t, --tui   run in the terminal instead of opening a window
    --gui       always open a window (no fallback to the terminal)
    --ls [TAG]  list matching projects (and their services) for TAG, or all open projects
    --jira-login
                log in to Jira (Atlassian) in the browser, printing the link
    --outlook-login
                log in to Outlook (Microsoft) in the browser, printing the link
    -h, --help  show this help

Configuration is read from ~/.timesheet (shared with the python tool). With
`auth=oauth` you log in through the browser; the login is kept in
~/.config/timesheet-rs/oauth.json.
Tags that look like Jira tickets (ABC-123) get the ticket title as their
description, read from `[jira] url` (default https://labdigital.atlassian.net;
set `url=` to turn this off). The Jira login is kept in
~/.config/timesheet-rs/jira-oauth.json.
^P books from your Simplicate planning, ^O from your Outlook calendar
(`[outlook] tenant` / `client_id`; set `client_id=` to turn it off). The
Outlook login is kept in ~/.config/timesheet-rs/outlook-oauth.json, choices
about meetings in ~/.config/timesheet-rs/calendar.json.
Choices are remembered in ~/.cache/timesheet-rs/cache.json.";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let has = |f: &str| args.iter().any(|a| a == f);
    // refuse anything unknown: a mistyped --dry-run must never run for real
    const FLAGS: [&str; 14] = [
        "-h", "--help", "-V", "--version", "--demo", "--dry-run", "--dry", "-n", "--ls", "--jira-login", "--outlook-login", "--gui",
        "--tui", "-t",
    ];
    let ls_arg = args.iter().position(|a| a == "--ls").map(|i| i + 1);
    for (i, a) in args.iter().enumerate() {
        if !FLAGS.contains(&a.as_str()) && Some(i) != ls_arg {
            eprintln!("timesheet: unknown argument `{a}` (see --help)");
            std::process::exit(2);
        }
    }
    if has("-h") || has("--help") {
        println!("{HELP}");
        return Ok(());
    }
    if has("-V") || has("--version") {
        println!("timesheet {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let demo = has("--demo");
    let force_gui = has("--gui");
    let force_tui = has("--tui") || has("-t");
    if force_gui && force_tui {
        eprintln!("timesheet: --gui and --tui can't be combined");
        std::process::exit(2);
    }
    let dry_run = has("--dry-run") || has("--dry") || has("-n");
    if has("--jira-login") {
        let site = match config::Config::load() {
            Ok(cfg) => cfg.jira_site().map(String::from),
            Err(_) => Some(jira::DEFAULT_URL.to_string()),
        };
        let Some(site) = site else {
            eprintln!("timesheet: Jira is turned off (`[jira] url=` is empty in ~/.timesheet)");
            std::process::exit(1);
        };
        return jira::login_interactive(&site);
    }
    if has("--outlook-login") {
        let cfg = config::Config::load().unwrap_or_default();
        let Some((tenant, client_id)) = cfg.outlook() else {
            eprintln!("timesheet: the Outlook calendar is turned off (`[outlook] client_id=` is empty in ~/.timesheet)");
            std::process::exit(1);
        };
        return calendar::login_interactive(tenant, client_id);
    }
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).is_some();
    let want = choose_ui(Choice {
        force_gui,
        force_tui: force_tui || has("--ls"),
        has_window: cfg!(feature = "gui"),
        mac: cfg!(target_os = "macos"),
        mac_app: launched_as_mac_app(),
        display: env("DISPLAY") || env("WAYLAND_DISPLAY"),
        ssh: env("SSH_CONNECTION") || env("SSH_TTY"),
    });
    match want {
        Ui::Window => {
            #[cfg(feature = "gui")]
            match gui::run(demo, dry_run) {
                Ok(()) => return Ok(()),
                // no window possible (no graphics, …): the terminal UI, when started from one
                Err(e) if !force_gui && std::io::IsTerminal::is_terminal(&std::io::stdout()) => {
                    eprintln!("timesheet: {e:#} — using the terminal instead");
                }
                Err(e) => return Err(e),
            }
        }
        Ui::NoWindowBuild => {
            eprintln!("timesheet: this build has no window (built without the `gui` feature); use --tui");
            std::process::exit(2);
        }
        Ui::Terminal => {}
    }
    let today = chrono::Local::now().date_naive();

    // first run: create ~/.timesheet
    let mut terminal = None;
    let path = config::config_path();
    if !demo && !path.exists() {
        let mut t = ratatui::init();
        match setup::run(&mut t, &path) {
            Ok(Some(_)) => terminal = Some(t),
            Ok(None) => {
                ratatui::restore();
                println!("setup cancelled — nothing written");
                return Ok(());
            }
            Err(e) => {
                ratatui::restore();
                return Err(e);
            }
        }
    }

    let loaded = start::load(demo, dry_run)?;
    if let start::Conn::Http(backend) = &loaded.conn
        && loaded.cfg.oauth
    {
        // log in (or refresh) before the TUI takes over the terminal
        let in_tui = terminal.is_some();
        backend.authenticate(&|url| {
            if !in_tui {
                eprintln!("Log in to Simplicate in your browser. If it didn't open, visit:\n  {url}\n");
            }
        })?;
    }

    if has("--ls") {
        if terminal.take().is_some() {
            ratatui::restore();
        }
        let (cfg, backend, _, _, _) = loaded.backend();
        return list(backend, &cfg, args.iter().skip_while(|a| *a != "--ls").nth(1), today);
    }

    let (mut app, rt) = loaded.start();

    let mut terminal = terminal.unwrap_or_else(ratatui::init);
    let mut tick = 0usize;
    let result = (|| -> Result<()> {
        loop {
            rt.pump(&mut app);
            terminal.draw(|f| ui::draw(f, &app, tick))?;
            if crossterm::event::poll(Duration::from_millis(80))? {
                while crossterm::event::poll(Duration::ZERO)? {
                    if let crossterm::event::Event::Key(k) = crossterm::event::read()? {
                        app.on_key(k);
                    }
                }
            } else {
                tick = tick.wrapping_add(1);
            }
            rt.pump(&mut app);
            if app.quit {
                return Ok(());
            }
        }
    })();
    ratatui::restore();
    result
}

fn list(mut b: Box<dyn api::Backend>, cfg: &config::Config, tag: Option<&String>, today: chrono::NaiveDate) -> Result<()> {
    match tag {
        Some(tag) => {
            let r = resolve::lookup_tag(b.as_mut(), cfg, tag, today)?;
            if r.fallback {
                println!("no project matches {tag}; open projects:");
            }
            for p in &r.candidates {
                println!("{}  {}  [{}]", p.project_number, p.name, p.org());
            }
            if r.candidates.len() == 1 {
                for s in resolve::services(b.as_mut(), &r.candidates[0].id)?.into_iter().filter(|s| resolve::service_open(s, today)) {
                    let types: Vec<String> = s
                        .hour_types
                        .iter()
                        .map(|t| format!("{}{}", t.hourstype.label, if t.billable == Some(true) { " ●" } else { "" }))
                        .collect();
                    println!("    {}  — {}", s.name, types.join(", "));
                }
            }
        }
        None => {
            for p in &resolve::open_projects(b.as_mut(), today)? {
                println!("{}  {}  [{}]", p.project_number, p.name, p.org());
            }
        }
    }
    Ok(())
}

/// Started as `Timesheet.app` (from Finder or the Dock): open the window.
fn launched_as_mac_app() -> bool {
    cfg!(target_os = "macos")
        && std::env::current_exe().is_ok_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// Which interface to start.
#[derive(Debug, PartialEq)]
enum Ui {
    Window,
    Terminal,
    /// --gui on a build without the window
    NoWindowBuild,
}

struct Choice {
    force_gui: bool,
    force_tui: bool,
    /// built with the `gui` feature
    has_window: bool,
    mac: bool,
    mac_app: bool,
    /// Linux: an X11 or Wayland display to open a window on
    display: bool,
    ssh: bool,
}

/// The window by default; the terminal when asked (--tui), when there's no
/// desktop to show a window on (over SSH, a server without one), or in a
/// terminal-only build.
fn choose_ui(c: Choice) -> Ui {
    if c.force_tui {
        return Ui::Terminal;
    }
    if !c.has_window {
        return if c.force_gui { Ui::NoWindowBuild } else { Ui::Terminal };
    }
    if c.force_gui || c.mac_app {
        return Ui::Window;
    }
    let desktop = if c.mac { true } else { c.display };
    if desktop && !c.ssh { Ui::Window } else { Ui::Terminal }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Choice {
        Choice { force_gui: false, force_tui: false, has_window: true, mac: false, mac_app: false, display: true, ssh: false }
    }

    #[test]
    fn window_by_default_terminal_when_it_cant_or_asked() {
        assert_eq!(choose_ui(base()), Ui::Window);
        assert_eq!(choose_ui(Choice { force_tui: true, ..base() }), Ui::Terminal);
        // no desktop, or over SSH (even with X forwarding)
        assert_eq!(choose_ui(Choice { display: false, ..base() }), Ui::Terminal);
        assert_eq!(choose_ui(Choice { ssh: true, ..base() }), Ui::Terminal);
        assert_eq!(choose_ui(Choice { mac: true, display: false, ..base() }), Ui::Window);
        assert_eq!(choose_ui(Choice { mac: true, display: false, ssh: true, ..base() }), Ui::Terminal);
        // the Mac app always opens its window; --gui insists
        assert_eq!(choose_ui(Choice { mac: true, mac_app: true, ssh: true, ..base() }), Ui::Window);
        assert_eq!(choose_ui(Choice { force_gui: true, ssh: true, display: false, ..base() }), Ui::Window);
        // terminal-only build
        assert_eq!(choose_ui(Choice { has_window: false, ..base() }), Ui::Terminal);
        assert_eq!(choose_ui(Choice { has_window: false, force_gui: true, ..base() }), Ui::NoWindowBuild);
    }
}
