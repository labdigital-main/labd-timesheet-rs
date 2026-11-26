mod api;
mod app;
mod cache;
mod calendar;
mod complete;
mod config;
mod hours;
mod input;
mod jira;
mod oauth;
mod resolve;
mod review;
mod setup;
mod ui;
mod worker;

use anyhow::Result;
use std::time::Duration;

const HELP: &str = "\
timesheet — quick encoding of hours in Simplicate

USAGE:
    timesheet [--dry-run] [--demo]
    timesheet --ls [TAG]
    timesheet --jira-login
    timesheet --outlook-login

OPTIONS:
    -n, --dry-run, --dry
                read from Simplicate but never post or delete hours,
                and don't write ~/.timesheet or the cache
    --demo      run against built-in fake data (no network, no config needed)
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
    const FLAGS: [&str; 11] =
        ["-h", "--help", "-V", "--version", "--demo", "--dry-run", "--dry", "-n", "--ls", "--jira-login", "--outlook-login"];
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

    let (cfg, backend, cache): (config::Config, Box<dyn api::Backend>, cache::Cache) = if demo {
        let cfg = config::Config { user: "Demo User".into(), ..Default::default() };
        (cfg, Box::new(api::FakeBackend::demo()), cache::Cache::load(None))
    } else {
        let mut cfg = config::Config::load()?;
        if !dry_run && let Err(e) = cfg.add_default_jira_url().and_then(|_| cfg.add_default_outlook()) {
            eprintln!("timesheet: could not add defaults to ~/.timesheet: {e:#}");
        }
        let backend = api::HttpBackend::new(cfg.clone(), dry_run)?;
        if cfg.oauth {
            // log in (or refresh) before the TUI takes over the terminal
            let in_tui = terminal.is_some();
            backend.authenticate(&|url| {
                if !in_tui {
                    eprintln!("Log in to Simplicate in your browser. If it didn't open, visit:\n  {url}\n");
                }
            })?;
        }
        (cfg, Box::new(backend), cache::Cache::load(Some(cache::Cache::default_path())))
    };

    if has("--ls") {
        if terminal.take().is_some() {
            ratatui::restore();
        }
        return list(backend, &cfg, args.iter().skip_while(|a| *a != "--ls").nth(1), today);
    }

    let mut cache = cache;
    if dry_run {
        cache.detach();
    }
    let mut app = app::App::new(cfg.clone(), cache, today);
    app.dry_run = dry_run;
    let jira = match cfg.jira_site() {
        Some(site) if !demo => match jira::JiraClient::new(site) {
            Ok(client) => Some(jira::spawn(client)),
            Err(e) => {
                app.toast(app::Level::Error, format!("Jira is unavailable: {e:#}"));
                None
            }
        },
        _ => None,
    };
    app.jira_enabled = jira.is_some();
    let outlook = match cfg.outlook() {
        Some((tenant, client_id)) if !demo => match calendar::Outlook::new(tenant, client_id) {
            Ok(client) => Some(calendar::spawn(client)),
            Err(e) => {
                app.toast(app::Level::Error, format!("Outlook is unavailable: {e:#}"));
                None
            }
        },
        _ => None,
    };
    // demo: made-up meetings
    app.cal_enabled = outlook.is_some() || demo;
    app.cal_memory = calendar::Memory::load((!demo).then(calendar::Memory::path));
    if dry_run {
        app.cal_memory.detach();
    }
    let (jobs, events) = worker::spawn(backend, cfg);

    let mut terminal = terminal.unwrap_or_else(ratatui::init);
    let mut tick = 0usize;
    let result = (|| -> Result<()> {
        loop {
            for job in app.outbox.drain(..) {
                let _ = jobs.send(job);
            }
            if let Some((keys, _)) = &jira {
                for key in app.jira_outbox.drain(..) {
                    let _ = keys.send(key);
                }
            }
            for day in app.cal_outbox.drain(..).collect::<Vec<_>>() {
                match &outlook {
                    Some((days, _)) => {
                        let _ = days.send(day);
                    }
                    None => app.on_calendar(calendar::Event::Events { day, result: Ok(calendar::demo_events(day)) }),
                }
            }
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
            let now = chrono::Local::now().date_naive();
            if now != app.today {
                app.today = now; // running past midnight
            }
            while let Ok(ev) = events.try_recv() {
                app.on_event(ev);
            }
            if let Some((_, titles)) = &jira {
                while let Ok(ev) = titles.try_recv() {
                    app.on_jira(ev);
                }
            }
            if let Some((_, cal)) = &outlook {
                while let Ok(ev) = cal.try_recv() {
                    app.on_calendar(ev);
                }
            }
            app.tick();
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
