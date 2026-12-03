//! Booking from Simplicate's planning (^P) and the Outlook calendar (^O).
//!
//! Both open a review of the selected day: a list of suggestions, each booked
//! with a keypress (through the usual draft flow, so missing choices are asked
//! with the usual pickers) or skipped. Nothing is posted without a keypress.

use crate::api::{Planned, Project};
use crate::app::{App, Draft, Level, Mode};
use crate::calendar::{self, CalEvent};
use crate::hours::fmt_hm;
use crate::t;
use crossterm::event::KeyCode;
use chrono::NaiveDate;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Planning,
    Calendar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Open,
    Booked,
    Skipped,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Origin {
    Planned(Planned),
    Meeting(CalEvent),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub origin: Origin,
    pub hours: f64,
    /// tag to book on; None: the user chooses a project
    pub tag: Option<String>,
    pub ticket: Option<String>,
    /// project, when known up front (planning)
    pub project: Option<Project>,
    pub note: String,
    /// first line in the list
    pub label: String,
    /// second line: what it'll be booked on, and why
    pub detail: String,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub source: Source,
    pub date: NaiveDate,
    pub items: Vec<Suggestion>,
    pub selected: usize,
}

impl Review {
    fn next_open(&self, from: usize) -> Option<usize> {
        let n = self.items.len();
        (0..n).map(|i| (from + i) % n).find(|&i| self.items[i].status == Status::Open)
    }

    fn count(&self, s: Status) -> usize {
        self.items.iter().filter(|i| i.status == s).count()
    }

    pub fn title(&self) -> String {
        let what = match self.source {
            Source::Planning => t!("review.title_planned"),
            Source::Calendar => t!("review.title_calendar"),
        };
        format!(" {what} · {} ", crate::i18n::date(self.date, "%a %-d %b"))
    }
}

/// A yes/no question asked during a calendar review.
#[derive(Debug, Clone, PartialEq)]
pub enum Ask {
    /// book this meeting on `tag` from now on?
    Remember { key: String, tag: String, subject: String, recurring: bool },
    /// skip every occurrence of this recurring meeting?
    SkipSeries { key: String, subject: String },
}

impl Ask {
    pub fn question(&self) -> String {
        match self {
            Ask::Remember { tag, subject, recurring: true, .. } => t!("ask.remember_series", subject = subject, tag = tag),
            Ask::Remember { tag, subject, .. } => t!("ask.remember_subject", subject = subject, tag = tag),
            Ask::SkipSeries { subject, .. } => t!("ask.skip_series", subject = subject),
        }
    }
}

impl App {
    // -------------------------------------------------------------- start

    /// ^P / ^O: review what's planned, or the meetings, of the selected day.
    pub fn start_review(&mut self, source: Source) {
        if self.draft.is_some() {
            return;
        }
        if source == Source::Calendar && !self.cal_enabled {
            self.toast(Level::Info, t!("toast.calendar_off"));
            return;
        }
        if self.employee.is_none() {
            self.toast(Level::Info, t!("toast.still_connecting"));
            return;
        }
        // whatever is typed in the input line stays there: booking doesn't use it
        // always read afresh: plans and meetings change during the day
        let date = self.date;
        match source {
            Source::Planning => {
                self.planned.remove(&date);
                let employee_id = self.employee.as_ref().unwrap().id.clone();
                self.send(crate::worker::Job::Planning { employee_id, date });
            }
            Source::Calendar => {
                self.meetings.remove(&date);
                if !self.cal_outbox.contains(&date) {
                    self.cal_outbox.push(date);
                }
            }
        }
        self.want_review = Some((source, date));
        self.busy = Some(match source {
            Source::Planning => t!("busy.reading_planning"),
            Source::Calendar => t!("busy.reading_calendar"),
        });
        self.try_open_review();
    }

    /// Open the review asked for once its data (and the day's hours) are in.
    pub fn try_open_review(&mut self) {
        let Some((source, date)) = self.want_review else { return };
        if date != self.date {
            self.want_review = None;
            self.busy = None;
            return;
        }
        let ready = match source {
            Source::Planning => self.planned.contains_key(&date),
            Source::Calendar => self.meetings.contains_key(&date),
        };
        // the logged hours (not being reloaded) are needed to not offer what's
        // already booked, and the open projects for names and tags
        let reloading = self.inflight.contains(&format!("week:{}", crate::app::monday_of(date))) || self.inflight.contains("open_projects");
        if !ready || reloading || self.week_hours().is_none() || self.draft.is_some() {
            return;
        }
        self.want_review = None;
        self.busy = None;
        let (items, already) = match source {
            Source::Planning => self.planned_suggestions(date),
            Source::Calendar => self.meeting_suggestions(date),
        };
        if items.is_empty() {
            let day = crate::i18n::date(date, "%a %-d %b");
            let msg = match (source, already > 0) {
                (Source::Planning, false) => t!("toast.nothing_planned", day = day),
                (Source::Planning, true) => t!("toast.nothing_planned_left", day = day, count = already),
                (Source::Calendar, false) => t!("toast.no_meetings", day = day),
                (Source::Calendar, true) => t!("toast.no_meetings_left", day = day, count = already),
            };
            self.toast(Level::Info, msg);
            return;
        }
        // start at the first one still to do (skipped ones are listed too)
        let selected = items.iter().position(|i| i.status == Status::Open).unwrap_or(0);
        self.review = Some(Review { source, date, items, selected });
        self.mode = Mode::Review;
    }

    // -------------------------------------------------------------- suggestions

    /// Tag to book a project on: a remembered tag for it, a configured one, else its number.
    pub fn tag_for_project(&self, p: &Project) -> String {
        self.cache
            .tags_by_recency()
            .into_iter()
            .find(|t| self.cache.tags[*t].project.id == p.id && crate::jira::split_ticket(t).is_none())
            .cloned()
            .or_else(|| {
                let mut tags: Vec<&String> =
                    self.cfg.project_numbers.iter().filter(|(_, n)| !p.project_number.is_empty() && **n == p.project_number).map(|(t, _)| t).collect();
                tags.sort();
                tags.first().map(|t| t.to_string())
            })
            .unwrap_or_else(|| if p.project_number.is_empty() { "PLANNED".into() } else { p.project_number.clone() })
    }

    fn project_by_id(&self, id: &str, fallback_name: &str) -> Project {
        self.open_projects
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .or_else(|| self.cache.tags.values().find(|m| m.project.id == id).map(|m| m.project.clone()))
            .unwrap_or_else(|| Project { id: id.to_string(), name: fallback_name.to_string(), ..Default::default() })
    }

    fn planned_suggestions(&self, date: NaiveDate) -> (Vec<Suggestion>, usize) {
        let entries: Vec<_> = self.day_entries_on(date);
        let mut out = Vec::new();
        let mut already = 0;
        for p in self.planned.get(&date).into_iter().flatten() {
            let logged: f64 = entries
                .iter()
                .filter(|h| h.project.as_ref().is_some_and(|x| x.id == p.project_id))
                .filter(|h| p.service_id.as_ref().is_none_or(|s| h.projectservice.as_ref().is_some_and(|x| x.id == *s)))
                .filter(|h| p.hourtype_id.as_ref().is_none_or(|t| h.hourtype.as_ref().is_some_and(|x| x.id == *t)))
                .map(|h| h.hours)
                .sum();
            let left = ((p.hours - logged) * 100.0).round() / 100.0;
            if left <= 0.0 {
                already += 1;
                continue;
            }
            let fallback = if p.name.is_empty() { t!("review.planned_project") } else { p.name.clone() };
            let project = self.project_by_id(&p.project_id, &fallback);
            let tag = self.tag_for_project(&project);
            let service = if p.service_name.is_empty() { String::new() } else { format!(" › {}", p.service_name) };
            let mut detail = format!("→ {tag}");
            if !p.name.is_empty() {
                detail.push_str(&format!(" · {}", p.name));
            }
            detail.push_str(" · ");
            detail.push_str(&if logged > 0.0 {
                t!("review.planned_logged", planned = fmt_hm(p.hours), logged = fmt_hm(logged))
            } else {
                t!("review.planned", planned = fmt_hm(p.hours))
            });
            out.push(Suggestion {
                origin: Origin::Planned(p.clone()),
                hours: left,
                label: format!("{}{service}", project.name),
                tag: Some(tag),
                ticket: None,
                project: Some(project),
                note: p.name.clone(),
                detail,
                status: Status::Open,
            });
        }
        (out, already)
    }

    fn known_tags(&self) -> HashSet<String> {
        self.cache
            .tags
            .keys()
            .chain(self.cfg.known_tags())
            .filter(|t| t.len() >= 2 && crate::jira::split_ticket(t).is_none())
            .cloned()
            .collect()
    }

    /// Whether a meeting is booked: the memory says so *and* Simplicate has an entry for it on
    /// that day (a note with the meeting's subject). The memory is only a local file: it can say
    /// "booked" for a booking that was never made, or has been removed since, and a meeting
    /// must not stay hidden for that. While the day's hours aren't loaded, the memory is believed.
    fn meeting_booked(&self, e: &CalEvent, date: NaiveDate) -> bool {
        if !self.cal_memory.booked(e) {
            return false;
        }
        let Some(week) = self.weeks.get(&crate::app::monday_of(date)) else { return true };
        let subject = e.subject.trim().to_lowercase();
        week.iter().filter(|h| h.date() == Some(date) && !h.is_leave()).any(|h| {
            let note = h.tag_and_summary().map_or_else(|| h.note.clone(), |(_, summary)| summary).to_lowercase();
            !subject.is_empty() && note.contains(&subject)
        })
    }

    fn meeting_suggestions(&self, date: NaiveDate) -> (Vec<Suggestion>, usize) {
        let known = self.known_tags();
        let mut out = Vec::new();
        let mut already = 0;
        for e in self.meetings.get(&date).into_iter().flatten().filter(|e| e.bookable()) {
            if self.meeting_booked(e, date) {
                already += 1;
                continue;
            }
            let skipped = self.cal_memory.is_skipped(e);
            let hours = e.hours_on(date);
            if hours <= 0.0 {
                continue;
            }
            let remembered = self
                .cal_memory
                .remember
                .get(&e.key())
                .or_else(|| self.cal_memory.remember.get(&calendar::subject_key(&e.subject)))
                .cloned();
            let (tag, ticket, why) = match remembered {
                Some(t) => (Some(t), None, t!("review.why_remembered")),
                None => match calendar::tag_in_subject(&e.subject, &known) {
                    Some((t, k)) => (Some(t), k, t!("review.why_subject")),
                    None => (None, None, String::new()),
                },
            };
            let detail = match &tag {
                Some(t) => {
                    let what = self.memo(t).map(|m| format!(" · {}", m.project.name)).unwrap_or_default();
                    format!("→ {}{what} ({why})", ticket.as_deref().unwrap_or(t))
                }
                None => t!("review.no_project_yet"),
            };
            let recurring = if e.series.is_some() { "  ↻" } else { "" };
            out.push(Suggestion {
                origin: Origin::Meeting(e.clone()),
                hours,
                label: format!("{}–{}  {}{recurring}", e.start.format("%H:%M"), e.end.format("%H:%M"), e.subject),
                tag,
                ticket,
                project: None,
                note: e.subject.clone(),
                detail,
                status: if skipped { Status::Skipped } else { Status::Open },
            });
        }
        (out, already)
    }

    // -------------------------------------------------------------- keys

    pub fn on_key_review(&mut self, code: KeyCode) {
        let Some(r) = self.review.as_mut() else {
            self.mode = Mode::Normal;
            return;
        };
        let n = r.items.len();
        match code {
            KeyCode::Up | KeyCode::Char('k') => r.selected = r.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => r.selected = (r.selected + 1).min(n.saturating_sub(1)),
            KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('b') => self.book_selected(),
            KeyCode::Char('n') | KeyCode::Char('s') | KeyCode::Delete => self.skip_selected(),
            KeyCode::Char('e') => self.edit_selected(),
            KeyCode::Char('u') => self.unskip_selected(),
            KeyCode::Esc | KeyCode::Char('q') => self.close_review(),
            _ => {}
        }
    }

    pub fn on_key_ask(&mut self, ask: Ask, code: KeyCode) {
        let yes = match code {
            KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => true,
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => false,
            _ => {
                self.mode = Mode::Ask(ask);
                return;
            }
        };
        match ask {
            Ask::Remember { key, tag, .. } if yes => {
                self.cal_memory.remember.insert(key, tag.clone());
                self.save_cal_memory();
                self.toast(Level::Success, t!("toast.remembered", tag = tag));
            }
            Ask::SkipSeries { key, subject } if yes => {
                self.cal_memory.skip.insert(key.clone(), subject.clone());
                self.save_cal_memory();
                if let Some(r) = self.review.as_mut() {
                    for it in r.items.iter_mut().filter(|it| matches!(&it.origin, Origin::Meeting(e) if e.key() == key)) {
                        it.status = Status::Skipped;
                    }
                }
                self.toast(Level::Info, t!("toast.series_skipped", subject = subject));
            }
            _ => {}
        }
        self.back_to_review();
    }

    fn selected(&self) -> Option<(usize, Suggestion)> {
        let r = self.review.as_ref()?;
        let s = r.items.get(r.selected)?;
        (s.status == Status::Open).then(|| (r.selected, s.clone()))
    }

    fn book_selected(&mut self) {
        let Some((idx, s)) = self.selected() else { return };
        let date = self.review.as_ref().unwrap().date;
        let (prefer_service, prefer_type) = match &s.origin {
            Origin::Planned(p) => (p.service_id.clone(), p.hourtype_id.clone()),
            Origin::Meeting(_) => (None, None),
        };
        let draft = Draft {
            tag: s.tag.clone().unwrap_or_default(),
            hours: s.hours,
            summary: s.note.clone(),
            date,
            force: false,
            replace: None,
            project: s.project.clone(),
            service: None,
            hourtype: None,
            prefer_service,
            prefer_type,
            service_query: None,
            ticket: s.ticket.clone(),
            typed: s.note.clone(),
            suggestion: Some(idx),
            ask_remember: s.tag.is_none() && matches!(s.origin, Origin::Meeting(_)),
        };
        self.mode = Mode::Normal;
        self.draft = Some(draft);
        self.advance();
    }

    fn skip_selected(&mut self) {
        let Some((idx, s)) = self.selected() else { return };
        self.review.as_mut().unwrap().items[idx].status = Status::Skipped;
        if let Origin::Meeting(e) = &s.origin {
            let date = self.review.as_ref().unwrap().date;
            self.cal_memory.skipped.insert(e.id.clone(), date);
            self.save_cal_memory();
            if e.series.is_some() {
                self.mode = Mode::Ask(Ask::SkipSeries { key: e.key(), subject: e.subject.clone() });
                return;
            }
        }
        self.back_to_review();
    }

    /// Offer a skipped suggestion again (for a meeting: also its series, if skipped).
    pub fn unskip_selected(&mut self) {
        let Some(r) = self.review.as_mut() else { return };
        let idx = r.selected;
        let Some(it) = r.items.get_mut(idx).filter(|it| it.status == Status::Skipped) else { return };
        it.status = Status::Open;
        let Origin::Meeting(e) = it.origin.clone() else { return };
        self.cal_memory.skipped.remove(&e.id);
        if self.cal_memory.skip.remove(&e.key()).is_some() {
            // the whole series is offered again (except occurrences skipped one by one)
            if let Some(r) = self.review.as_mut() {
                for it in r.items.iter_mut() {
                    if let Origin::Meeting(o) = &it.origin
                        && o.key() == e.key()
                        && !self.cal_memory.skipped.contains_key(&o.id)
                        && it.status == Status::Skipped
                    {
                        it.status = Status::Open;
                    }
                }
            }
            self.toast(Level::Info, t!("toast.series_unskipped", subject = e.subject));
        }
        self.save_cal_memory();
    }

    /// Put the suggestion in the input line to change it before logging.
    fn edit_selected(&mut self) {
        let Some((_, s)) = self.selected() else { return };
        let Some(tag) = s.ticket.clone().or(s.tag.clone()) else {
            self.toast(Level::Info, t!("toast.no_tag_yet"));
            return;
        };
        self.input.set(format!("{} {} {}", tag.to_lowercase(), fmt_hm(s.hours), s.note).trim_end());
        self.close_review();
    }

    pub fn close_review(&mut self) {
        if let Some(r) = self.review.take() {
            let (b, s) = (r.count(Status::Booked), r.count(Status::Skipped));
            if b + s > 0 {
                self.toast(Level::Info, t!("toast.review_summary", booked = b, skipped = s));
            }
        }
        self.mode = Mode::Normal;
    }

    /// After booking, skipping or a question: show the review again at the next
    /// open suggestion, or close it when all are done.
    pub fn back_to_review(&mut self) {
        if !matches!(self.mode, Mode::Normal | Mode::Review | Mode::Ask(_)) {
            return;
        }
        let Some(r) = self.review.as_mut() else {
            if matches!(self.mode, Mode::Review) {
                self.mode = Mode::Normal;
            }
            return;
        };
        match r.next_open(r.selected) {
            Some(i) => {
                r.selected = i;
                self.mode = Mode::Review;
            }
            None => {
                let keep = self.toast.clone();
                self.close_review();
                // keep the "logged …" toast rather than the summary
                if keep.as_ref().is_some_and(|t| t.level == Level::Success) {
                    self.toast = keep;
                }
            }
        }
    }

    /// A draft from the review was logged: mark it, maybe ask to remember.
    pub fn review_posted(&mut self, d: &Draft) {
        let Some(idx) = d.suggestion else { return };
        let Some(r) = self.review.as_mut() else { return };
        let Some(s) = r.items.get_mut(idx) else { return };
        s.status = Status::Booked;
        let date = r.date;
        if let Origin::Meeting(e) = s.origin.clone() {
            self.cal_memory.done.insert(e.id.clone(), date);
            self.save_cal_memory();
            if d.ask_remember && !d.tag.is_empty() {
                self.mode = Mode::Ask(Ask::Remember { key: e.key(), tag: d.tag.clone(), subject: e.subject.clone(), recurring: e.series.is_some() });
                return;
            }
        }
        self.back_to_review();
    }

    fn save_cal_memory(&mut self) {
        if let Err(e) = self.cal_memory.save() {
            self.toast(Level::Error, t!("toast.calendar_not_saved", error = format!("{e:#}")));
        }
    }

    // -------------------------------------------------------------- calendar events

    pub fn on_calendar(&mut self, ev: calendar::Event) {
        match ev {
            calendar::Event::Events { day, result: Ok(evs) } => {
                self.meetings.insert(day, evs);
                self.try_open_review();
            }
            calendar::Event::Events { day, result: Err(e) } => {
                if self.want_review.is_some_and(|(s, d)| s == Source::Calendar && d == day) {
                    self.want_review = None;
                    self.busy = None;
                }
                self.toast(Level::Error, t!("toast.outlook_error", error = e));
            }
            calendar::Event::LoginStarted { url } => {
                self.login_link = Some(("Outlook".into(), url));
                let msg = if self.in_window { t!("toast.outlook_login_window") } else { t!("toast.outlook_login") };
                self.toast(Level::Info, msg)
            }
            calendar::Event::LoginDone(Ok(())) => {
                self.login_link = None;
                self.toast(Level::Success, t!("toast.outlook_logged_in"))
            }
            calendar::Event::LoginDone(Err(e)) => {
                self.login_link = None;
                self.toast(Level::Error, t!("toast.outlook_login_failed", error = e))
            }
        }
    }
}
