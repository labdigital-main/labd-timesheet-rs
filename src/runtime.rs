//! The background threads (Simplicate worker, Jira, Outlook) and the plumbing
//! between them and [`App`], shared by the terminal UI and the window.

use crate::api::Backend;
use crate::app::{self, App};
use crate::calendar;
use crate::config::Config;
use crate::jira;
use crate::update;
use crate::worker::{self, Event, Job};
use chrono::NaiveDate;
use std::sync::mpsc::{Receiver, Sender};

pub struct Runtime {
    jobs: Sender<Job>,
    events: Receiver<Event>,
    jira: Option<(Sender<String>, Receiver<jira::Event>)>,
    outlook: Option<(Sender<NaiveDate>, Receiver<calendar::Event>)>,
    /// looking for a newer version (not with `--demo` or `--dry-run`)
    update: Option<Receiver<update::Event>>,
    /// `--demo`: made-up meetings instead of Outlook
    demo: bool,
}

impl Runtime {
    /// Start the threads for `app` (which gets told what's available).
    pub fn start(app: &mut App, backend: Box<dyn Backend>, cfg: Config, demo: bool, dry_run: bool) -> Runtime {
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
        app.cal_enabled = outlook.is_some() || demo;
        app.cal_memory = calendar::Memory::load((!demo).then(calendar::Memory::path));
        if dry_run {
            app.cal_memory.detach();
        }
        let update = if demo || dry_run { None } else { cfg.update_base().map(update::spawn) };
        let (jobs, events) = worker::spawn(backend, cfg);
        Runtime { jobs, events, jira, outlook, update, demo }
    }

    /// Send what the app queued and feed it what came back. True when the app
    /// may have changed (worth drawing again).
    pub fn pump(&self, app: &mut App) -> bool {
        let mut changed = false;
        for job in app.outbox.drain(..) {
            let _ = self.jobs.send(job);
        }
        if let Some((keys, _)) = &self.jira {
            for key in app.jira_outbox.drain(..) {
                let _ = keys.send(key);
            }
        }
        for day in app.cal_outbox.drain(..).collect::<Vec<_>>() {
            match &self.outlook {
                Some((days, _)) => {
                    let _ = days.send(day);
                }
                None if self.demo => {
                    app.on_calendar(calendar::Event::Events { day, result: Ok(calendar::demo_events(day)) });
                    changed = true;
                }
                None => {}
            }
        }
        let now = chrono::Local::now().date_naive();
        if now != app.today {
            app.today = now; // running past midnight
            changed = true;
        }
        while let Ok(ev) = self.events.try_recv() {
            app.on_event(ev);
            changed = true;
        }
        if let Some((_, titles)) = &self.jira {
            while let Ok(ev) = titles.try_recv() {
                app.on_jira(ev);
                changed = true;
            }
        }
        if let Some((_, cal)) = &self.outlook {
            while let Ok(ev) = cal.try_recv() {
                app.on_calendar(ev);
                changed = true;
            }
        }
        if let Some(updates) = &self.update {
            while let Ok(ev) = updates.try_recv() {
                app.on_update(ev);
                changed = true;
            }
        }
        app.tick();
        // replies to what was just handled
        if !app.outbox.is_empty() || !app.jira_outbox.is_empty() || !app.cal_outbox.is_empty() {
            changed |= self.pump(app);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FakeBackend;
    use crate::cache::Cache;

    fn start(demo: bool, dry_run: bool) -> Runtime {
        let cfg = Config { user: "Jane Doe".into(), ..Default::default() };
        let mut app = App::new(cfg.clone(), Cache::default(), chrono::Local::now().date_naive());
        Runtime::start(&mut app, Box::new(FakeBackend::demo()), cfg, demo, dry_run)
    }

    #[test]
    fn demo_and_dry_run_never_look_for_updates() {
        assert!(start(true, false).update.is_none());
        assert!(start(false, true).update.is_none());
        assert!(start(true, true).update.is_none());
    }
}
