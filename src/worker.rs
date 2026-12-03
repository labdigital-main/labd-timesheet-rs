//! Background thread that talks to Simplicate so the UI never blocks.

use crate::api::{Backend, Employee, Hour, Planned, Project, Service};
use crate::config::Config;
use crate::resolve::{self, ProjectLookup};
use chrono::NaiveDate;
use serde_json::Value;
use std::sync::mpsc::{Receiver, Sender, channel};

#[derive(Debug, Clone, PartialEq)]
pub enum Job {
    Init { from: NaiveDate, to: NaiveDate },
    Week { employee_id: String, monday: NaiveDate },
    Lookup { tag: String, date: NaiveDate },
    Services { project_id: String },
    Post { body: Value, replace: Option<String>, moves: Vec<(Value, String)> },
    Delete { id: String },
    OpenProjects { date: NaiveDate },
    /// what's planned for the user on a day
    Planning { employee_id: String, date: NaiveDate },
    /// what's planned for the user in the week from `monday` (side panel)
    PlannedWeek { employee_id: String, monday: NaiveDate },
    /// replace the worker's copy of the config (after adding a tag)
    SetConfig(Box<Config>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKind {
    Init,
    Week,
    Lookup,
    Services,
    Post,
    Delete,
    OpenProjects,
    Planning,
    PlannedWeek,
    SetConfig,
}

impl Job {
    pub fn kind(&self) -> JobKind {
        match self {
            Job::Init { .. } => JobKind::Init,
            Job::Week { .. } => JobKind::Week,
            Job::Lookup { .. } => JobKind::Lookup,
            Job::Services { .. } => JobKind::Services,
            Job::Post { .. } => JobKind::Post,
            Job::Delete { .. } => JobKind::Delete,
            Job::OpenProjects { .. } => JobKind::OpenProjects,
            Job::Planning { .. } => JobKind::Planning,
            Job::PlannedWeek { .. } => JobKind::PlannedWeek,
            Job::SetConfig(_) => JobKind::SetConfig,
        }
    }
}

#[derive(Debug)]
pub enum Event {
    Ready { employee: Employee, history: Vec<Hour> },
    Week { monday: NaiveDate, hours: Vec<Hour> },
    Lookup { tag: String, result: ProjectLookup },
    Services { project_id: String, services: Vec<Service> },
    OpenProjects { projects: Vec<Project> },
    Planning { date: NaiveDate, planned: Vec<Planned> },
    PlannedWeek { monday: NaiveDate, planned: Vec<Planned> },
    Noop,
    /// `moved`: how many later entries were booked again at a later time; `move_errors`: those that failed
    Posted { replaced: Option<Result<(), String>>, moved: usize, move_errors: Vec<String> },
    Deleted { id: String },
    Failed { job: Job, error: String },
}

pub fn spawn(mut backend: Box<dyn Backend>, mut cfg: Config) -> (Sender<Job>, Receiver<Event>) {
    let (job_tx, job_rx) = channel::<Job>();
    let (ev_tx, ev_rx) = channel::<Event>();
    std::thread::spawn(move || {
        for job in job_rx {
            if let Job::SetConfig(c) = job {
                cfg = *c;
                continue;
            }
            let ev = run(backend.as_mut(), &cfg, job.clone()).unwrap_or_else(|e| Event::Failed {
                job,
                error: format!("{e:#}"),
            });
            if ev_tx.send(ev).is_err() {
                break;
            }
        }
    });
    (job_tx, ev_rx)
}

pub fn run(b: &mut dyn Backend, cfg: &Config, job: Job) -> anyhow::Result<Event> {
    Ok(match job {
        Job::Init { from, to } => {
            let employee = b.current_employee()?;
            let history = b.hours(&employee.id, from, to)?;
            Event::Ready { employee, history }
        }
        Job::Week { employee_id, monday } => {
            let hours = b.hours(&employee_id, monday, monday + chrono::Duration::days(6))?;
            Event::Week { monday, hours }
        }
        Job::Lookup { tag, date } => {
            let result = resolve::lookup_tag(b, cfg, &tag, date)?;
            Event::Lookup { tag, result }
        }
        Job::Services { project_id } => {
            let services = resolve::services(b, &project_id)?;
            Event::Services { project_id, services }
        }
        Job::Post { body, replace, moves } => {
            b.post_hours(&body)?;
            let replaced = replace.map(|id| b.delete_hours(&id).map_err(|e| format!("{e:#}")));
            // the entries that were in the way: each is booked again later, then the old one goes
            let (mut moved, mut move_errors) = (0, Vec::new());
            for (body, old) in moves {
                match b.post_hours(&body).and_then(|_| b.delete_hours(&old)) {
                    Ok(()) => moved += 1,
                    Err(e) => move_errors.push(format!("{e:#}")),
                }
            }
            Event::Posted { replaced, moved, move_errors }
        }
        Job::SetConfig(_) => Event::Noop,
        Job::OpenProjects { date } => Event::OpenProjects { projects: resolve::open_projects(b, date)? },
        Job::Planning { employee_id, date } => {
            Event::Planning { date, planned: b.planning(&employee_id, date, date + chrono::Duration::days(1))? }
        }
        Job::PlannedWeek { employee_id, monday } => {
            Event::PlannedWeek { monday, planned: b.planning(&employee_id, monday, monday + chrono::Duration::days(7))? }
        }
        Job::Delete { id } => {
            b.delete_hours(&id)?;
            Event::Deleted { id }
        }
    })
}
