//! Application state and the submit -> resolve -> pick -> post state machine.
//!
//! The app never performs IO itself: it pushes `Job`s to `outbox` and reacts
//! to `Event`s, which keeps it fully testable without a terminal or network.

use crate::api::{Employee, Hour, Named, Planned, Project, Service, ServiceHourType, hours_payload};
use crate::calendar::{self, CalEvent};
use crate::review::{Ask, Review};
use crate::cache::{Cache, Stats, TagMemo};
use crate::config::Config;
use crate::hours::{fmt_hm, parse_hours};
use crate::input::LineInput;
use crate::jira;
use crate::resolve::{ProjectLookup, service_open};
use crate::settings::WorkWeek;
use crate::t;
use crate::worker::{Event, Job, JobKind};
use chrono::{Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Instant;

pub const MAX_DAYS_BACK: i64 = 60;
/// Past days older than this aren't flagged as underbooked: by then hours are locked. The
/// history the app reads at start-up, and how far back it goes, are the same.
pub const FLAG_DAYS_BACK: i64 = MAX_DAYS_BACK;

// ---------------------------------------------------------------- input parsing

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub tag: String,
    /// `tag!` -> always show pickers
    pub force: bool,
    pub hours: Option<Result<f64, String>>,
    pub summary: String,
    /// whether the user finished typing the tag (typed a space or `/` after it)
    pub tag_done: bool,
    /// `tag/service` -> service query
    pub service: Option<String>,
    /// the ticket key (`ABC-123`) when the tag is a ticket; `tag` is then its prefix
    /// (`ABC`), which resolves and is remembered like any other tag
    pub ticket: Option<String>,
}

impl Parsed {
    /// The tag as written in the note: the ticket key, else the tag.
    pub fn label(&self) -> &str {
        self.ticket.as_deref().unwrap_or(&self.tag)
    }
}

pub fn parse_line(text: &str, cfg: &Config) -> Option<Parsed> {
    let trimmed = text.trim_start();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let token = parts.next().filter(|s| !s.is_empty())?;
    let rest = parts.next();
    let force = token.ends_with('!');
    let (raw_tag, service) = match token.split_once('/') {
        Some((t, s)) => (t, Some(s.trim_end_matches('!').to_string()).filter(|s| !s.is_empty())),
        None => (token, None),
    };
    let force = force || raw_tag.ends_with('!');
    let raw_tag = raw_tag.trim_end_matches('!');
    let mut tag = raw_tag.to_uppercase();
    if let Some(t) = cfg.tickets.get(&tag) {
        tag = t.clone();
    }
    let ticket = jira::split_ticket(&tag).map(|(prefix, key)| {
        tag = prefix;
        key
    });
    let (hours, summary) = match rest.map(str::trim_start) {
        Some(r) if !r.is_empty() => {
            let mut p = r.splitn(2, char::is_whitespace);
            let h = p.next().unwrap_or_default();
            (Some(parse_hours(h)), p.next().unwrap_or_default().trim().to_string())
        }
        _ => (None, String::new()),
    };
    let tag_done = rest.is_some() || token.contains('/');
    Some(Parsed { tag, force, hours, summary, tag_done, service, ticket })
}

pub fn make_note(tag: &str, summary: &str) -> String {
    if summary.is_empty() { format!("[{tag}]") } else { format!("[{tag}] {summary}") }
}

pub fn monday_of(d: NaiveDate) -> NaiveDate {
    d - Duration::days(d.weekday().num_days_from_monday() as i64)
}

// ---------------------------------------------------------------- picker

#[derive(Debug, Clone)]
pub struct PickItem {
    pub label: String,
    pub detail: String,
    pub badge: Option<bool>, // billable marker
}

#[derive(Debug, Clone)]
pub enum PickData {
    Projects(Vec<Project>),
    Services(Vec<Service>),
    Types(Vec<ServiceHourType>),
}

#[derive(Debug, Clone)]
pub struct Picker {
    pub title: String,
    pub subtitle: String,
    pub items: Vec<PickItem>,
    pub data: PickData,
    pub filter: LineInput,
    pub visible: Vec<usize>,
    pub selected: usize,
}

impl Picker {
    fn new(title: String, subtitle: String, items: Vec<PickItem>, data: PickData, preselect: Option<usize>) -> Self {
        let mut p = Picker {
            title,
            subtitle,
            visible: (0..items.len()).collect(),
            items,
            data,
            filter: LineInput::default(),
            selected: 0,
        };
        if let Some(i) = preselect {
            p.selected = p.visible.iter().position(|v| *v == i).unwrap_or(0);
        }
        p
    }

    pub fn refilter(&mut self) {
        let f = self.filter.text();
        if f.trim().is_empty() {
            self.visible = (0..self.items.len()).collect();
        } else {
            let m = SkimMatcherV2::default();
            let mut scored: Vec<(i64, usize)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, it)| m.fuzzy_match(&format!("{} {}", it.label, it.detail), f.trim()).map(|s| (s, i)))
                .collect();
            scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
            self.visible = scored.into_iter().map(|(_, i)| i).collect();
        }
        self.selected = 0;
    }

    pub fn current(&self) -> Option<usize> {
        self.visible.get(self.selected).copied()
    }
}

// ---------------------------------------------------------------- week breakdown

/// One project in the side panel.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectRow {
    pub id: String,
    pub name: String,
    pub booked: f64,
    /// hours planned on it this week; None: not planned
    pub planned: Option<f64>,
}

/// How a project's booked hours compare to its planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Balance {
    NotPlanned,
    Under,
    OnPlan,
    Over,
}

impl ProjectRow {
    pub fn balance(&self) -> Balance {
        match self.planned {
            None => Balance::NotPlanned,
            Some(p) if self.booked > p + 0.009 => Balance::Over,
            Some(p) if self.booked < p - 0.009 => Balance::Under,
            Some(_) => Balance::OnPlan,
        }
    }
}

/// The side panel: booked per project against the planning, leave, totals.
#[derive(Debug, Clone, PartialEq)]
pub struct Breakdown {
    pub rows: Vec<ProjectRow>,
    /// leave and holidays per kind
    pub leave: Vec<(String, f64)>,
    /// everything booked this week, leave included
    pub booked: f64,
    /// everything planned this week; None while unknown
    pub planned: Option<f64>,
    pub planning_failed: bool,
}

// ---------------------------------------------------------------- state

#[derive(Debug, Clone)]
pub struct Draft {
    pub tag: String,
    pub hours: f64,
    pub summary: String,
    pub date: NaiveDate,
    pub force: bool,
    pub replace: Option<String>,
    pub project: Option<Project>,
    pub service: Option<Service>,
    pub hourtype: Option<ServiceHourType>,
    /// preferred service / type ids (from an entry being edited)
    pub prefer_service: Option<String>,
    pub prefer_type: Option<String>,
    /// `tag/service` query
    pub service_query: Option<String>,
    /// ticket key (`ABC-123`) when the tag is a ticket; `tag` is then its prefix
    pub ticket: Option<String>,
    /// note as typed (without the remembered one), combined with the ticket title
    pub typed: String,
    /// index of the review suggestion this draft books
    pub suggestion: Option<usize>,
    /// a meeting booked on a project the user chose: ask to remember it
    pub ask_remember: bool,
}

/// What we know about a Jira ticket's title.
#[derive(Debug, Clone, PartialEq)]
pub enum JiraTitle {
    Pending(Instant),
    Found(String),
    /// no such ticket (or not visible)
    Missing,
    Failed(String),
}

/// How long an entry waits for a ticket title before it's logged without one.
pub const JIRA_WAIT: std::time::Duration = std::time::Duration::from_secs(12);

#[derive(Debug, Clone)]
pub enum Mode {
    Normal,
    Picker(Picker),
    ConfirmDelete(Hour),
    Help,
    /// suggestions from the planning or the calendar ([`App::review`])
    Review,
    Ask(Ask),
    /// choosing the language: the highlighted option of [`language_options`]
    Language(usize),
    /// asking how many hours: a tag (or project) was entered without them
    Hours { tag: String, input: LineInput, error: Option<String> },
    /// asking for the hours of a work week (F4): `8 8 8 8 0`
    /// `from`: the Monday of the week it starts to apply
    /// `flag`: whether underbooked days are flagged (the popup's checkbox)
    WorkWeek { input: LineInput, error: Option<String>, from: NaiveDate, flag: bool },
    /// F7: the time a working day starts
    DayStart { input: LineInput, error: Option<String>, show: bool },
}

/// How a day stands against its target.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DayState {
    /// no hours expected (a weekend, a day off)
    Inactive,
    /// the target is met
    Done,
    /// more than the target
    Over,
    /// today, under the target: still time
    Due,
    /// a past day, under the target
    Missed,
    /// a past day under the target that the user dismissed
    Dismissed,
    /// nothing to say yet: a day to come, or hours not loaded
    Open,
}


/// The languages to choose from: the system's, then each one.
pub fn language_options() -> Vec<crate::i18n::Choice> {
    let mut v = vec![crate::i18n::Choice::System];
    v.extend(crate::i18n::Lang::ALL.map(crate::i18n::Choice::Fixed));
    v
}

/// How a language choice is shown: each language in itself; the system choice
/// says which language that is.
pub fn language_label(c: crate::i18n::Choice) -> String {
    match c {
        crate::i18n::Choice::System => t!("lang.system", lang = crate::i18n::system().native()),
        crate::i18n::Choice::Fixed(l) => l.native().to_string(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub level: Level,
    pub text: String,
    pub at: Instant,
}

pub struct App {
    pub cfg: Config,
    pub cache: Cache,
    pub stats: Stats,
    pub today: NaiveDate,
    pub date: NaiveDate,
    pub employee: Option<Employee>,
    pub init_error: bool,
    pub weeks: HashMap<NaiveDate, Vec<Hour>>,
    pub lookups: HashMap<String, ProjectLookup>,
    pub services: HashMap<String, Vec<Service>>,
    pub input: LineInput,
    pub selected: Option<usize>,
    pub mode: Mode,
    pub draft: Option<Draft>,
    pub editing: Option<Hour>,
    pub busy: Option<String>,
    pub toast: Option<Toast>,
    pub inflight: HashSet<String>,
    pub outbox: Vec<Job>,
    /// open projects, for completion
    pub open_projects: Vec<Project>,
    /// highlighted dropdown item (None: nothing chosen yet, Tab takes the first)
    pub dd_sel: Option<usize>,
    /// token for which the dropdown was closed with esc
    pub dd_dismissed: Option<String>,
    /// keys typed while an entry is being posted, replayed afterwards
    pub typeahead: Vec<KeyEvent>,
    /// tags bound to a project from the dropdown, saved once the entry is logged
    pub bound_tags: HashSet<String>,
    /// config change to mention when the entry is logged
    pub saved_note: Option<String>,
    /// ticket titles are looked up in Jira
    pub jira_enabled: bool,
    /// the version Lazy has replaced itself with while running: it takes a restart
    pub updated_to: Option<String>,
    pub jira: HashMap<String, JiraTitle>,
    /// ticket keys to look up (sent to the Jira thread)
    pub jira_outbox: Vec<String>,
    /// a Jira or Outlook browser login in progress: (service, login page)
    pub login_link: Option<(String, String)>,
    /// planned assignments per day (Simplicate's capacity planner)
    pub planned: HashMap<NaiveDate, Vec<Planned>>,
    /// Outlook meetings per day
    pub meetings: HashMap<NaiveDate, Vec<CalEvent>>,
    /// planned assignments per week (by Monday), hours for the whole week
    pub planned_weeks: HashMap<NaiveDate, Vec<Planned>>,
    /// weeks whose planning couldn't be read (the panel says so)
    pub planning_failed: HashSet<NaiveDate>,
    /// show the side panel (F2), on terminals wide enough
    pub panel: bool,
    /// the Outlook calendar is available
    pub cal_enabled: bool,
    /// days to read from the calendar (sent to the calendar thread)
    pub cal_outbox: Vec<NaiveDate>,
    /// decisions about meetings, kept between runs
    pub cal_memory: calendar::Memory,
    /// the open review of planned work or meetings
    pub review: Option<Review>,
    /// a review asked for, opened once its data is in
    pub want_review: Option<(crate::review::Source, NaiveDate)>,
    pub dry_run: bool,
    /// shown in the window (not the terminal): messages mention buttons, not commands
    pub in_window: bool,
    /// the language: the system's, or chosen (F3)
    pub language: crate::i18n::Choice,
    /// hours expected Monday to Friday, from a Monday onwards (F4)
    pub work_weeks: BTreeMap<NaiveDate, WorkWeek>,
    /// whether days under their target are flagged: orange today, red when past (F4)
    pub flag_underbooked: bool,
    /// a column with the start time of each entry in the day list
    pub show_start_times: bool,
    /// the time a working day starts (F4): entries are booked from there, one after the other
    pub day_start: NaiveTime,
    /// where the entries just posted on a day end, until the day's hours are read again
    recent_end: HashMap<NaiveDate, NaiveTime>,
    /// past days allowed to stay underbooked (F5)
    pub dismissed: BTreeSet<NaiveDate>,
    pub quit: bool,
}

fn job_key(job: &Job) -> String {
    match job {
        Job::Init { .. } => "init".into(),
        Job::Week { monday, .. } => format!("week:{monday}"),
        Job::Lookup { tag, .. } => format!("lookup:{tag}"),
        Job::Services { project_id, .. } => format!("services:{project_id}"),
        Job::Post { .. } => "post".into(),
        Job::Delete { id } => format!("delete:{id}"),
        Job::OpenProjects { .. } => "open_projects".into(),
        Job::Planning { date, .. } => format!("planning:{date}"),
        Job::PlannedWeek { monday, .. } => format!("planned_week:{monday}"),
        Job::SetConfig(_) => "config".into(),
    }
}

impl App {
    pub fn new(cfg: Config, cache: Cache, today: NaiveDate) -> Self {
        let flag_underbooked = cfg.flag_underbooked;
        let mut app = App {
            cfg,
            cache,
            stats: Stats::default(),
            today,
            date: today,
            employee: None,
            init_error: false,
            weeks: HashMap::new(),
            lookups: HashMap::new(),
            services: HashMap::new(),
            input: LineInput::default(),
            selected: None,
            mode: Mode::Normal,
            draft: None,
            editing: None,
            busy: None,
            toast: None,
            inflight: HashSet::new(),
            outbox: Vec::new(),
            open_projects: Vec::new(),
            dd_sel: None,
            dd_dismissed: None,
            typeahead: Vec::new(),
            bound_tags: HashSet::new(),
            saved_note: None,
            jira_enabled: false,
            updated_to: None,
            jira: HashMap::new(),
            jira_outbox: Vec::new(),
            login_link: None,
            planned: HashMap::new(),
            meetings: HashMap::new(),
            planned_weeks: HashMap::new(),
            planning_failed: HashSet::new(),
            panel: true,
            cal_enabled: false,
            cal_outbox: Vec::new(),
            cal_memory: calendar::Memory::default(),
            review: None,
            want_review: None,
            dry_run: false,
            in_window: false,
            language: crate::i18n::Choice::System,
            work_weeks: BTreeMap::new(),
            flag_underbooked,
            show_start_times: false,
            day_start: crate::settings::default_day_start(),
            recent_end: HashMap::new(),
            dismissed: BTreeSet::new(),
            quit: false,
        };
        app.send(Job::Init { from: today - Duration::days(MAX_DAYS_BACK), to: today });
        app
    }

    /// Show text in this language from now on; remembered (except in dry-run or
    /// demo, which save nothing).
    pub fn set_language(&mut self, choice: crate::i18n::Choice) {
        self.language = choice;
        crate::i18n::set(choice.lang());
        if !self.dry_run
            && self.cfg.path.is_some()
            && let Err(e) = crate::i18n::save_choice(choice)
        {
            self.toast(Level::Error, t!("toast.language_not_saved", error = format!("{e:#}")));
            return;
        }
        self.toast(Level::Info, t!("toast.language", lang = language_label(choice)));
    }

    /// Take the saved work week and dismissals (not the language: that has its own path).
    pub fn use_settings(&mut self, s: crate::settings::Settings) {
        self.work_weeks = s.work_weeks;
        self.day_start = s.day_start;
        self.show_start_times = s.show_start_times;
        // a dismissal older than the flag window can't matter any more
        let oldest = self.today - Duration::days(FLAG_DAYS_BACK);
        self.dismissed = s.dismissed.into_iter().filter(|d| *d >= oldest).collect();
    }

    /// Change a setting and keep it (except in dry-run or demo, which save nothing).
    /// Returns whether it is saved or didn't need to be; says what went wrong if not.
    fn save_setting(&mut self, change: impl FnOnce(&mut crate::settings::Settings)) -> Result<(), String> {
        if self.dry_run || self.cfg.path.is_none() {
            return Ok(());
        }
        crate::settings::update(change).map_err(|e| format!("{e:#}"))
    }

    /// The work week in force on a day.
    pub fn work_week_on(&self, d: NaiveDate) -> WorkWeek {
        crate::settings::work_week_on(&self.work_weeks, d)
    }

    /// Hours expected on a day: its place in the work week (none at weekends).
    pub fn day_target(&self, d: NaiveDate) -> f64 {
        self.work_week_on(d).get(d.weekday().num_days_from_monday() as usize).copied().unwrap_or(0.0)
    }

    /// Hours expected in the week on show.
    pub fn week_target(&self) -> f64 {
        self.work_week_on(self.monday()).iter().sum()
    }

    /// Hours booked on a day, as (work, leave); None while its week isn't loaded.
    pub fn day_split(&self, d: NaiveDate) -> Option<(f64, f64)> {
        let week = self.weeks.get(&monday_of(d))?;
        let (mut work, mut leave) = (0.0, 0.0);
        for h in week.iter().filter(|h| h.date() == Some(d)) {
            if h.is_leave() { leave += h.hours } else { work += h.hours }
        }
        Some((work, leave))
    }

    /// Where a day stands: done, still due (today), missed (earlier), …
    pub fn day_state(&self, d: NaiveDate) -> DayState {
        let target = self.day_target(d);
        if target <= 0.0 {
            return DayState::Inactive;
        }
        let Some((work, leave)) = self.day_split(d) else { return DayState::Open };
        let total = work + leave;
        if work <= 0.0 && leave > 0.0 && leave >= target - 0.01 {
            // a whole day off is a complete day, however much leave it is
            DayState::Done
        } else if total > target + 0.01 {
            DayState::Over
        } else if total >= target - 0.01 {
            DayState::Done
        } else if d > self.today || !self.flag_underbooked {
            DayState::Open
        } else if d == self.today {
            DayState::Due
        } else if (self.today - d).num_days() > FLAG_DAYS_BACK {
            DayState::Open
        } else if self.dismissed.contains(&d) {
            DayState::Dismissed
        } else {
            DayState::Missed
        }
    }

    /// F5, or the button: stop (or start again) flagging a past day as underbooked.
    pub fn toggle_dismiss(&mut self, d: NaiveDate) {
        let state = self.day_state(d);
        let on = state == DayState::Missed;
        if !on && state != DayState::Dismissed {
            self.toast(Level::Info, t!("toast.dismiss_na"));
            return;
        }
        if on { self.dismissed.insert(d) } else { self.dismissed.remove(&d) };
        let day = crate::i18n::date(d, "%A %-d %B");
        let oldest = self.today - Duration::days(FLAG_DAYS_BACK);
        if let Err(e) = self.save_setting(|s| {
            s.dismissed.retain(|x| *x >= oldest);
            if on { s.dismissed.insert(d) } else { s.dismissed.remove(&d) };
        }) {
            self.toast(Level::Error, t!("toast.settings_not_saved", error = e));
            return;
        }
        self.toast(Level::Info, if on { t!("toast.dismissed", day = day) } else { t!("toast.flagged", day = day) });
    }

    /// The past days still flagged as underbooked, oldest first (today isn't one).
    pub fn underbooked_days(&self) -> Vec<NaiveDate> {
        (1..=FLAG_DAYS_BACK).rev().map(|n| self.today - Duration::days(n)).filter(|d| self.day_state(*d) == DayState::Missed).collect()
    }

    /// Flagged days in the week on show.
    pub fn underbooked_this_week(&self) -> usize {
        let monday = self.monday();
        (0..7).filter(|n| self.day_state(monday + Duration::days(*n)) == DayState::Missed).count()
    }

    /// F6: on to the next underbooked day after this one (the oldest when there is none later).
    pub fn jump_underbooked(&mut self) {
        let days = self.underbooked_days();
        match days.iter().find(|d| **d > self.date).or(days.first()) {
            Some(d) => self.set_date(*d),
            None if !self.flag_underbooked => self.toast(Level::Info, t!("toast.flagging_off")),
            None => self.toast(Level::Info, t!("toast.no_underbooked")),
        }
    }

    /// F4: change the work week, from this week onwards unless a start date is typed (only
    /// when nothing else is going on).
    pub fn open_work_week(&mut self) {
        if self.draft.is_none() && matches!(self.mode, Mode::Normal) {
            let mut input = LineInput::default();
            input.set(&crate::settings::format_work_week(&self.work_week_on(self.today)));
            self.mode = Mode::WorkWeek { input, error: None, from: monday_of(self.today), flag: self.flag_underbooked };
        }
    }

    /// The work week asked for: keep it, or say what's wrong.
    pub fn confirm_work_week(&mut self, text: &str) {
        let Mode::WorkWeek { error, from, flag, .. } = &mut self.mode else { return };
        let (from, flag) = (*from, *flag);
        match crate::settings::parse_work_week_from(text) {
            Ok(crate::settings::WorkWeekLine { week, start }) => {
                self.mode = Mode::Normal;
                // a start date counts from the Monday of its week
                let from = start.map_or(from, monday_of);
                // from then on: later changes are replaced, earlier weeks stay as they were
                self.work_weeks.retain(|k, _| *k < from);
                self.work_weeks.insert(from, week);
                self.flag_underbooked = flag;
                let weeks = self.work_weeks.clone();
                // the flag lives in ~/.timesheet; dry-run and demo save nothing
                let saved = if self.dry_run || self.cfg.path.is_none() {
                    self.cfg.flag_underbooked = flag;
                    Ok(())
                } else {
                    self.cfg.set_flag_underbooked(flag).map_err(|e| format!("{e:#}"))
                };
                if let Err(e) = saved.and_then(|()| self.save_setting(|s| {
                    s.work_weeks = weeks;
                })) {
                    self.toast(Level::Error, t!("toast.settings_not_saved", error = e));
                    return;
                }
                let hours = crate::hours::fmt_hm(week.iter().sum());
                self.toast(Level::Info, t!("toast.work_week", hours = hours, date = crate::i18n::date(from, "%-d %B")));
            }
            Err(e) => *error = Some(e),
        }
    }

    /// F7: change the time a working day starts (only when nothing else is going on).
    pub fn open_day_start(&mut self) {
        if self.draft.is_none() && matches!(self.mode, Mode::Normal) {
            let mut input = LineInput::default();
            input.set(&crate::settings::format_time(self.day_start));
            self.mode = Mode::DayStart { input, error: None, show: self.show_start_times };
        }
    }

    /// The day start asked for: keep it, or say what's wrong. It applies to entries booked
    /// from now on; the ones already booked stay where they are.
    pub fn confirm_day_start(&mut self, text: &str) {
        let Mode::DayStart { error, show, .. } = &mut self.mode else { return };
        let show = *show;
        match crate::settings::parse_day_start(text) {
            Ok(time) => {
                self.mode = Mode::Normal;
                self.day_start = time;
                self.show_start_times = show;
                if let Err(e) = self.save_setting(|s| {
                    s.day_start = time;
                    s.show_start_times = show;
                }) {
                    self.toast(Level::Error, t!("toast.settings_not_saved", error = e));
                    return;
                }
                self.toast(Level::Info, t!("toast.day_start", time = crate::settings::format_time(time)));
            }
            Err(e) => *error = Some(e),
        }
    }

    /// The hours asked for: log the entry with them, or say what's wrong.
    pub fn confirm_hours(&mut self, text: &str) {
        let Mode::Hours { error, .. } = &mut self.mode else { return };
        match parse_hours(text) {
            Ok(_) => {
                // `tag` -> `tag 1.30`: the line had no hours, so nothing follows the tag
                let line = self.input.text();
                let token = line.split_whitespace().next().unwrap_or_default().to_string();
                self.input.set(&format!("{token} {}", text.trim()));
                self.mode = Mode::Normal;
                self.submit();
            }
            Err(e) => *error = Some(e),
        }
    }

    /// F3: choose the language (only when nothing else is going on).
    pub fn open_language(&mut self) {
        if self.draft.is_none() && matches!(self.mode, Mode::Normal) {
            let i = language_options().iter().position(|c| *c == self.language).unwrap_or(0);
            self.mode = Mode::Language(i);
        }
    }

    pub(crate) fn send(&mut self, job: Job) {
        // config updates are never de-duplicated
        if matches!(job, Job::SetConfig(_)) || self.inflight.insert(job_key(&job)) {
            self.outbox.push(job);
        }
    }

    pub fn toast(&mut self, level: Level, text: impl Into<String>) {
        self.toast = Some(Toast { level, text: text.into(), at: Instant::now() });
    }

    // ------------------------------------------------------------ views

    pub fn monday(&self) -> NaiveDate {
        monday_of(self.date)
    }

    pub fn week_hours(&self) -> Option<&Vec<Hour>> {
        self.weeks.get(&self.monday())
    }

    pub fn day_entries(&self) -> Vec<&Hour> {
        self.day_entries_on(self.date)
    }

    /// The day's entries, earliest start first (Simplicate lists the latest first). Entries
    /// that start at the same time, such as those booked without one, keep their order.
    pub fn day_entries_on(&self, date: NaiveDate) -> Vec<&Hour> {
        let mut entries: Vec<&Hour> = self
            .weeks
            .get(&monday_of(date))
            .map(|w| w.iter().filter(|h| h.date() == Some(date)).collect())
            .unwrap_or_default();
        entries.sort_by_key(|h| h.start());
        entries
    }

    pub fn selected_entry(&self) -> Option<&Hour> {
        let entries = self.day_entries();
        self.selected.and_then(|i| entries.get(i).copied())
    }

    pub fn loading_week(&self) -> bool {
        self.inflight.contains(&format!("week:{}", self.monday()))
    }

    pub fn parsed(&self) -> Option<Parsed> {
        parse_line(&self.input.text(), &self.cfg)
    }

    /// Tag of an existing entry: from its note, else a known tag for its project.
    pub fn tag_for_entry(&self, h: &Hour) -> Option<String> {
        if let Some((tag, _)) = h.tag_and_summary() {
            return Some(tag);
        }
        let pid = h.project.as_ref()?.id.as_str();
        self.cache
            .tags_by_recency()
            .into_iter()
            .find(|t| self.cache.tags[*t].project.id == pid)
            .cloned()
    }

    /// Completion candidates for `prefix` (uppercased), most recent first.
    pub fn completions(&self, prefix: &str) -> Vec<String> {
        let prefix = prefix.to_uppercase();
        if prefix.is_empty() {
            return vec![];
        }
        let mut out: Vec<String> = self.cache.tags_by_recency().into_iter().cloned().collect();
        let mut cfg_tags: Vec<&String> = self.cfg.known_tags().collect();
        cfg_tags.sort();
        for t in cfg_tags {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
        out.retain(|t| t.starts_with(&prefix) && *t != prefix);
        out
    }

    /// Ghost text completing the tag while typing it.
    pub fn ghost(&self) -> Option<String> {
        let text = self.input.text();
        if !self.input.at_end() || text.is_empty() || text.contains(char::is_whitespace) || text.ends_with('!') {
            return None;
        }
        let first = self.completions(&text).into_iter().next()?;
        Some(first[text.len()..].to_lowercase())
    }

    // ------------------------------------------------------------ events

    pub fn on_event(&mut self, ev: Event) {
        match ev {
            Event::Ready { employee, history } => {
                self.inflight.remove("init");
                self.init_error = false;
                self.cache.seed(&history);
                self.stats = Stats::from_history(&history);
                // history covers the current week up to today; still load the
                // full week (scheduled leave later this week)
                self.fill_weeks(&employee.id, &history);
                self.employee = Some(employee);
                self.load_week(true);
                self.send(Job::OpenProjects { date: self.today });
                self.advance();
            }
            Event::Week { monday, hours } => {
                self.inflight.remove(&format!("week:{monday}"));
                self.weeks.insert(monday, hours);
                // the week's entries are known again, with their real end times
                self.recent_end.retain(|d, _| monday_of(*d) != monday);
                self.clamp_selection();
                self.try_open_review();
            }
            Event::Planning { date, planned } => {
                self.inflight.remove(&format!("planning:{date}"));
                self.planned.insert(date, planned);
                self.try_open_review();
            }
            Event::PlannedWeek { monday, planned } => {
                self.inflight.remove(&format!("planned_week:{monday}"));
                self.planning_failed.remove(&monday);
                self.planned_weeks.insert(monday, planned);
            }
            Event::Lookup { tag, result } => {
                self.inflight.remove(&format!("lookup:{tag}"));
                // prefetch services when the match is unambiguous
                if !result.fallback && result.candidates.len() == 1 && self.draft.is_none() {
                    let pid = result.candidates[0].id.clone();
                    self.prefetch_services(&pid);
                }
                self.lookups.insert(tag, result);
                self.advance();
            }
            Event::Noop => {}
            Event::OpenProjects { projects } => {
                self.inflight.remove("open_projects");
                self.open_projects = projects;
            }
            Event::Services { project_id, services } => {
                self.inflight.remove(&format!("services:{project_id}"));
                self.services.insert(project_id, services);
                self.advance();
            }
            Event::Posted { replaced, moved, move_errors } => {
                self.inflight.remove("post");
                self.busy = None;
                if let Some(d) = self.draft.take() {
                    self.remember(&d);
                    let what = t!(
                        "toast.what",
                        hours = fmt_hm(d.hours),
                        tag = d.ticket.as_deref().unwrap_or(&d.tag),
                        service = d.service.as_ref().map(|s| s.name.as_str()).unwrap_or("")
                    );
                    let mut note = self.saved_note.take().map(|n| format!(" · {n}")).unwrap_or_default();
                    if moved > 0 {
                        note += &format!(" · {}", t!("toast.moved_later", count = moved));
                    }
                    for e in &move_errors {
                        self.add_note(t!("note.move_failed", error = e));
                    }
                    match (replaced, self.dry_run) {
                        (Some(Err(e)), false) => self.toast(Level::Error, t!("toast.logged_old_kept", what = what, error = e)),
                        (Some(Err(e)), true) => self.toast(Level::Error, t!("toast.dry_logged_old_kept", what = what, error = e)),
                        (Some(Ok(())), false) => self.toast(Level::Success, t!("toast.updated", what = what) + &note),
                        (Some(Ok(())), true) => self.toast(Level::Success, t!("toast.dry_updated", what = what) + &note),
                        (None, false) => self.toast(Level::Success, t!("toast.logged", what = what) + &note),
                        (None, true) => self.toast(Level::Success, t!("toast.dry_logged", what = what) + &note),
                    }
                    // a booked suggestion leaves what's typed (or being edited) alone
                    if d.suggestion.is_none() {
                        self.input.clear();
                        self.editing = None;
                    }
                    // jump to the day we logged on and refresh it
                    self.date = d.date;
                    self.selected = None;
                    // keys typed while a suggestion was posting must not book the
                    // next one or answer a question the user hasn't seen
                    if d.suggestion.is_some() {
                        self.typeahead.clear();
                    }
                    self.review_posted(&d);
                }
                self.load_week(true);
                for k in std::mem::take(&mut self.typeahead) {
                    self.on_key(k);
                }
            }
            Event::Deleted { id } => {
                self.inflight.remove(&format!("delete:{id}"));
                self.busy = None;
                self.toast(Level::Success, if self.dry_run { t!("toast.dry_deleted") } else { t!("toast.deleted") });
                self.load_week(true);
            }
            Event::Failed { job, error } => {
                self.inflight.remove(&job_key(&job));
                let kind = job.kind();
                match kind {
                    JobKind::Init => {
                        self.init_error = true;
                        let retry = if self.in_window { t!("toast.cannot_connect_window", error = error) } else { t!("toast.cannot_connect", error = error) };
                        self.toast(Level::Error, retry);
                    }
                    JobKind::Week => self.toast(Level::Error, t!("toast.week_failed", error = error)),
                    JobKind::OpenProjects | JobKind::SetConfig => {} // only used for completion
                    JobKind::Planning => {
                        self.want_review = None;
                        self.busy = None;
                        self.toast(Level::Error, t!("toast.planning_failed", error = error));
                    }
                    // the panel shows booked hours only, and says why
                    JobKind::PlannedWeek => {
                        if let Job::PlannedWeek { monday, .. } = job {
                            self.planning_failed.insert(monday);
                        }
                    }
                    JobKind::Delete => {
                        self.busy = None;
                        self.toast(Level::Error, t!("toast.delete_failed", error = error));
                    }
                    JobKind::Lookup | JobKind::Services | JobKind::Post => {
                        if let Some(d) = self.draft.take() {
                            self.busy = None;
                            self.typeahead.clear();
                            self.saved_note = None;
                            if kind == JobKind::Post {
                                // like the python tool: forget cached choices for this tag
                                self.cache.forget(&d.tag);
                                self.lookups.remove(&d.tag);
                                if let Some(p) = &d.project {
                                    self.services.remove(&p.id);
                                    self.cache.project_service.remove(&p.id);
                                }
                                self.cache.save();
                                self.toast(Level::Error, t!("toast.post_failed", error = error, tag = d.tag));
                            } else {
                                self.toast(Level::Error, t!("toast.lookup_failed", error = error));
                            }
                            self.back_to_review();
                        }
                    }
                }
            }
        }
    }

    /// The weeks wholly inside the history (and before this one) are known from it, so the days
    /// to flag are known without visiting each week. The oldest week, which the history only
    /// reaches into, is read in full.
    fn fill_weeks(&mut self, employee_id: &str, history: &[Hour]) {
        let from = self.today - Duration::days(MAX_DAYS_BACK);
        let mut monday = monday_of(from);
        if monday < from {
            self.send(Job::Week { employee_id: employee_id.to_string(), monday });
            monday += Duration::days(7);
        }
        while monday < monday_of(self.today) {
            let week: Vec<Hour> = history.iter().filter(|h| h.date().is_some_and(|d| monday_of(d) == monday)).cloned().collect();
            self.weeks.insert(monday, week);
            monday += Duration::days(7);
        }
    }

    fn load_week(&mut self, force: bool) {
        let Some(emp) = &self.employee else { return };
        let monday = self.monday();
        let employee_id = emp.id.clone();
        if force || !self.weeks.contains_key(&monday) {
            self.send(Job::Week { employee_id: employee_id.clone(), monday });
        }
        // the planning doesn't change by logging hours: read it once per week (^R reloads)
        if !self.planned_weeks.contains_key(&monday) && !self.planning_failed.contains(&monday) {
            self.send(Job::PlannedWeek { employee_id, monday });
        }
    }

    /// Booked hours per project in the selected week, against what's planned on them.
    pub fn week_breakdown(&self) -> Breakdown {
        let monday = self.monday();
        let mut rows: Vec<ProjectRow> = Vec::new();
        let mut leave: Vec<(String, f64)> = Vec::new();
        let mut booked = 0.0;
        let row = |rows: &mut Vec<ProjectRow>, id: &str, name: &str| -> usize {
            match rows.iter().position(|r| r.id == id) {
                Some(i) => i,
                None => {
                    rows.push(ProjectRow { id: id.to_string(), name: name.to_string(), booked: 0.0, planned: None });
                    rows.len() - 1
                }
            }
        };
        for h in self.week_hours().into_iter().flatten() {
            booked += h.hours;
            if h.is_leave() {
                let label = h.hourtype.as_ref().map(|t| t.label.clone()).filter(|l| !l.is_empty()).unwrap_or_else(|| "leave".into());
                match leave.iter_mut().find(|(l, _)| *l == label) {
                    Some((_, n)) => *n += h.hours,
                    None => leave.push((label, h.hours)),
                }
                continue;
            }
            let Some(p) = &h.project else { continue };
            let i = row(&mut rows, &p.id, &p.name);
            rows[i].booked += h.hours;
        }
        let planned = self.planned_weeks.get(&monday);
        for p in planned.into_iter().flatten() {
            let name = self.open_projects.iter().find(|x| x.id == p.project_id).map(|x| x.name.clone()).unwrap_or_else(|| p.name.clone());
            let i = row(&mut rows, &p.project_id, &name);
            *rows[i].planned.get_or_insert(0.0) += p.hours;
        }
        rows.sort_by(|a, b| b.booked.total_cmp(&a.booked).then(b.planned.unwrap_or(0.0).total_cmp(&a.planned.unwrap_or(0.0))));
        Breakdown {
            rows,
            leave,
            booked,
            planned: planned.map(|v| v.iter().map(|p| p.hours).sum()),
            planning_failed: self.planning_failed.contains(&monday),
        }
    }

    fn prefetch_services(&mut self, project_id: &str) {
        if !self.services.contains_key(project_id) {
            self.send(Job::Services { project_id: project_id.to_string() });
        }
    }

    /// Warm caches while the user is still typing.
    pub(crate) fn prefetch(&mut self) {
        if self.draft.is_some() {
            return;
        }
        let Some(p) = self.parsed() else { return };
        if !p.tag_done || p.tag.is_empty() {
            return;
        }
        if self.jira_enabled
            && let Some(key) = &p.ticket
        {
            self.want_jira(key);
        }
        if let Some(m) = self.memo(&p.tag) {
            let pid = m.project.id.clone();
            self.prefetch_services(&pid);
        } else if !self.lookups.contains_key(&p.tag) && self.employee.is_some() {
            self.send(Job::Lookup { tag: p.tag.clone(), date: self.date });
        }
    }

    /// Ask the Jira thread for a ticket's title (once; again after a failure
    /// once a login has finished).
    fn want_jira(&mut self, key: &str) {
        if !self.jira.contains_key(key) {
            self.jira.insert(key.to_string(), JiraTitle::Pending(Instant::now()));
            self.jira_outbox.push(key.to_string());
        }
    }

    /// Something to mention in the toast once the entry is logged.
    fn add_note(&mut self, note: String) {
        self.saved_note = Some(match self.saved_note.take() {
            Some(n) => format!("{n} · {note}"),
            None => note,
        });
    }

    /// Title of a ticket, when known.
    pub fn jira_title(&self, ticket: Option<&str>) -> Option<&JiraTitle> {
        if !self.jira_enabled {
            return None;
        }
        self.jira.get(ticket?)
    }

    pub fn on_update(&mut self, ev: crate::update::Event) {
        match ev {
            crate::update::Event::Updated { version } => {
                self.toast(Level::Success, t!("update.done", version = &version));
                self.updated_to = Some(version);
            }
            crate::update::Event::Blocked { version } => self.toast(Level::Info, t!("update.blocked", version = &version)),
        }
    }

    pub fn on_jira(&mut self, ev: jira::Event) {
        match ev {
            jira::Event::Title { key, result } => {
                let t = match result {
                    Ok(Some(t)) => JiraTitle::Found(t),
                    Ok(None) => JiraTitle::Missing,
                    Err(e) => JiraTitle::Failed(e),
                };
                self.jira.insert(key, t);
                self.advance();
            }
            jira::Event::LoginStarted { url } => {
                self.login_link = Some(("Jira".into(), url));
                let msg = if self.in_window { t!("toast.jira_login_window") } else { t!("toast.jira_login") };
                self.toast(Level::Info, msg)
            }
            jira::Event::LoginDone(Ok(())) => {
                self.login_link = None;
                self.toast(Level::Success, t!("toast.jira_logged_in"));
                // fetch again what failed for lack of a login
                self.jira.retain(|_, t| !matches!(t, JiraTitle::Failed(_)));
                self.prefetch();
            }
            jira::Event::LoginDone(Err(e)) => {
                self.login_link = None;
                let msg = if self.in_window { t!("toast.jira_login_failed_window", error = e) } else { t!("toast.jira_login_failed", error = e) };
                self.toast(Level::Error, msg)
            }
        }
    }

    /// Called regularly: stop waiting for a slow Jira.
    pub fn tick(&mut self) {
        let Some(key) = self.draft.as_ref().and_then(|d| d.ticket.clone()) else { return };
        if let Some(JiraTitle::Pending(since)) = self.jira.get(&key)
            && since.elapsed() > JIRA_WAIT
        {
            self.jira.insert(key, JiraTitle::Failed("Jira didn't answer in time".into()));
            self.advance();
        }
    }

    /// Project number configured for a tag (after alias), if any.
    pub fn configured_number(&self, tag: &str) -> Option<&String> {
        let key = self.cfg.aliases.get(tag).map(String::as_str).unwrap_or(tag);
        self.cfg.project_numbers.get(key)
    }

    /// Remembered choices for `tag` — unless the config points the tag at a
    /// different project (config always wins, like the python tool).
    pub fn memo(&self, tag: &str) -> Option<&TagMemo> {
        let m = self.cache.tags.get(tag)?;
        match self.configured_number(tag) {
            None => Some(m),
            Some(n) if m.project.project_number == *n => Some(m),
            Some(_) => match self.lookups.get(tag) {
                Some(lk) if !lk.fallback && lk.candidates.len() == 1 && lk.candidates[0].id == m.project.id => Some(m),
                _ => None,
            },
        }
    }

    fn remember(&mut self, d: &Draft) {
        let (Some(project), Some(service), Some(ht)) = (&d.project, &d.service, &d.hourtype) else { return };
        // a planned project without a tag or number: nothing worth remembering
        if d.tag.is_empty() || d.tag == "PLANNED" {
            return;
        }
        let old_summary = self.cache.tags.get(&d.tag).map(|m| m.summary.clone()).unwrap_or_default();
        let memo = TagMemo {
            project: project.clone(),
            service: Some(Named { id: service.id.clone(), name: service.name.clone() }),
            hourtype: Some(ht.hourstype.clone()),
            billable: ht.billable,
            // a ticket's note belongs to that ticket; a meeting's subject or an
            // assignment name isn't what the user writes for the tag either
            summary: if d.summary.is_empty() || d.ticket.is_some() || d.suggestion.is_some() { old_summary } else { d.summary.clone() },
            used: chrono::Utc::now().timestamp(),
        };
        self.cache.tags.insert(d.tag.clone(), memo);
        self.cache.project_service.insert(project.id.clone(), service.id.clone());
        self.cache.save();
    }

    // ------------------------------------------------------------ submit flow

    pub fn submit(&mut self) {
        if self.draft.is_some() {
            self.toast(Level::Info, t!("toast.still_working"));
            return;
        }
        let Some(p) = self.parsed() else { return };
        let hours = match p.hours {
            None => {
                // ask for them
                self.mode = Mode::Hours { tag: p.label().to_string(), input: LineInput::default(), error: None };
                return;
            }
            Some(Err(e)) => {
                self.toast(Level::Error, e);
                return;
            }
            Some(Ok(h)) => h,
        };
        // a ticket doesn't reuse its prefix's note (that was about another ticket)
        let summary = if p.summary.is_empty() && p.ticket.is_none() {
            self.cache.tags.get(&p.tag).map(|m| m.summary.clone()).unwrap_or_default()
        } else {
            p.summary.clone()
        };
        let mut draft = Draft {
            tag: p.tag.clone(),
            hours,
            summary,
            date: self.date,
            force: p.force,
            replace: None,
            project: None,
            service: None,
            hourtype: None,
            prefer_service: None,
            prefer_type: None,
            service_query: p.service.clone(),
            ticket: p.ticket.clone(),
            typed: p.summary.clone(),
            suggestion: None,
            ask_remember: false,
        };
        if self.jira_enabled
            && let Some(key) = &p.ticket
        {
            self.want_jira(key);
        }
        if let Some(old) = &self.editing {
            draft.replace = Some(old.id.clone());
            // keep project/service/type of the edited entry if the tag is unchanged
            if self.tag_for_entry(old).as_deref() == Some(p.label())
                && !p.force
                && let Some(proj) = &old.project
            {
                draft.project = Some(Project { id: proj.id.clone(), name: proj.name.clone(), ..Default::default() });
                draft.prefer_service = old.projectservice.as_ref().map(|s| s.id.clone());
                draft.prefer_type = old.hourtype.as_ref().map(|t| t.id.clone());
            }
        }
        self.draft = Some(draft);
        self.advance();
    }

    fn cancel_draft(&mut self, why: &str) {
        self.draft = None;
        self.busy = None;
        self.mode = Mode::Normal;
        let note = self.saved_note.take().map(|n| format!(" · {n}")).unwrap_or_default();
        if !why.is_empty() {
            self.toast(Level::Info, format!("{why}{note}"));
        }
        self.back_to_review();
    }

    /// Drive the draft forward as far as possible without asking.
    pub fn advance(&mut self) {
        // a question is open: its answer continues the draft
        if matches!(self.mode, Mode::Picker(_)) {
            return;
        }
        loop {
            let Some(d) = self.draft.clone() else { return };
            let memo = self.cache.tags.get(&d.tag).cloned();

            // 1. project
            if d.project.is_none() && d.tag.is_empty() {
                // a meeting without a tag: choose from all open projects
                if self.open_projects.is_empty() {
                    self.cancel_draft(&t!("toast.projects_loading"));
                    return;
                }
                let mut projects = self.open_projects.clone();
                let rank = |p: &Project| self.stats.recent_projects.iter().position(|r| *r == p.id).unwrap_or(usize::MAX);
                projects.sort_by_key(|p| (rank(p), p.project_number.clone()));
                let items = projects
                    .iter()
                    .map(|p| PickItem { label: format!("{}  {}", p.project_number, p.name), detail: p.org().to_string(), badge: None })
                    .collect();
                let title = t!("picker.project_for_meeting", subject = d.summary);
                self.open_picker(Picker::new(title, t!("picker.kind_project"), items, PickData::Projects(projects), None));
                return;
            }
            if d.project.is_none() {
                if !d.force && let Some(m) = self.memo(&d.tag) {
                    let project = m.project.clone();
                    self.draft.as_mut().unwrap().project = Some(project);
                    continue;
                }
                // `tag!` on a tag saved in the config: pick again from all open projects
                if d.force
                    && let Some(number) = self.configured_number(&d.tag).cloned()
                    && !self.open_projects.is_empty()
                {
                    let projects = self.open_projects.clone();
                    let pre = projects.iter().position(|p| p.project_number == number);
                    let items = projects
                        .iter()
                        .map(|p| PickItem { label: format!("{}  {}", p.project_number, p.name), detail: p.org().to_string(), badge: None })
                        .collect();
                    let title = t!("picker.project_for", tag = d.tag);
                    self.open_picker(Picker::new(title, t!("picker.kind_project"), items, PickData::Projects(projects), pre));
                    return;
                }
                let Some(lk) = self.lookups.get(&d.tag) else {
                    if self.employee.is_some() {
                        self.send(Job::Lookup { tag: d.tag.clone(), date: d.date });
                    }
                    self.busy = Some(t!("busy.looking_up", tag = d.tag));
                    return;
                };
                if !lk.fallback && lk.candidates.len() == 1 {
                    let project = lk.candidates[0].clone();
                    if self.bound_tags.remove(&d.tag) {
                        self.store_tag(&d.tag, &project);
                    }
                    self.draft.as_mut().unwrap().project = Some(project);
                    continue;
                }
                if lk.candidates.is_empty() {
                    self.cancel_draft(&t!("toast.no_open_projects"));
                    return;
                }
                let mut projects = lk.candidates.clone();
                // recently used projects first
                let rank = |p: &Project| self.stats.recent_projects.iter().position(|r| *r == p.id).unwrap_or(usize::MAX);
                projects.sort_by_key(|p| (rank(p), p.project_number.clone()));
                let pre = memo.as_ref().and_then(|m| projects.iter().position(|p| p.id == m.project.id));
                let items = projects
                    .iter()
                    .map(|p| PickItem { label: format!("{}  {}", p.project_number, p.name), detail: p.org().to_string(), badge: None })
                    .collect();
                let title = if lk.fallback {
                    t!("picker.no_project_matches", tag = d.tag)
                } else {
                    t!("picker.tag_matches", tag = d.tag, count = projects.len())
                };
                self.open_picker(Picker::new(title, t!("picker.kind_project"), items, PickData::Projects(projects), pre));
                return;
            }
            let project = d.project.clone().unwrap();

            // 2. service
            if d.service.is_none() {
                let Some(all) = self.services.get(&project.id) else {
                    self.send(Job::Services { project_id: project.id.clone() });
                    self.busy = Some(t!("busy.loading_services", project = project.name));
                    return;
                };
                let list: Vec<Service> =
                    all.iter().filter(|s| !s.hour_types.is_empty() && service_open(s, d.date)).cloned().collect();
                if list.is_empty() {
                    self.cache.forget(&d.tag);
                    self.cancel_draft(&t!("toast.no_open_services", project = project.name, date = crate::i18n::date(d.date, "%-d %b")));
                    if let Some(t) = &mut self.toast {
                        t.level = Level::Error;
                    }
                    return;
                }
                if let Some(q) = &d.service_query {
                    let found = crate::complete::match_services(&list, q);
                    if found.len() == 1 {
                        self.draft.as_mut().unwrap().service = Some(found[0].clone());
                        continue;
                    }
                    if found.is_empty() {
                        self.cancel_draft(&t!("toast.no_service_matches", project = project.name, query = q));
                        if let Some(t) = &mut self.toast {
                            t.level = Level::Error;
                        }
                        return;
                    }
                    let items = found
                        .iter()
                        .map(|s| PickItem {
                            label: s.name.clone(),
                            detail: s.hour_types.iter().map(|t| t.hourstype.label.as_str()).collect::<Vec<_>>().join(", "),
                            badge: Some(s.hour_types.iter().any(|t| t.billable.unwrap_or(false))),
                        })
                        .collect();
                    let title = t!("picker.services_match", count = found.len(), project = project.name, query = q);
                    self.open_picker(Picker::new(title, t!("picker.kind_service"), items, PickData::Services(found), None));
                    return;
                }
                let preferred = d
                    .prefer_service
                    .clone()
                    .or_else(|| memo.as_ref().filter(|m| m.project.id == project.id).and_then(|m| m.service.as_ref().map(|s| s.id.clone())))
                    .or_else(|| self.cache.project_service.get(&project.id).cloned());
                let pre = preferred.and_then(|id| list.iter().position(|s| s.id == id));
                if list.len() == 1 || (!d.force && pre.is_some()) {
                    let pick = list[pre.unwrap_or(0)].clone();
                    self.draft.as_mut().unwrap().service = Some(pick);
                    continue;
                }
                let items = list
                    .iter()
                    .map(|s| PickItem {
                        label: s.name.clone(),
                        detail: s.hour_types.iter().map(|t| t.hourstype.label.as_str()).collect::<Vec<_>>().join(", "),
                        badge: Some(s.hour_types.iter().any(|t| t.billable.unwrap_or(false))),
                    })
                    .collect();
                let title = t!("picker.service_for", tag = d.tag, project = project.name);
                self.open_picker(Picker::new(title, t!("picker.kind_service"), items, PickData::Services(list), pre));
                return;
            }
            let service = d.service.clone().unwrap();

            // 3. hour type
            if d.hourtype.is_none() {
                let list = service.hour_types.clone();
                let ids: Vec<&str> = list.iter().map(|t| t.hourstype.id.as_str()).collect();
                let preferred = d
                    .prefer_type
                    .as_deref()
                    .filter(|id| ids.contains(id))
                    .or_else(|| memo.as_ref().and_then(|m| m.hourtype.as_ref()).map(|t| t.id.as_str()).filter(|id| ids.contains(id)))
                    .or_else(|| self.stats.favourite_type(&service.id, &ids));
                let pre = preferred.and_then(|id| list.iter().position(|t| t.hourstype.id == id));
                if list.len() == 1 || (!d.force && pre.is_some()) {
                    let pick = list[pre.unwrap_or(0)].clone();
                    self.draft.as_mut().unwrap().hourtype = Some(pick);
                    continue;
                }
                let items = list
                    .iter()
                    .map(|t| PickItem {
                        label: t.hourstype.label.clone(),
                        detail: if t.billable.unwrap_or(false) { "billable".into() } else { "non-billable".into() },
                        badge: Some(t.billable.unwrap_or(false)),
                    })
                    .collect();
                let title = t!("picker.type_for", tag = d.tag, service = service.name);
                self.open_picker(Picker::new(title, t!("picker.kind_type"), items, PickData::Types(list), pre));
                return;
            }

            // 4. post
            let Some(emp) = self.employee.clone() else {
                self.busy = Some(t!("busy.connecting"));
                return;
            };
            if self.inflight.contains("post") {
                return;
            }
            let ht = d.hourtype.clone().unwrap();
            let mut summary = d.summary.clone();
            if let Some(key) = &d.ticket {
                match self.jira.get(key).cloned() {
                    Some(JiraTitle::Pending(_)) => {
                        self.busy = Some(t!("busy.reading_jira", key = key));
                        return;
                    }
                    Some(JiraTitle::Found(title)) => summary = jira::describe(&title, &d.typed),
                    Some(JiraTitle::Missing) => self.add_note(t!("note.jira_not_found", key = key)),
                    Some(JiraTitle::Failed(e)) => self.add_note(t!("note.jira_no_title", error = e)),
                    None => {}
                }
            }
            let start = self.next_start(d.date, d.hours, d.replace.as_deref());
            let body = hours_payload(
                &emp.id,
                &project.id,
                &service.id,
                &ht.hourstype.id,
                &make_note(d.ticket.as_deref().unwrap_or(&d.tag), &summary),
                start,
                d.hours,
            );
            if self.inflight.contains("post") {
                return;
            }
            self.busy = Some(t!("busy.logging", hours = fmt_hm(d.hours), tag = d.ticket.as_deref().unwrap_or(&d.tag)));
            // an entry that was made longer pushes the later ones on
            let pushed = self.moves_after(d.date, start, d.hours, d.replace.as_deref()).unwrap_or_default();
            // the next entry on this day starts where the last one ends, even before the day is read again
            let minutes = |h: f64| Duration::minutes((h * 60.0).round() as i64);
            let last_end = pushed.iter().map(|(h, to)| *to + minutes(h.hours)).fold(start + minutes(d.hours), |a, b| a.max(b));
            self.recent_end.insert(d.date, if last_end.date() > d.date { NaiveTime::from_hms_opt(23, 59, 59).unwrap_or_default() } else { last_end.time() });
            let moves = pushed
                .into_iter()
                .map(|(h, to)| {
                    let hours = hours_payload(
                        &emp.id,
                        h.project.as_ref().map(|p| p.id.as_str()).unwrap_or_default(),
                        h.projectservice.as_ref().map(|s| s.id.as_str()).unwrap_or_default(),
                        h.hourtype.as_ref().map(|t| t.id.as_str()).unwrap_or_default(),
                        &h.note,
                        to,
                        h.hours,
                    );
                    (hours, h.id)
                })
                .collect();
            self.send(Job::Post { body, replace: d.replace.clone(), moves });
            return;
        }
    }

    /// When an entry of `hours` on `date` starts. An entry being replaced keeps its own start
    /// when it was booked with one, nothing earlier runs into it and the later entries can
    /// follow ([`Self::moves_after`]); otherwise [`Self::next_free_start`].
    pub fn next_start(&self, date: NaiveDate, hours: f64, replacing: Option<&str>) -> NaiveDateTime {
        let kept = replacing
            .and_then(|id| self.day_entries_on(date).into_iter().find(|h| h.id == id))
            .and_then(|h| h.start())
            // only a start that was set (an entry booked without a time sits at midnight)
            .filter(|s| s.time() != NaiveTime::MIN)
            .filter(|_| !self.recent_end.contains_key(&date))
            .filter(|s| {
                self.day_entries_on(date)
                    .into_iter()
                    .filter(|h| !h.is_leave() && Some(h.id.as_str()) != replacing)
                    .filter(|h| h.start().is_some_and(|hs| hs < *s))
                    .all(|h| h.end().is_none_or(|he| he <= *s))
            })
            .filter(|s| self.moves_after(date, *s, hours, replacing).is_some());
        kept.unwrap_or_else(|| self.next_free_start(date, hours, replacing))
    }

    /// The entries that have to move later so that an entry of `hours` from `start` runs into
    /// none of them, each with its new start; they keep their order and their length. `None`
    /// when that can't be done: one that can't be moved (locked) would be run into, or a
    /// moved entry would end after midnight.
    pub fn moves_after(&self, date: NaiveDate, start: NaiveDateTime, hours: f64, replacing: Option<&str>) -> Option<Vec<(Hour, NaiveDateTime)>> {
        let minutes = |h: f64| Duration::minutes((h * 60.0).round() as i64);
        let midnight = (date + Duration::days(1)).and_time(NaiveTime::MIN);
        let mut later: Vec<(&Hour, NaiveDateTime)> = self
            .day_entries_on(date)
            .into_iter()
            .filter(|h| !h.is_leave() && Some(h.id.as_str()) != replacing)
            .filter_map(|h| h.start().filter(|s| *s >= start && s.time() != NaiveTime::MIN).map(|s| (h, s)))
            .collect();
        later.sort_by_key(|(_, s)| *s);
        let mut cursor = start + minutes(hours);
        let mut moves = Vec::new();
        for (h, s) in later {
            if s >= cursor {
                cursor = cursor.max(s + minutes(h.hours));
            } else if !h.editable() {
                return None;
            } else {
                let moved = cursor + minutes(h.hours);
                if moved > midnight {
                    return None;
                }
                moves.push((h.clone(), cursor));
                cursor = moved;
            }
        }
        (cursor <= midnight).then_some(moves)
    }

    /// Where the day's last entry ends, or the time a day starts if that is later. An entry
    /// being replaced doesn't count. It always fits in the day: a day that is full is booked
    /// from midnight back.
    fn next_free_start(&self, date: NaiveDate, hours: f64, replacing: Option<&str>) -> NaiveDateTime {
        let mut start = self.day_start;
        for h in self.day_entries_on(date).into_iter().filter(|h| !h.is_leave() && Some(h.id.as_str()) != replacing) {
            if let Some(end) = h.end() {
                // an entry that runs past midnight fills the day
                let end = if end.date() > date { NaiveTime::from_hms_opt(23, 59, 59).unwrap_or_default() } else { end.time() };
                start = start.max(end);
            }
        }
        if let Some(end) = self.recent_end.get(&date) {
            start = start.max(*end);
        }
        let minutes = (hours * 60.0).round() as i64;
        let from_midnight = |t: NaiveTime| (t - NaiveTime::MIN).num_minutes();
        let latest = (24 * 60 - minutes).max(0);
        let start = NaiveTime::MIN + Duration::minutes(from_midnight(start).min(latest));
        date.and_time(start)
    }

    fn open_picker(&mut self, p: Picker) {
        self.busy = None;
        self.mode = Mode::Picker(p);
    }

    fn pick(&mut self, idx: usize) {
        let Mode::Picker(p) = std::mem::replace(&mut self.mode, Mode::Normal) else { return };
        let Some(d) = self.draft.as_mut() else { return };
        match p.data {
            PickData::Projects(v) => {
                d.project = v.get(idx).cloned();
                // a meeting booked on a chosen project: book it under that project's tag
                if d.tag.is_empty()
                    && let Some(p) = v.get(idx).cloned()
                {
                    let tag = self.tag_for_project(&p);
                    let d = self.draft.as_mut().unwrap();
                    d.tag = tag;
                }
                let Some(d) = self.draft.as_mut() else { return };
                // the tag matched several projects or none: remember the choice in ~/.timesheet
                let tag = d.tag.clone();
                if let Some(project) = v.get(idx).cloned() {
                    self.store_tag(&tag, &project);
                }
            }
            PickData::Services(v) => d.service = v.get(idx).cloned(),
            PickData::Types(v) => d.hourtype = v.get(idx).cloned(),
        }
        self.advance();
    }

    // ------------------------------------------------------------ tags for projects

    /// A tag that already points at `p`: configured number first, else remembered.
    pub fn existing_tag_for(&self, p: &Project) -> Option<String> {
        if !p.project_number.is_empty() {
            let mut cfg: Vec<&String> =
                self.cfg.project_numbers.iter().filter(|(_, n)| **n == p.project_number).map(|(t, _)| t).collect();
            cfg.sort();
            if let Some(t) = cfg.first() {
                return Some((*t).clone());
            }
        }
        self.cache
            .tags_by_recency()
            .into_iter()
            .find(|t| self.memo(t).is_some_and(|m| m.project.id == p.id))
            .cloned()
    }

    /// Config key under which `tag` should point at a project: the alias
    /// target for aliases, the prefix for ticket-style tags (`ABC-123` -> `ABC`).
    /// `None` when the tag can't be a config key.
    pub fn tag_key(&self, tag: &str) -> Option<String> {
        let tag = tag.trim().trim_end_matches('!').to_uppercase();
        if tag.is_empty() || crate::resolve::looks_like_project_number(&tag) {
            return None;
        }
        let tag = match tag.split_once('-') {
            Some((prefix, rest)) if !prefix.is_empty() && !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()) => {
                prefix.to_string()
            }
            _ => tag,
        };
        let key = self.cfg.aliases.get(&tag).cloned().unwrap_or(tag);
        key.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_').then_some(key)
    }

    /// Save `TAG=project-number` in `~/.timesheet` (not in dry-run) and use it
    /// from now on.
    pub fn store_tag(&mut self, tag: &str, project: &Project) {
        let number = project.project_number.clone();
        let Some(key) = self.tag_key(tag) else { return };
        if number.is_empty() || self.cfg.project_numbers.get(&key) == Some(&number) {
            return;
        }
        let result = if self.dry_run || self.cfg.path.is_none() {
            self.cfg.project_numbers.insert(key.clone(), number.clone());
            Ok(())
        } else {
            self.cfg.set_project_number(&key, &number)
        };
        match result {
            Ok(()) if self.dry_run => self.saved_note = Some(t!("note.would_add_tag", line = format!("{key}={number}"))),
            Ok(()) if self.cfg.path.is_some() => self.saved_note = Some(t!("note.added_tag", line = format!("{key}={number}"))),
            Ok(()) => self.saved_note = Some(t!("note.demo_tag", line = format!("{key}={number}"))),
            Err(e) => self.toast(Level::Error, t!("toast.config_not_updated", error = format!("{e:#}"))),
        }
        self.send(Job::SetConfig(Box::new(self.cfg.clone())));
        let lookup = ProjectLookup { candidates: vec![project.clone()], fallback: false };
        self.lookups.insert(tag.trim_end_matches('!').to_uppercase(), lookup);
    }

    // ------------------------------------------------------------ navigation

    pub fn set_date(&mut self, d: NaiveDate) {
        let min = self.today - Duration::days(MAX_DAYS_BACK);
        let clamped = d.clamp(min, self.today);
        if clamped != d {
            self.toast(
                Level::Info,
                if d > self.today { t!("toast.future") } else { t!("toast.too_old") },
            );
        }
        if clamped != self.date {
            self.date = clamped;
            self.selected = None;
            self.load_week(false);
        }
    }

    fn clamp_selection(&mut self) {
        let n = self.day_entries().len();
        if let Some(i) = self.selected {
            self.selected = if n == 0 { None } else { Some(i.min(n - 1)) };
        }
    }

    fn move_selection(&mut self, delta: i32) {
        let n = self.day_entries().len();
        if n == 0 {
            self.selected = None;
            return;
        }
        self.selected = Some(match self.selected {
            None if delta < 0 => n - 1,
            None => 0,
            Some(i) => (i as i32 + delta).clamp(0, n as i32 - 1) as usize,
        });
    }

    fn start_edit(&mut self) {
        let Some(h) = self.selected_entry().cloned() else {
            self.toast(Level::Info, t!("toast.select_first"));
            return;
        };
        if !h.editable() {
            self.toast(Level::Info, t!("toast.cannot_edit"));
            return;
        }
        let tag = self.tag_for_entry(&h).unwrap_or_default();
        let summary = h.tag_and_summary().map(|(_, s)| s).unwrap_or_else(|| h.note.clone());
        self.input.set(&format!("{} {} {}", tag.to_lowercase(), fmt_hm(h.hours), summary).replace("  ", " "));
        if tag.is_empty() {
            self.input.home();
        }
        self.editing = Some(h);
    }

    fn ask_delete(&mut self) {
        let Some(h) = self.selected_entry().cloned() else {
            self.toast(Level::Info, t!("toast.select_first"));
            return;
        };
        if !h.editable() {
            self.toast(Level::Info, t!("toast.cannot_delete"));
            return;
        }
        self.mode = Mode::ConfirmDelete(h);
    }

    fn refresh(&mut self) {
        if self.employee.is_none() {
            self.send(Job::Init { from: self.today - Duration::days(MAX_DAYS_BACK), to: self.today });
        } else {
            self.lookups.clear();
            self.services.clear();
            self.planned.clear();
            self.meetings.clear();
            self.planned_weeks.clear();
            self.planning_failed.clear();
            self.send(Job::OpenProjects { date: self.today });
            // the whole window again: the weeks come with the history
            self.send(Job::Init { from: self.today - Duration::days(MAX_DAYS_BACK), to: self.today });
            self.load_week(true);
            self.toast(Level::Info, t!("toast.refreshing"));
        }
    }

    // ------------------------------------------------------------ keys

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        match &mut self.mode {
            Mode::Help => {
                self.mode = Mode::Normal;
                return;
            }
            Mode::ConfirmDelete(h) => {
                if matches!(key.code, KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter) {
                    let id = h.id.clone();
                    self.busy = Some(t!("busy.deleting"));
                    self.send(Job::Delete { id });
                }
                self.mode = Mode::Normal;
                return;
            }
            Mode::Picker(p) => {
                match key.code {
                    KeyCode::Esc => {
                        self.mode = Mode::Normal;
                        self.cancel_draft(&t!("toast.cancelled"));
                    }
                    KeyCode::Enter => {
                        if let Some(i) = p.current() {
                            self.pick(i);
                        }
                    }
                    KeyCode::Up => p.selected = p.selected.saturating_sub(1),
                    KeyCode::Char('p') if ctrl => p.selected = p.selected.saturating_sub(1),
                    KeyCode::Down => p.selected = (p.selected + 1).min(p.visible.len().saturating_sub(1)),
                    KeyCode::Char('n') if ctrl => p.selected = (p.selected + 1).min(p.visible.len().saturating_sub(1)),
                    KeyCode::PageUp => p.selected = p.selected.saturating_sub(10),
                    KeyCode::PageDown => p.selected = (p.selected + 10).min(p.visible.len().saturating_sub(1)),
                    KeyCode::Char(c) if !ctrl && c.is_ascii_digit() && p.filter.is_empty() && p.items.len() <= 9 => {
                        let n = c.to_digit(10).unwrap() as usize;
                        if n >= 1 && n <= p.visible.len() {
                            let i = p.visible[n - 1];
                            self.pick(i);
                        }
                    }
                    KeyCode::Backspace => {
                        p.filter.backspace();
                        p.refilter();
                    }
                    KeyCode::Char('u') if ctrl => {
                        p.filter.clear();
                        p.refilter();
                    }
                    KeyCode::Char(c) if !ctrl => {
                        p.filter.insert(c);
                        p.refilter();
                    }
                    _ => {}
                }
                return;
            }
            // plain keys only: ^Y or ^N must not book or answer
            Mode::Review => {
                if !ctrl && !alt {
                    self.on_key_review(key.code);
                }
                return;
            }
            Mode::Ask(a) => {
                if !ctrl && !alt {
                    let a = a.clone();
                    self.on_key_ask(a, key.code);
                }
                return;
            }
            Mode::Hours { input, .. } => {
                match key.code {
                    KeyCode::Enter => {
                        let text = input.text();
                        self.confirm_hours(&text);
                    }
                    KeyCode::Esc => self.mode = Mode::Normal,
                    KeyCode::Backspace => input.backspace(),
                    KeyCode::Delete => input.delete(),
                    KeyCode::Left => input.left(),
                    KeyCode::Right => input.right(),
                    KeyCode::Home => input.home(),
                    KeyCode::End => input.end(),
                    KeyCode::Char(c) if !ctrl && !alt => input.insert(c),
                    _ => {}
                }
                return;
            }
            Mode::DayStart { input, show, .. } => {
                match key.code {
                    // the checkbox
                    KeyCode::Tab | KeyCode::BackTab => *show = !*show,
                    KeyCode::Enter => {
                        let text = input.text();
                        self.confirm_day_start(&text);
                    }
                    KeyCode::Esc | KeyCode::F(7) => self.mode = Mode::Normal,
                    KeyCode::Backspace => input.backspace(),
                    KeyCode::Delete => input.delete(),
                    KeyCode::Left => input.left(),
                    KeyCode::Right => input.right(),
                    KeyCode::Home => input.home(),
                    KeyCode::End => input.end(),
                    KeyCode::Char('u') if ctrl => input.clear(),
                    KeyCode::Char(c) if !ctrl && !alt => input.insert(c),
                    _ => {}
                }
                return;
            }
            Mode::WorkWeek { input, flag, .. } => {
                match key.code {
                    // the checkbox
                    KeyCode::Tab | KeyCode::BackTab => *flag = !*flag,
                    KeyCode::Enter => {
                        let text = input.text();
                        self.confirm_work_week(&text);
                    }
                    KeyCode::Esc | KeyCode::F(4) => self.mode = Mode::Normal,
                    KeyCode::Backspace => input.backspace(),
                    KeyCode::Delete => input.delete(),
                    KeyCode::Left => input.left(),
                    KeyCode::Right => input.right(),
                    KeyCode::Home => input.home(),
                    KeyCode::End => input.end(),
                    KeyCode::Char('u') if ctrl => input.clear(),
                    KeyCode::Char(c) if !ctrl && !alt => input.insert(c),
                    _ => {}
                }
                return;
            }
            Mode::Language(i) => {
                let n = language_options().len();
                match key.code {
                    KeyCode::Up => *i = i.saturating_sub(1),
                    KeyCode::Down => *i = (*i + 1).min(n - 1),
                    KeyCode::Char(c) if c.is_ascii_digit() && (1..=n).contains(&(c as usize - '0' as usize)) => {
                        let choice = language_options()[c as usize - '1' as usize];
                        self.mode = Mode::Normal;
                        self.set_language(choice);
                    }
                    KeyCode::Enter => {
                        let choice = language_options()[*i];
                        self.mode = Mode::Normal;
                        self.set_language(choice);
                    }
                    KeyCode::Esc | KeyCode::F(3) => self.mode = Mode::Normal,
                    _ => {}
                }
                return;
            }
            Mode::Normal => {}
        }

        // while an entry is being resolved/posted, the input is frozen
        if self.draft.is_some() {
            if self.inflight.contains("post") {
                // nothing can be asked anymore: keep typing the next entry
                self.typeahead.push(key);
                return;
            }
            if key.code != KeyCode::Esc {
                self.toast(Level::Info, t!("toast.working"));
                return;
            }
        }
        // completion dropdown
        let dd = self.dropdown();
        if !dd.is_empty() {
            let n = dd.len();
            match key.code {
                KeyCode::Tab => {
                    let i = self.dd_sel.unwrap_or(0).min(n - 1);
                    self.accept(dd[i].clone());
                    return;
                }
                KeyCode::Enter if !alt && self.dd_sel.is_some() => {
                    let i = self.dd_sel.unwrap().min(n - 1);
                    self.accept(dd[i].clone());
                    return;
                }
                KeyCode::Down if !alt => {
                    self.dd_sel = Some(self.dd_sel.map_or(0, |i| (i + 1) % n));
                    return;
                }
                KeyCode::Up | KeyCode::BackTab if !alt => {
                    self.dd_sel = Some(self.dd_sel.map_or(n - 1, |i| (i + n - 1) % n));
                    return;
                }
                KeyCode::Esc => {
                    self.dd_dismissed = self.first_token().map(|t| t.2);
                    self.dd_sel = None;
                    return;
                }
                _ => {}
            }
        }
        let before = self.input.text();
        self.on_key_normal(key, ctrl, alt);
        if self.input.text() != before {
            self.dd_sel = None;
        }
    }

    fn on_key_normal(&mut self, key: KeyEvent, ctrl: bool, alt: bool) {
        match key.code {
            KeyCode::Enter if alt => {
                // force choosing: same as `tag!`
                if let Some(p) = self.parsed()
                    && !p.force
                {
                    let text = self.input.text();
                    let trimmed = text.trim_start();
                    let n = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
                    self.input.set(&format!("{}!{}", &trimmed[..n], &trimmed[n..]));
                }
                self.submit();
            }
            KeyCode::Enter => {
                if self.input.is_empty() {
                    if self.selected.is_some() {
                        self.start_edit();
                    }
                } else {
                    self.submit();
                }
            }
            KeyCode::Esc => {
                if self.draft.is_some() {
                    self.cancel_draft(&t!("toast.cancelled"));
                } else if self.want_review.take().is_some() {
                    self.busy = None;
                } else if self.editing.is_some() {
                    self.editing = None;
                    self.input.clear();
                } else if !self.input.is_empty() {
                    self.input.clear();
                } else if self.selected.is_some() {
                    self.selected = None;
                } else {
                    self.quit = true;
                }
            }
            KeyCode::F(1) => self.mode = Mode::Help,
            KeyCode::F(2) => self.panel = !self.panel,
            KeyCode::F(3) => self.open_language(),
            KeyCode::F(4) => self.open_work_week(),
            KeyCode::F(7) => self.open_day_start(),
            KeyCode::F(5) => self.toggle_dismiss(self.date),
            KeyCode::F(6) => self.jump_underbooked(),
            KeyCode::Char('?') if self.input.is_empty() => self.mode = Mode::Help,
            KeyCode::PageUp => self.set_date(self.date - Duration::days(1)),
            KeyCode::PageDown => self.set_date(self.date + Duration::days(1)),
            KeyCode::Left if alt => self.set_date(self.date - Duration::days(1)),
            KeyCode::Right if alt => self.set_date(self.date + Duration::days(1)),
            KeyCode::Up if alt => self.set_date(self.date - Duration::days(7)),
            KeyCode::Down if alt => self.set_date(self.date + Duration::days(7)),
            KeyCode::Char('t') if ctrl => self.set_date(self.today),
            KeyCode::Char('e') if ctrl => self.start_edit(),
            KeyCode::Char('d') if ctrl => self.ask_delete(),
            KeyCode::Char('r') if ctrl => self.refresh(),
            KeyCode::Char('p') if ctrl => self.start_review(crate::review::Source::Planning),
            KeyCode::Char('o') if ctrl => self.start_review(crate::review::Source::Calendar),
            KeyCode::Char('w') if ctrl => self.input.delete_word(),
            KeyCode::Char('u') if ctrl => self.input.kill_line(),
            KeyCode::Char('a') if ctrl => self.input.home(),
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::Left if ctrl => self.input.word_left(),
            KeyCode::Right if ctrl => self.input.word_right(),
            KeyCode::Left => self.input.left(),
            KeyCode::Right => {
                if let Some(g) = self.ghost() {
                    for c in g.chars() {
                        self.input.insert(c);
                    }
                } else {
                    self.input.right();
                }
            }
            KeyCode::Home => self.input.home(),
            KeyCode::End => self.input.end(),
            KeyCode::Backspace if alt => self.input.delete_word(),
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Char(c) if !ctrl => {
                self.input.insert(c);
                if c == ' ' || c == '/' {
                    self.prefetch();
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FakeBackend;
    use crate::worker;

    fn cfg() -> Config {
        let mut c = Config { user: "Test User".into(), ..Default::default() };
        c.project_numbers.insert("TECH".into(), "103-265".into());
        c.aliases.insert("RS".into(), "RENSA".into());
        c
    }

    fn today() -> NaiveDate {
        chrono::Local::now().date_naive()
    }

    struct Harness {
        app: App,
        backend: FakeBackend,
    }

    impl Harness {
        fn new() -> Self {
            let mut backend = FakeBackend::demo();
            backend.delay = None;
            let mut h = Harness { app: App::new(cfg(), Cache::default(), today()), backend };
            h.pump();
            h
        }
        /// Run all queued jobs synchronously.
        fn pump(&mut self) {
            while !self.app.outbox.is_empty() {
                let jobs: Vec<Job> = self.app.outbox.drain(..).collect();
                for job in jobs {
                    let ev = worker::run(&mut self.backend, &self.app.cfg, job.clone())
                        .unwrap_or_else(|e| Event::Failed { job, error: e.to_string() });
                    self.app.on_event(ev);
                }
            }
        }
        fn typ(&mut self, s: &str) {
            for c in s.chars() {
                self.app.on_key(KeyEvent::from(KeyCode::Char(c)));
                self.pump();
            }
        }
        fn key(&mut self, code: KeyCode) {
            self.app.on_key(KeyEvent::from(code));
            self.pump();
        }
    }

    /// A Thursday (the Monday before it is in the week below), as "today", with the
    /// given hours booked on each date of that week.
    fn week_with(h: &mut Harness, booked: &[(NaiveDate, f64)]) -> NaiveDate {
        let thursday = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        h.app.today = thursday;
        h.app.date = thursday;
        // flagging is off unless the config says so; the tests of the day states want it on
        h.app.flag_underbooked = true;
        let hours = booked.iter().map(|(d, hours)| Hour { id: d.to_string(), hours: *hours, start_date: format!("{d} 00:00:00"), ..Default::default() }).collect();
        // only this week is known (the harness loaded the real weeks around today)
        h.app.weeks.clear();
        h.app.weeks.insert(monday_of(thursday), hours);
        thursday
    }

    #[test]
    fn day_states_follow_the_work_week() {
        let mut h = Harness::new();
        let d = |n| NaiveDate::from_ymd_opt(2026, 11, n).unwrap();
        // Mon 23 full, Tue 24 short, Wed 25 nothing, Thu 26 (today) short, Fri 27 to come
        week_with(&mut h, &[(d(23), 8.0), (d(24), 6.0), (d(26), 3.0)]);
        assert_eq!(h.app.week_target(), 40.0, "8 hours a day unless set otherwise");
        assert_eq!(h.app.day_state(d(23)), DayState::Done);
        assert_eq!(h.app.day_state(d(24)), DayState::Missed, "past and short: red");
        assert_eq!(h.app.day_state(d(25)), DayState::Missed, "nothing booked is short too");
        assert_eq!(h.app.day_state(d(26)), DayState::Due, "today and short: orange");
        assert_eq!(h.app.day_state(d(27)), DayState::Open, "a day to come says nothing");
        assert_eq!(h.app.day_state(d(21)), DayState::Inactive, "weekends have no target");
        // too far back to still be fixed: not flagged (Mon 19 Oct is 60 days before Wed 18 Dec)
        let old = NaiveDate::from_ymd_opt(2026, 10, 19).unwrap();
        h.app.weeks.insert(monday_of(old), vec![]);
        h.app.today = old + Duration::days(FLAG_DAYS_BACK);
        assert_eq!(h.app.day_state(old), DayState::Missed, "the last day flagged");
        h.app.today += Duration::days(1);
        assert_eq!(h.app.day_state(old), DayState::Open, "one day further: not flagged");
        h.app.today = d(26);
        // a week that hasn't loaded must not turn red
        assert_eq!(h.app.day_state(d(16)), DayState::Open);
        // a day off in the work week is inactive, and a part-time day is met sooner
        h.app.work_weeks = BTreeMap::from([(d(2), [8.0, 6.0, 0.0, 8.0, 0.0])]);
        assert_eq!(h.app.week_target(), 22.0);
        assert_eq!(h.app.day_state(d(24)), DayState::Done);
        assert_eq!(h.app.day_state(d(25)), DayState::Inactive);
        assert_eq!(h.app.day_target(d(27)), 0.0);
    }

    #[test]
    fn a_past_day_can_be_dismissed_and_flagged_again() {
        let mut h = Harness::new();
        let d = |n| NaiveDate::from_ymd_opt(2026, 11, n).unwrap();
        week_with(&mut h, &[(d(23), 8.0), (d(26), 3.0)]);
        h.app.date = d(24);
        h.key(KeyCode::F(5));
        assert_eq!(h.app.day_state(d(24)), DayState::Dismissed);
        h.key(KeyCode::F(5));
        assert_eq!(h.app.day_state(d(24)), DayState::Missed);
        // only an underbooked past day: not a full one, today, or a weekend
        for day in [d(23), d(26), d(21)] {
            h.app.date = day;
            h.key(KeyCode::F(5));
            assert!(h.app.dismissed.is_empty(), "{day}");
        }
    }

    #[test]
    fn work_week_is_asked_in_a_popup() {
        let mut h = Harness::new();
        h.key(KeyCode::F(4));
        let Mode::WorkWeek { input, .. } = &h.app.mode else { panic!("{:?}", h.app.mode) };
        assert_eq!(input.text(), "8 8 8 8 8", "starts as the current week");
        ctrl(&mut h, 'u');
        h.typ("8 8 8");
        h.key(KeyCode::Enter);
        assert!(matches!(&h.app.mode, Mode::WorkWeek { error: Some(_), .. }), "three numbers isn't a week");
        ctrl(&mut h, 'u');
        h.typ("8 8 8 8 0");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.app.work_week_on(h.app.date), [8.0, 8.0, 8.0, 8.0, 0.0]);
        assert_eq!(h.app.week_target(), 32.0);
        // esc leaves it as it was
        h.key(KeyCode::F(4));
        h.key(KeyCode::Esc);
        assert_eq!(h.app.work_week_on(h.app.date), [8.0, 8.0, 8.0, 8.0, 0.0]);
    }

    #[test]
    fn a_new_work_week_starts_this_week_unless_a_date_is_typed() {
        let mut h = Harness::new();
        let d = |m, n| NaiveDate::from_ymd_opt(2026, m, n).unwrap();
        week_with(&mut h, &[]); // today: Thu 26 Nov
        let set = |h: &mut Harness, text: &str| {
            h.key(KeyCode::F(4));
            ctrl(h, 'u');
            h.typ(text);
            h.key(KeyCode::Enter);
        };
        // looking at another week doesn't change where it starts: the week of today
        h.app.date = d(11, 10);
        set(&mut h, "8 8 8 8 0");
        assert_eq!(h.app.work_weeks.keys().copied().collect::<Vec<_>>(), [d(11, 23)]);
        assert_eq!(h.app.day_target(d(11, 27)), 0.0);
        assert_eq!(h.app.day_target(d(11, 6)), 8.0, "the weeks before it keep the default");
        // the popup starts as the week in force now
        h.key(KeyCode::F(4));
        assert!(matches!(&h.app.mode, Mode::WorkWeek { input, from, .. } if input.text() == "8 8 8 8 0" && *from == d(11, 23)));
        h.key(KeyCode::Esc);
        // a start date (any day of the week counts from its Monday) leaves the weeks before it alone
        set(&mut h, "6 6 6 6 6 9-12-2026");
        assert_eq!(h.app.work_weeks.keys().copied().collect::<Vec<_>>(), [d(11, 23), d(12, 7)]);
        assert_eq!(h.app.day_target(d(12, 9)), 6.0);
        assert_eq!(h.app.day_target(d(12, 4)), 0.0, "the weeks before are as they were");
        // a date in the past replaces what came after it
        set(&mut h, "8 8 8 8 8 2026-11-02");
        assert_eq!(h.app.work_weeks.keys().copied().collect::<Vec<_>>(), [d(11, 2)]);
        assert_eq!(h.app.day_target(d(12, 9)), 8.0);
        // a bad date is an error and changes nothing
        set(&mut h, "8 8 8 8 0 soon-ish");
        assert!(matches!(&h.app.mode, Mode::WorkWeek { error: Some(_), .. }));
        assert_eq!(h.app.work_weeks.len(), 1);
    }

    #[test]
    fn a_full_day_off_is_done_and_overbooking_is_marked() {
        let mut h = Harness::new();
        let d = |n| NaiveDate::from_ymd_opt(2026, 11, n).unwrap();
        week_with(&mut h, &[(d(23), 10.0), (d(24), 8.0), (d(25), 8.0), (d(26), 4.0)]);
        // Tue: all leave; Wed: half leave, half work; Thu (today): leave and work
        let week = h.app.weeks.get_mut(&monday_of(d(23))).unwrap();
        week[1].leave_id = Some("leave:1".into());
        week[2].leave_id = Some("leave:2".into());
        week[2].hours = 4.0;
        let mut work = week[2].clone();
        work.leave_id = None;
        work.id = "w".into();
        week.push(work);
        assert_eq!(h.app.day_state(d(23)), DayState::Over, "10 of 8 hours");
        assert_eq!(h.app.day_state(d(24)), DayState::Done, "a full day of leave is a complete day");
        assert_eq!(h.app.day_state(d(25)), DayState::Done, "leave and work together make the day");
        assert_eq!(h.app.day_state(d(26)), DayState::Due);
    }

    #[test]
    fn the_weeks_of_the_history_are_known_up_front() {
        let h = Harness::new();
        let monday = monday_of(h.app.today);
        for n in 1..=8 {
            assert!(h.app.weeks.contains_key(&(monday - Duration::days(7 * n))), "{n} weeks back");
        }
        // the oldest week, only partly inside the history, is read in full
        assert!(h.app.weeks.contains_key(&monday_of(h.app.today - Duration::days(MAX_DAYS_BACK))));
        assert!(!h.app.weeks.contains_key(&(monday - Duration::days(7 * 10))));
    }

    #[test]
    fn refresh_reads_the_whole_window_again() {
        let mut h = Harness::new();
        let monday = monday_of(h.app.today) - Duration::days(14);
        let fresh = h.app.weeks[&monday].clone();
        // a week changed elsewhere (or never right): refresh puts the real one back
        h.app.weeks.insert(monday, vec![Hour { id: "stale".into(), hours: 1.0, ..Default::default() }]);
        ctrl(&mut h, 'r');
        assert_eq!(h.app.weeks[&monday], fresh);
    }

    #[test]
    fn old_dismissals_are_dropped() {
        let mut h = Harness::new();
        let (old, recent) = (h.app.today - Duration::days(FLAG_DAYS_BACK + 1), h.app.today - Duration::days(3));
        h.app.use_settings(crate::settings::Settings { dismissed: BTreeSet::from([old, recent]), ..Default::default() });
        assert_eq!(h.app.dismissed, BTreeSet::from([recent]));
    }

    #[test]
    fn flagging_is_a_checkbox_in_the_work_week_popup() {
        let mut h = Harness::new();
        let d = |n| NaiveDate::from_ymd_opt(2026, 11, n).unwrap();
        assert!(!h.app.flag_underbooked, "off unless ~/.timesheet says `[underbooked] flag=true`");
        week_with(&mut h, &[(d(23), 8.0), (d(24), 10.0), (d(25), 2.0)]);
        assert!(h.app.flag_underbooked);
        assert_eq!((h.app.day_state(d(25)), h.app.day_state(d(26))), (DayState::Missed, DayState::Due));
        // Tab ticks it off, Enter saves
        h.key(KeyCode::F(4));
        assert!(matches!(&h.app.mode, Mode::WorkWeek { flag: true, .. }));
        h.key(KeyCode::Tab);
        assert!(matches!(&h.app.mode, Mode::WorkWeek { flag: false, .. }));
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal) && !h.app.flag_underbooked);
        // nothing is flagged, no count, no jump; the other states stay
        assert_eq!((h.app.day_state(d(25)), h.app.day_state(d(26))), (DayState::Open, DayState::Open));
        assert!(h.app.underbooked_days().is_empty());
        assert_eq!(h.app.underbooked_this_week(), 0);
        assert_eq!(h.app.day_state(d(23)), DayState::Done);
        assert_eq!(h.app.day_state(d(24)), DayState::Over);
        h.app.date = d(26);
        h.key(KeyCode::F(6));
        assert_eq!(h.app.date, d(26));
        // the popup starts as it is now, and Esc leaves it
        h.key(KeyCode::F(4));
        assert!(matches!(&h.app.mode, Mode::WorkWeek { flag: false, .. }));
        h.key(KeyCode::Tab);
        h.key(KeyCode::Esc);
        assert!(!h.app.flag_underbooked);
        // and back on
        h.key(KeyCode::F(4));
        h.key(KeyCode::Tab);
        h.key(KeyCode::Enter);
        assert!(h.app.flag_underbooked);
        assert_eq!(h.app.day_state(d(25)), DayState::Missed);
    }

    #[test]
    fn an_update_is_said_in_a_toast_and_stays_in_the_header() {
        let mut h = Harness::new();
        assert_eq!(h.app.updated_to, None);
        h.app.on_update(crate::update::Event::Blocked { version: "1.4.0".into() });
        assert!(h.app.toast.as_ref().is_some_and(|t| t.text.contains("1.4.0") && t.text.contains("releases")));
        assert_eq!(h.app.updated_to, None, "nothing was installed");
        h.app.on_update(crate::update::Event::Updated { version: "1.4.0".into() });
        assert!(h.app.toast.as_ref().is_some_and(|t| t.text.contains("1.4.0") && t.text.contains("restart")));
        assert_eq!(h.app.updated_to.as_deref(), Some("1.4.0"));
    }

    #[test]
    fn entries_are_booked_from_the_day_start_one_after_the_other() {
        let mut h = Harness::new();
        let day = today().format("%Y-%m-%d").to_string();
        // the demo's entry of today (2:00, booked without a time) is over long before the day starts
        h.typ("tech 1");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[0]["start_date"], format!("{day} 08:30:00").as_str());
        h.typ("tech 1.30");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[1]["start_date"], format!("{day} 09:30:00").as_str(), "where the first ended");
        h.typ("rensa 2");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[2]["start_date"], format!("{day} 11:00:00").as_str());
        // the time a day starts is a setting of its own (F7)
        h.key(KeyCode::F(7));
        assert!(matches!(&h.app.mode, Mode::DayStart { input, .. } if input.text() == "8:30"));
        ctrl(&mut h, 'u');
        h.typ("9:15");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.app.day_start, NaiveTime::from_hms_opt(9, 15, 0).unwrap());
        h.key(KeyCode::PageUp); // a day with nothing after 2:00 yet
        h.typ("tech 1");
        h.key(KeyCode::Enter);
        let day = (today() - Duration::days(1)).format("%Y-%m-%d").to_string();
        assert!(h.backend.posted[3]["start_date"].as_str().unwrap().starts_with(&day));
        // the popup shows the time as it is now, and a bad one is an error
        h.key(KeyCode::F(7));
        assert!(matches!(&h.app.mode, Mode::DayStart { input, .. } if input.text() == "9:15"));
        ctrl(&mut h, 'u');
        h.typ("25");
        h.key(KeyCode::Enter);
        assert!(matches!(&h.app.mode, Mode::DayStart { error: Some(_), .. }));
        // the start times column is a checkbox in the same popup, off until it's ticked
        assert!(!h.app.show_start_times);
        assert!(matches!(&h.app.mode, Mode::DayStart { show: false, .. }));
        h.key(KeyCode::Tab);
        assert!(matches!(&h.app.mode, Mode::DayStart { show: true, .. }));
        ctrl(&mut h, 'u');
        h.typ("9:15");
        h.key(KeyCode::Enter);
        assert!(h.app.show_start_times);
        h.key(KeyCode::F(7));
        assert!(matches!(&h.app.mode, Mode::DayStart { show: true, .. }), "the popup shows the setting as it is");
        assert_eq!(h.app.day_start, NaiveTime::from_hms_opt(9, 15, 0).unwrap());
    }

    #[test]
    fn the_next_start_follows_the_day_but_always_fits_in_it() {
        let mut h = Harness::new();
        let d = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let entry = |id: &str, end: &str| Hour { id: id.into(), hours: 1.0, start_date: format!("{d} 00:00:00"), end_date: format!("{d} {end}"), ..Default::default() };
        let at = |t: &str| d.and_hms_opt(t[..2].parse().unwrap(), t[3..5].parse().unwrap(), 0).unwrap();
        week_with(&mut h, &[]);
        let monday = monday_of(d);
        // nothing booked, or only early entries: the day start
        assert_eq!(h.app.next_start(d, 1.0, None), at("08:30"));
        h.app.weeks.insert(monday, vec![entry("a", "05:30:00")]);
        assert_eq!(h.app.next_start(d, 1.0, None), at("08:30"));
        // after the last entry; an entry being replaced doesn't count
        h.app.weeks.insert(monday, vec![entry("a", "10:00:00"), entry("b", "11:15:00")]);
        assert_eq!(h.app.next_start(d, 1.0, None), at("11:15"));
        assert_eq!(h.app.next_start(d, 1.0, Some("b")), at("10:00"));
        // leave doesn't take up the day
        let mut leave = entry("l", "17:00:00");
        leave.leave_id = Some("leave:1".into());
        h.app.weeks.insert(monday, vec![leave]);
        assert_eq!(h.app.next_start(d, 1.0, None), at("08:30"));
        // a day that is nearly full: back so that it ends at midnight, never into the next day
        h.app.weeks.insert(monday, vec![entry("a", "23:30:00")]);
        assert_eq!(h.app.next_start(d, 2.0, None), at("22:00"));
        let mut past_midnight = entry("a", "00:30:00");
        past_midnight.end_date = format!("{} 00:30:00", d + Duration::days(1));
        h.app.weeks.insert(monday, vec![past_midnight]);
        assert_eq!(h.app.next_start(d, 1.5, None), at("22:30"));
        // a later day start
        h.app.weeks.insert(monday, vec![]);
        h.app.day_start = NaiveTime::from_hms_opt(9, 0, 0).unwrap();
        assert_eq!(h.app.next_start(d, 1.0, None), at("09:00"));
    }

    #[test]
    fn the_day_list_runs_from_the_earliest_start_whatever_order_simplicate_sends() {
        let mut h = Harness::new();
        let d = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let entry = |id: &str, from: &str| Hour {
            id: id.into(),
            hours: 1.0,
            start_date: format!("{d} {from}:00"),
            project: Some(Named { id: "p".into(), name: "P".into() }),
            ..Default::default()
        };
        // newest first, as the API sorts them; two without a time keep their order
        week_with(&mut h, &[]);
        h.app.weeks.insert(monday_of(d), vec![entry("c", "10:30"), entry("b", "09:30"), entry("a", "08:30"), entry("x", "00:00"), entry("y", "00:00")]);
        let ids: Vec<&str> = h.app.day_entries().iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["x", "y", "a", "b", "c"]);
    }

    #[test]
    fn an_edited_entry_keeps_its_start_and_the_ones_it_runs_into_move_on() {
        let mut h = Harness::new();
        let d = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let at = |t: &str| d.and_hms_opt(t[..2].parse().unwrap(), t[3..5].parse().unwrap(), 0).unwrap();
        let entry = |id: &str, from: &str, to: &str, hours: f64| Hour {
            id: id.into(),
            hours,
            start_date: format!("{d} {from}:00"),
            end_date: format!("{d} {to}:00"),
            project: Some(Named { id: "p".into(), name: "P".into() }),
            ..Default::default()
        };
        week_with(&mut h, &[]);
        let monday = monday_of(d);
        h.app.weeks.insert(
            monday,
            vec![entry("a", "08:30", "09:30", 1.0), entry("b", "09:30", "10:30", 1.0), entry("c", "10:30", "11:30", 1.0), entry("e", "13:00", "14:00", 1.0)],
        );
        // a becomes 2 hours: it stays at 8:30, b and c follow, the one after a gap stays
        assert_eq!(h.app.next_start(d, 2.0, Some("a")), at("08:30"));
        let moves: Vec<_> = h.app.moves_after(d, at("08:30"), 2.0, Some("a")).unwrap().into_iter().map(|(h, to)| (h.id, to)).collect();
        assert_eq!(moves, vec![("b".to_string(), at("10:30")), ("c".to_string(), at("11:30"))]);
        // a shorter entry moves nothing
        assert!(h.app.moves_after(d, at("08:30"), 0.5, Some("a")).unwrap().is_empty());
        // the middle one grows: only what follows it moves
        assert_eq!(h.app.next_start(d, 2.0, Some("b")), at("09:30"));
        let moves: Vec<_> = h.app.moves_after(d, at("09:30"), 2.0, Some("b")).unwrap().into_iter().map(|(h, to)| h.id.clone() + &to.format("%H:%M").to_string()).collect();
        assert_eq!(moves, vec!["c11:30"]);
        // a locked entry in the way can't be pushed: the edit goes after the day's last entry instead
        let mut locked = entry("c", "10:30", "11:30", 1.0);
        locked.locked = Some(true);
        h.app.weeks.insert(monday, vec![entry("a", "08:30", "09:30", 1.0), entry("b", "09:30", "10:30", 1.0), locked]);
        assert!(h.app.moves_after(d, at("08:30"), 2.0, Some("a")).is_none());
        assert_eq!(h.app.next_start(d, 2.0, Some("a")), at("11:30"));
        // pushing past midnight isn't possible either
        let late = entry("z", "22:00", "23:00", 1.0);
        h.app.weeks.insert(monday, vec![entry("a", "21:30", "22:00", 0.5), late]);
        assert!(h.app.moves_after(d, at("21:30"), 2.0, Some("a")).is_none());
        // an entry booked without a time (at midnight) isn't pinned to it: it goes to the day's end
        h.app.weeks.insert(monday, vec![entry("a", "00:00", "01:00", 1.0), entry("b", "08:30", "09:30", 1.0)]);
        assert_eq!(h.app.next_start(d, 1.0, Some("a")), at("09:30"));
    }

    #[test]
    fn f6_walks_through_the_underbooked_days() {
        let mut h = Harness::new();
        let d = |n| NaiveDate::from_ymd_opt(2026, 11, n).unwrap();
        week_with(&mut h, &[(d(23), 8.0), (d(25), 2.0)]);
        // the weeks before this one are loaded and empty (every weekday there is short): look at this week only
        h.app.weeks.retain(|k, _| *k == monday_of(d(26)));
        assert_eq!(h.app.underbooked_days(), vec![d(24), d(25)], "Tue and Wed: Mon is full, today isn't past");
        assert_eq!(h.app.underbooked_this_week(), 2);
        h.app.date = d(18);
        assert_eq!(h.app.underbooked_this_week(), 0, "the flags are only for the week on show");
        h.app.date = d(26);
        h.key(KeyCode::F(6));
        assert_eq!(h.app.date, d(24), "from today, round to the oldest");
        h.key(KeyCode::F(6));
        assert_eq!(h.app.date, d(25));
        h.key(KeyCode::F(6));
        assert_eq!(h.app.date, d(24), "and around again");
        h.app.dismissed.extend([d(24), d(25)]);
        h.key(KeyCode::F(6));
        assert_eq!(h.app.date, d(24), "dismissed days are left out");
        assert!(h.app.toast.as_ref().is_some_and(|t| !t.text.is_empty()));
    }

    #[test]
    fn parses_lines() {
        let c = cfg();
        let p = parse_line("tech 1.30 code review  x", &c).unwrap();
        assert_eq!(p.tag, "TECH");
        assert_eq!(p.hours, Some(Ok(1.5)));
        assert_eq!(p.summary, "code review  x");
        assert!(!p.force);
        let p = parse_line("acme! 2", &c).unwrap();
        assert!(p.force);
        assert_eq!(p.tag, "ACME");
        assert!(parse_line("   ", &c).is_none());
        assert!(!parse_line("tech", &c).unwrap().tag_done);
    }

    #[test]
    fn known_tag_posts_without_questions() {
        let mut h = Harness::new();
        assert!(h.app.employee.is_some());
        // RENSA was seeded from history notes
        h.typ("rensa 1.30 api design");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal), "no picker expected");
        assert_eq!(h.backend.posted.len(), 1);
        let body = &h.backend.posted[0];
        assert_eq!(body["project_id"], "project:rensa");
        assert_eq!(body["projectservice_id"], "service:rensa-dev");
        assert_eq!(body["type_id"], "hourstype:be");
        assert_eq!(body["hours"], 1.5);
        assert_eq!(body["note"], "[RENSA] api design");
        assert!(h.app.input.is_empty());
        assert_eq!(h.app.cache.tags["RENSA"].summary, "api design");
    }

    #[test]
    fn configured_tag_single_service_single_type_is_automatic() {
        let mut h = Harness::new();
        h.app.cache.tags.remove("TECH");
        h.typ("tech 45m");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.backend.posted[0]["project_id"], "project:tech");
        // favourite type (Backend developer) chosen out of two
        assert_eq!(h.backend.posted[0]["type_id"], "hourstype:be");
        assert_eq!(h.backend.posted[0]["note"], "[TECH]");
    }

    #[test]
    fn ambiguous_project_is_saved_to_config() {
        let mut h = Harness::new();
        h.app.cache.tags.remove("ACME");
        h.app.cache.project_service.clear();
        h.typ("acme 1 build stuff");
        h.key(KeyCode::Enter);
        let Mode::Picker(p) = &h.app.mode else { panic!("expected project picker") };
        assert_eq!(p.items.len(), 2);
        // filter to the webshop and pick it: stored as ACME=number, no questions
        h.typ("webshop");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.app.cfg.project_numbers["ACME"], "400-001");
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.backend.posted[0]["project_id"], "project:acme1");
        assert!(h.app.toast.as_ref().unwrap().text.contains("ACME=400-001"), "{:?}", h.app.toast.as_ref().map(|t| &t.text));

        // second time: no questions, even without the remembered choice
        h.app.cache.tags.remove("ACME");
        h.app.lookups.clear();
        h.typ("acme 2");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted.len(), 2);
        assert_eq!(h.backend.posted[1]["project_id"], "project:acme1");
    }

    #[test]
    fn no_match_pick_is_saved_to_config() {
        let mut h = Harness::new();
        h.typ("zzz 1 misc");
        h.key(KeyCode::Enter);
        let Mode::Picker(_) = &h.app.mode else { panic!("expected fallback picker") };
        h.typ("webshop");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted[0]["note"], "[ZZZ] misc");
        assert_eq!(h.app.cfg.project_numbers["ZZZ"], "400-001");
    }

    #[test]
    fn ticket_tags_store_their_prefix() {
        let mut h = Harness::new();
        assert_eq!(h.app.tag_key("zzz-123").as_deref(), Some("ZZZ"));
        h.app.cfg.aliases.insert("ZZ".into(), "ZZZ".into());
        assert_eq!(h.app.tag_key("zz!").as_deref(), Some("ZZZ")); // aliases store under their target
        assert_eq!(h.app.tag_key("103-265"), None);
        assert_eq!(h.app.tag_key("a.b"), None);
        h.typ("zzz-123 1 ticket");
        h.key(KeyCode::Enter);
        h.typ("webshop");
        h.key(KeyCode::Enter);
        assert_eq!(h.app.cfg.project_numbers["ZZZ"], "400-001");
        assert!(!h.app.cfg.project_numbers.contains_key("ZZZ-123"));
        // another ticket of the same prefix now resolves without asking
        h.app.lookups.clear();
        h.app.cache.tags.clear();
        h.typ("zzz-456 1");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted[1]["project_id"], "project:acme1");
    }

    fn jira_harness() -> Harness {
        let mut h = Harness::new();
        h.app.jira_enabled = true;
        h.app.cfg.project_numbers.insert("ZZZ".into(), "400-001".into());
        h
    }

    fn title(h: &mut Harness, key: &str, result: Result<Option<String>, String>) {
        h.app.on_jira(jira::Event::Title { key: key.into(), result });
        h.pump();
    }

    #[test]
    fn jira_title_becomes_the_description() {
        let mut h = jira_harness();
        h.typ("zzz-7 1 pairing");
        assert_eq!(h.app.jira_outbox, vec!["ZZZ-7".to_string()], "looked up while typing");
        h.key(KeyCode::Enter);
        assert!(h.backend.posted.is_empty(), "waits for the title");
        assert!(h.app.busy.as_deref().unwrap_or_default().contains("Jira"));
        title(&mut h, "ZZZ-7", Ok(Some("Fix login".into())));
        assert_eq!(h.backend.posted[0]["note"], "[ZZZ-7] Fix login — pairing");
        assert_eq!(h.backend.posted[0]["project_id"], "project:acme1", "project still comes from the tag");
        // the remembered note doesn't replace the title; no second lookup
        h.app.jira_outbox.clear();
        h.typ("zzz-7 0.30");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[1]["note"], "[ZZZ-7] Fix login");
        assert!(h.app.jira_outbox.is_empty());
        // editing (^E) an entry whose note already holds the title
        let i = h.app.day_entries().iter().position(|e| e.note == "[ZZZ-7] Fix login — pairing").expect("entry listed");
        h.app.selected = Some(i);
        h.app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        h.pump();
        assert_eq!(h.app.input.text(), "zzz-7 1:00 Fix login — pairing");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[2]["note"], "[ZZZ-7] Fix login — pairing");
        assert_eq!(h.backend.deleted.len(), 1, "old entry replaced");
    }

    #[test]
    fn jira_trouble_never_blocks_logging() {
        let mut h = jira_harness();
        h.typ("zzz-8 1 typed note");
        h.key(KeyCode::Enter);
        title(&mut h, "ZZZ-8", Err("not logged in to Jira".into()));
        assert_eq!(h.backend.posted[0]["note"], "[ZZZ-8] typed note");
        assert!(h.app.toast.as_ref().unwrap().text.contains("no Jira title"), "{:?}", h.app.toast);
        // unknown ticket
        h.typ("zzz-9 1");
        h.key(KeyCode::Enter);
        title(&mut h, "ZZZ-9", Ok(None));
        assert_eq!(h.backend.posted[1]["note"], "[ZZZ-9]");
        assert!(h.app.toast.as_ref().unwrap().text.contains("not found in Jira"));
        // a Jira that doesn't answer
        h.typ("zzz-10 1 slow");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted.len(), 2);
        h.app.jira.insert("ZZZ-10".into(), JiraTitle::Pending(Instant::now() - JIRA_WAIT - std::time::Duration::from_secs(1)));
        h.app.tick();
        h.pump();
        assert_eq!(h.backend.posted[2]["note"], "[ZZZ-10] slow");
        // after a login, failed titles are fetched again
        h.app.jira_outbox.clear();
        h.app.on_jira(jira::Event::LoginDone(Ok(())));
        h.typ("zzz-8 1");
        assert_eq!(h.app.jira_outbox, vec!["ZZZ-8".to_string()]);
    }

    #[test]
    fn no_jira_lookups_when_off_or_not_a_ticket() {
        let mut h = Harness::new();
        h.typ("zzz-7 1");
        assert!(h.app.jira_outbox.is_empty(), "jira disabled");
        let mut h = jira_harness();
        h.typ("tech 1 x");
        h.typ("");
        h.app.input.clear();
        h.typ("103-265 1");
        assert!(h.app.jira_outbox.is_empty(), "{:?}", h.app.jira_outbox);
    }

    #[test]
    fn force_repicks_a_saved_tag_and_replaces_the_line() {
        let dir = std::env::temp_dir().join(format!("timesheet-app-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timesheet");
        std::fs::write(&path, crate::config::initial_config(crate::config::DEFAULT_URL, crate::config::Auth::Key { key: "k", secret: "s" })).unwrap();
        let mut h = Harness::new();
        h.app.cfg.path = Some(path.clone());
        // wrong pick first
        h.typ("zzz 1");
        h.key(KeyCode::Enter);
        h.typ("webshop");
        h.key(KeyCode::Enter);
        assert!(std::fs::read_to_string(&path).unwrap().contains("ZZZ=400-001"));
        // zzz! offers all open projects again; the new choice replaces the line
        h.typ("zzz! 1");
        h.key(KeyCode::Enter);
        let Mode::Picker(p) = &h.app.mode else { panic!("expected project picker") };
        assert_eq!(p.subtitle, "project");
        h.typ("tech");
        h.key(KeyCode::Enter);
        while let Mode::Picker(_) = h.app.mode {
            h.key(KeyCode::Enter); // service / type pickers forced by `!`
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("ZZZ=103-265") && !text.contains("ZZZ=400-001"), "{text}");
        assert_eq!(h.backend.posted[1]["project_id"], "project:tech");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dry_run_does_not_write_config() {
        let mut h = Harness::new();
        h.app.dry_run = true;
        h.app.cfg.path = Some(std::path::PathBuf::from("/nonexistent/timesheet"));
        h.typ("zzz 1");
        h.key(KeyCode::Enter);
        h.typ("webshop");
        h.key(KeyCode::Enter);
        // in memory only (the path doesn't exist, so a write would have failed)
        assert_eq!(h.app.cfg.project_numbers["ZZZ"], "400-001");
        let t = &h.app.toast.as_ref().unwrap().text;
        assert!(t.starts_with("dry-run: would log") && t.contains("would add ZZZ=400-001"), "{t}");
    }

    #[test]
    fn picking_a_tagged_project_does_not_ask() {
        let mut h = Harness::new();
        h.typ("zzz 1");
        h.key(KeyCode::Enter);
        h.typ("tech meeting"); // configured as TECH
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted[0]["project_id"], "project:tech");
    }

    #[test]
    fn force_reselects_service() {
        let mut h = Harness::new();
        h.typ("rensa! 1");
        h.key(KeyCode::Enter);
        let Mode::Picker(p) = &h.app.mode else { panic!("expected picker") };
        assert_eq!(p.subtitle, "service");
        h.key(KeyCode::Down);
        h.key(KeyCode::Enter);
        // Hosting & support only has one hour type -> posts
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.backend.posted[0]["projectservice_id"], "service:rensa-ops");
    }

    #[test]
    fn unknown_tag_falls_back_to_all_projects_and_escape_cancels() {
        let mut h = Harness::new();
        h.typ("zzz 1");
        h.key(KeyCode::Enter);
        let Mode::Picker(p) = &h.app.mode else { panic!("expected picker") };
        assert_eq!(p.items.len(), 5);
        h.key(KeyCode::Esc);
        assert!(h.app.draft.is_none());
        assert_eq!(h.app.input.text(), "zzz 1");
        assert!(h.backend.posted.is_empty());
    }

    #[test]
    fn config_number_beats_remembered_project() {
        let mut h = Harness::new();
        // remembered: TECH -> Acme webshop (e.g. config was changed since)
        let acme = h.backend.projects.iter().find(|p| p.id == "project:acme1").unwrap().clone();
        h.app.cache.tags.insert("TECH".into(), TagMemo { project: acme, summary: "old".into(), ..Default::default() });
        assert!(h.app.memo("TECH").is_none());
        h.typ("tech 1");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[0]["project_id"], "project:tech");
        // remembered again, now with the configured number -> valid without lookup
        assert_eq!(h.app.cache.tags["TECH"].project.project_number, "103-265");
        h.app.lookups.clear();
        assert!(h.app.memo("TECH").is_some());
    }

    #[test]
    fn typeahead_during_post_is_replayed() {
        let mut h = Harness::new();
        h.typ("rensa 1"); // the space prefetches the services
        h.app.submit();
        assert!(h.app.inflight.contains("post"), "known tag goes straight to post");
        for c in "tech".chars() {
            h.app.on_key(KeyEvent::from(KeyCode::Char(c)));
        }
        h.app.on_key(KeyEvent::from(KeyCode::Esc)); // buffered, must not cancel the post (closes the dropdown on replay)
        h.app.on_key(KeyEvent::from(KeyCode::Char('x')));
        h.pump();
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.app.input.text(), "techx");
    }

    #[test]
    fn typing_while_resolving_is_ignored() {
        let mut h = Harness::new();
        h.app.input.set("zzz 1");
        h.app.submit(); // lookup queued, not yet answered
        assert!(h.app.busy.is_some());
        h.app.on_key(KeyEvent::from(KeyCode::Char('x')));
        assert_eq!(h.app.input.text(), "zzz 1");
        h.pump();
        assert!(matches!(h.app.mode, Mode::Picker(_)));
    }

    #[test]
    fn bad_hours_do_not_post() {
        let mut h = Harness::new();
        h.typ("rensa 1.75");
        h.key(KeyCode::Enter);
        assert!(h.backend.posted.is_empty());
        assert_eq!(h.app.toast.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn date_navigation_is_clamped() {
        let mut h = Harness::new();
        h.key(KeyCode::PageDown);
        assert_eq!(h.app.date, today());
        h.key(KeyCode::PageUp);
        assert_eq!(h.app.date, today() - Duration::days(1));
        for _ in 0..100 {
            h.key(KeyCode::PageUp);
        }
        assert_eq!(h.app.date, today() - Duration::days(MAX_DAYS_BACK));
    }

    #[test]
    fn logs_on_selected_date() {
        let mut h = Harness::new();
        h.key(KeyCode::PageUp);
        h.key(KeyCode::PageUp);
        h.typ("tech 1");
        h.key(KeyCode::Enter);
        let d = (today() - Duration::days(2)).format("%Y-%m-%d").to_string();
        assert_eq!(h.backend.posted[0]["start_date"], format!("{d} 08:30:00").as_str());
    }

    #[test]
    fn edit_replaces_entry() {
        let mut h = Harness::new();
        h.key(KeyCode::Down); // select today's first entry ([RENSA] api work 2h)
        let old = h.app.selected_entry().unwrap().id.clone();
        h.app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(h.app.input.text(), "rensa 2:00 api work");
        h.key(KeyCode::Backspace);
        h.key(KeyCode::Backspace);
        h.key(KeyCode::Backspace);
        h.key(KeyCode::Backspace);
        h.typ("docs");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.backend.posted[0]["note"], "[RENSA] api docs");
        assert_eq!(h.backend.deleted, vec![old]);
        assert!(h.app.editing.is_none());
    }

    #[test]
    fn making_an_entry_longer_books_the_ones_it_runs_into_again_later() {
        let mut h = Harness::new();
        let day = today().format("%Y-%m-%d").to_string();
        // today's first two entries back to back from 8:30, as a start-time booking leaves them
        let mut second = h.backend.hours.iter().find(|x| x.date() == Some(today()) && x.editable()).unwrap().clone();
        second.id = "hours:second".into();
        second.note = "[TECH] sync".into();
        h.backend.hours.push(second);
        let mut ids = Vec::new();
        for (i, h_) in h.backend.hours.iter_mut().filter(|x| x.date() == Some(today()) && x.editable()).take(2).enumerate() {
            let (from, to) = if i == 0 { ("08:30", "10:30") } else { ("10:30", "12:00") };
            h_.start_date = format!("{day} {from}:00");
            h_.end_date = format!("{day} {to}:00");
            ids.push(h_.id.clone());
        }
        assert_eq!(ids.len(), 2);
        h.app.weeks.insert(monday_of(today()), h.backend.hours.clone());
        h.key(KeyCode::Down);
        assert_eq!(h.app.selected_entry().unwrap().id, ids[0]);
        h.app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL));
        assert_eq!(h.app.input.text(), "rensa 2:00 api work");
        // 2 hours become 3: the first stays at 8:30 until 11:30, the second follows from 11:30
        h.key(KeyCode::Home);
        for _ in 0.."rensa ".len() {
            h.key(KeyCode::Right);
        }
        h.key(KeyCode::Delete);
        h.key(KeyCode::Delete);
        h.key(KeyCode::Delete);
        h.key(KeyCode::Delete);
        h.typ("3");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted.len(), 2, "the edit and the entry that moved: {:?}", h.backend.posted);
        assert_eq!(h.backend.posted[0]["start_date"], format!("{day} 08:30:00").as_str());
        assert_eq!(h.backend.posted[0]["hours"], 3.0);
        assert_eq!(h.backend.posted[1]["start_date"], format!("{day} 11:30:00").as_str());
        assert_eq!(h.backend.deleted, ids);
    }

    #[test]
    fn delete_requires_confirmation_and_skips_leave() {
        let mut h = Harness::new();
        h.key(KeyCode::Down);
        h.app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(matches!(h.app.mode, Mode::ConfirmDelete(_)));
        h.key(KeyCode::Char('n'));
        assert!(h.backend.deleted.is_empty());
        h.app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        h.key(KeyCode::Char('y'));
        assert_eq!(h.backend.deleted.len(), 1);

        // leave rows are protected
        let mut leave = h.backend.hours[0].clone();
        leave.id = "hours:leave".into();
        leave.leave_id = Some("leave:1".into());
        leave.start_date = format!("{} 08:30:00", today().format("%Y-%m-%d"));
        h.app.weeks.get_mut(&monday_of(today())).unwrap().insert(0, leave);
        h.app.selected = Some(0);
        h.app.on_key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL));
        assert!(matches!(h.app.mode, Mode::Normal));
    }

    #[test]
    fn post_failure_forgets_tag() {
        struct Failing(FakeBackend);
        impl crate::api::Backend for Failing {
            fn current_employee(&mut self) -> anyhow::Result<Employee> { self.0.current_employee() }
            fn projects(&mut self, q: &crate::api::Query) -> anyhow::Result<Vec<Project>> { self.0.projects(q) }
            fn services(&mut self, q: &crate::api::Query) -> anyhow::Result<Vec<Service>> { self.0.services(q) }
            fn hours(&mut self, e: &str, f: NaiveDate, t: NaiveDate) -> anyhow::Result<Vec<Hour>> { self.0.hours(e, f, t) }
            fn post_hours(&mut self, _: &serde_json::Value) -> anyhow::Result<serde_json::Value> { anyhow::bail!("HTTP 400") }
            fn delete_hours(&mut self, id: &str) -> anyhow::Result<()> { self.0.delete_hours(id) }
            fn planning(&mut self, e: &str, f: NaiveDate, t: NaiveDate) -> anyhow::Result<Vec<Planned>> { self.0.planning(e, f, t) }
        }
        let mut b = FakeBackend::demo();
        b.delay = None;
        let mut fb = Failing(b);
        let mut app = App::new(cfg(), Cache::default(), today());
        let mut pump = |app: &mut App| {
            while !app.outbox.is_empty() {
                for job in app.outbox.drain(..).collect::<Vec<_>>() {
                    let ev = worker::run(&mut fb, &app.cfg, job.clone()).unwrap_or_else(|e| Event::Failed { job, error: e.to_string() });
                    app.on_event(ev);
                }
            }
        };
        pump(&mut app);
        app.input.set("rensa 1");
        app.submit();
        pump(&mut app);
        assert!(!app.cache.tags.contains_key("RENSA"));
        assert_eq!(app.input.text(), "rensa 1");
        assert_eq!(app.toast.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn parses_service_query() {
        let p = parse_line("rensa/host 1 x", &cfg()).unwrap();
        assert_eq!((p.tag.as_str(), p.service.as_deref(), p.force), ("RENSA", Some("host"), false));
        assert!(parse_line("rensa/", &cfg()).unwrap().tag_done);
        let p = parse_line("rensa!/host 1", &cfg()).unwrap();
        assert!(p.force && p.service.as_deref() == Some("host"));
    }

    #[test]
    fn dropdown_project_binds_typed_tag_without_asking() {
        let mut h = Harness::new();
        assert_eq!(h.app.open_projects.len(), 5);
        h.typ("web");
        let dd = h.app.dropdown();
        let i = dd.iter().position(|c| c.label.contains("Webshop")).expect("webshop offered");
        assert_eq!(dd[i].kind, crate::complete::Kind::Project);
        for _ in 0..=i {
            h.key(KeyCode::Down);
        }
        h.key(KeyCode::Enter); // accepts the highlighted item, does not submit
        assert!(matches!(h.app.mode, Mode::Normal), "no tag prompt");
        assert_eq!(h.app.input.text(), "web ");
        h.typ("1 shop");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted[0]["project_id"], "project:acme1");
        assert_eq!(h.backend.posted[0]["note"], "[WEB] shop");
        assert_eq!(h.app.cfg.project_numbers["WEB"], "400-001", "bound tag saved once logged");

        // now offered as remembered tag
        h.typ("webs");
        let dd = h.app.dropdown();
        assert!(dd.iter().any(|c| c.kind == crate::complete::Kind::Tag && c.label == "WEB"));
        assert!(!dd.iter().any(|c| c.kind == crate::complete::Kind::Project && c.label.contains("Webshop")));
    }

    #[test]
    fn dropdown_reuses_existing_tag_for_project() {
        let mut h = Harness::new();
        h.typ("operate");
        let dd = h.app.dropdown();
        // ACME is remembered for "Acme - Operate & Optimise"
        assert_eq!(dd[0].kind, crate::complete::Kind::Tag);
        assert_eq!(dd[0].label, "ACME");
        h.key(KeyCode::Tab);
        assert_eq!(h.app.input.text(), "acme ");
    }

    #[test]
    fn service_completion_and_query() {
        let mut h = Harness::new();
        h.typ("rensa/ho");
        let dd = h.app.dropdown();
        assert_eq!(dd.len(), 1);
        assert_eq!(dd[0].label, "Hosting & support");
        h.key(KeyCode::Tab);
        assert_eq!(h.app.input.text(), "rensa/hosting-support ");
        h.typ("1");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[0]["projectservice_id"], "service:rensa-ops");
        // remembered for the plain tag afterwards
        h.typ("rensa 1");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[1]["projectservice_id"], "service:rensa-ops");
        // typed query without the dropdown
        h.typ("rensa/dev 1");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[2]["projectservice_id"], "service:rensa-dev");
        // no match: nothing posted
        h.typ("rensa/xyz 1");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted.len(), 3);
        assert_eq!(h.app.toast.as_ref().unwrap().level, Level::Error);
    }

    #[test]
    fn ticket_tags_resolve_through_their_prefix() {
        let p = parse_line("rensa-42 1 x", &cfg()).unwrap();
        assert_eq!((p.tag.as_str(), p.ticket.as_deref(), p.label()), ("RENSA", Some("RENSA-42"), "RENSA-42"));
        let p = parse_line("103-265 1", &cfg()).unwrap();
        assert_eq!((p.tag.as_str(), p.ticket), ("103-265", None));

        let mut h = Harness::new();
        h.typ("rensa/hosting 1 support");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[0]["projectservice_id"], "service:rensa-ops");
        // a ticket of RENSA reuses everything remembered for RENSA: no lookup, no pickers
        h.typ("rensa-42 1");
        assert!(h.app.dropdown().is_empty(), "nothing to complete on a ticket");
        assert!(!h.app.lookups.contains_key("RENSA-42"));
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted[1]["project_id"], "project:rensa");
        assert_eq!(h.backend.posted[1]["projectservice_id"], "service:rensa-ops");
        assert_eq!(h.backend.posted[1]["note"], "[RENSA-42]", "the prefix's note isn't reused for a ticket");
        assert!(h.app.toast.as_ref().unwrap().text.contains("RENSA-42"));
        // remembered under the prefix only; its note is kept
        assert!(!h.app.cache.tags.contains_key("RENSA-42"));
        assert_eq!(h.app.cache.tags["RENSA"].summary, "support");
        // a service query works on a ticket too
        h.typ("rensa-43/dev 1 fix");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[2]["projectservice_id"], "service:rensa-dev");
        assert_eq!(h.backend.posted[2]["note"], "[RENSA-43] fix");
    }

    fn ctrl(h: &mut Harness, c: char) {
        h.app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        h.pump();
        // the calendar thread, faked
        for day in h.app.cal_outbox.drain(..).collect::<Vec<_>>() {
            h.app.on_calendar(calendar::Event::Events { day, result: Ok(calendar::demo_events(day)) });
            h.pump();
        }
    }

    fn review(h: &Harness) -> &Review {
        h.app.review.as_ref().expect("review open")
    }

    #[test]
    fn week_breakdown_against_the_planning() {
        let mut h = Harness::new();
        // the demo's Tech meeting hours are on earlier weekdays: on a Monday they're
        // all last week, so log some today, for a not-planned project in any week
        h.typ("tech 1 sync");
        h.key(KeyCode::Enter);
        let b = h.app.week_breakdown();
        // the demo plans Rensa 6:00 and Acme O&O 1:30 every weekday
        let get = |b: &Breakdown, id: &str| b.rows.iter().find(|r| r.id == id).cloned().unwrap();
        let rensa = get(&b, "project:rensa");
        assert_eq!(rensa.planned, Some(30.0));
        assert_eq!(rensa.balance(), if rensa.booked < 30.0 { Balance::Under } else { Balance::Over });
        assert_eq!(get(&b, "project:tech").balance(), Balance::NotPlanned);
        assert_eq!(b.planned, Some(37.5));
        let week_total: f64 = h.app.week_hours().unwrap().iter().map(|x| x.hours).sum();
        assert_eq!(b.booked, week_total);
        assert_eq!(b.rows.iter().map(|r| r.booked).sum::<f64>() + b.leave.iter().map(|l| l.1).sum::<f64>(), week_total);
        // sorted by hours booked
        assert!(b.rows.windows(2).all(|w| w[0].booked >= w[1].booked));

        // a planned project without any hours yet still shows, and balances move with bookings
        h.backend.planned.push(crate::api::Planned { project_id: "project:intern".into(), hours: 1.0, ..Default::default() });
        h.app.refresh();
        h.pump();
        let intern = get(&h.app.week_breakdown(), "project:intern");
        assert_eq!((intern.booked, intern.planned, intern.balance()), (0.0, Some(5.0), Balance::Under));
        assert_eq!(intern.name, "Internal");
        let row = |booked: f64, planned: Option<f64>| ProjectRow { id: String::new(), name: String::new(), booked, planned };
        assert_eq!(row(5.0, Some(5.0)).balance(), Balance::OnPlan);
        assert_eq!(row(5.5, Some(5.0)).balance(), Balance::Over);

        // planning unavailable: booked hours only
        let mut h = Harness::new();
        let monday = h.app.monday();
        h.app.planned_weeks.remove(&monday);
        h.app.planning_failed.insert(monday);
        let b = h.app.week_breakdown();
        assert!(b.planning_failed && b.planned.is_none() && b.rows.iter().all(|r| r.planned.is_none()));
        // F2 toggles the panel
        h.key(KeyCode::F(2));
        assert!(!h.app.panel);
    }

    #[test]
    fn switches_language_with_f3() {
        use crate::i18n::{self, Choice, Lang};
        let mut h = Harness::new();
        h.key(KeyCode::F(3));
        assert!(matches!(h.app.mode, Mode::Language(0)), "starts at the current choice (system)");
        // 3: the third option (System, English, Nederlands, …)
        h.key(KeyCode::Char('3'));
        assert_eq!(h.app.language, Choice::Fixed(Lang::Nl));
        assert_eq!(i18n::current(), Lang::Nl);
        assert!(h.app.toast.as_ref().unwrap().text.contains("taal: Nederlands"));
        // messages from now on are Dutch
        h.typ("zzzz");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Hours { .. }));
        assert!(t!("hours.title", tag = "X").starts_with("Hoeveel uur"));
        h.key(KeyCode::Esc);
        // back to the system's language, with arrows and Enter
        h.app.input.clear();
        h.key(KeyCode::F(3));
        h.key(KeyCode::Up);
        h.key(KeyCode::Up);
        h.key(KeyCode::Enter);
        assert_eq!(h.app.language, Choice::System);
        i18n::set(Lang::En);
    }

    #[test]
    fn books_what_is_planned() {
        let mut h = Harness::new();
        ctrl(&mut h, 'p');
        assert!(matches!(h.app.mode, Mode::Review));
        let items = &review(&h).items;
        assert_eq!(items.len(), 2);
        // 6:00 planned on Rensa development, 2:00 already logged today
        assert_eq!((items[0].hours, items[0].tag.as_deref()), (4.0, Some("RENSA")));
        assert!(items[0].detail.contains("planned 6:00, 2:00 logged"), "{}", items[0].detail);
        h.key(KeyCode::Enter);
        let body = &h.backend.posted[0];
        assert_eq!((body["project_id"].as_str(), body["projectservice_id"].as_str()), (Some("project:rensa"), Some("service:rensa-dev")));
        assert_eq!((body["hours"].as_f64(), body["note"].as_str()), (Some(4.0), Some("[RENSA] Sprint work")));
        // on to the next one; skipping it closes the review
        assert!(matches!(h.app.mode, Mode::Review));
        assert_eq!(review(&h).selected, 1);
        h.key(KeyCode::Char('n'));
        assert!(h.app.review.is_none() && matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted.len(), 1);
        // all planned work is now logged or skipped (skips aren't remembered for planning)
        ctrl(&mut h, 'p');
        assert_eq!(review(&h).items.len(), 1, "only the skipped one is offered again");
        h.key(KeyCode::Esc);
        assert!(h.app.review.is_none());
    }

    #[test]
    fn edit_puts_a_suggestion_in_the_input() {
        let mut h = Harness::new();
        ctrl(&mut h, 'p');
        h.key(KeyCode::Char('e'));
        assert!(h.app.review.is_none());
        assert_eq!(h.app.input.text(), "rensa 4:00 Sprint work");
    }

    #[test]
    fn books_meetings_from_the_calendar() {
        let mut h = Harness::new();
        h.app.cal_enabled = true;
        ctrl(&mut h, 'o');
        let items = review(&h).items.clone();
        assert_eq!(items.len(), 3);
        // a known tag in the subject
        assert_eq!((items[0].tag.as_deref(), items[0].hours), (Some("ACME"), 0.25));
        assert!(items[1].tag.is_none() && items[2].tag.is_none());
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[0]["note"], "[ACME] Acme standup");
        assert_eq!(h.backend.posted[0]["project_id"], "project:acme2");

        // no tag: choose a project, then asked to remember it for the series
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Picker(_)));
        h.typ("internal");
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted[1]["note"], "[103-123] Weekly team sync");
        assert_eq!(h.backend.posted[1]["hours"], 1.0);
        // booked one after the other: the second starts where the first (15 minutes) ends
        let day = h.app.date.format("%Y-%m-%d").to_string();
        assert_eq!(h.backend.posted[0]["start_date"], format!("{day} 08:30:00").as_str());
        assert_eq!(h.backend.posted[1]["start_date"], format!("{day} 08:45:00").as_str());
        let Mode::Ask(Ask::Remember { key, tag, recurring, .. }) = h.app.mode.clone() else { panic!("{:?}", h.app.mode) };
        assert_eq!((key.as_str(), tag.as_str(), recurring), ("series:sync", "103-123", true));
        h.key(KeyCode::Char('y'));
        assert_eq!(h.app.cal_memory.remember["series:sync"], "103-123");

        // declining a one-off meeting asks nothing more and ends the review
        assert!(matches!(h.app.mode, Mode::Review));
        h.key(KeyCode::Char('n'));
        assert!(h.app.review.is_none());
        assert_eq!(h.app.cal_memory.done.len(), 2, "booked meetings aren't offered again");
        assert_eq!(h.app.cal_memory.skipped.len(), 1, "the declined one is remembered as skipped");
        // only the skipped one is listed again (struck through), nothing to do
        ctrl(&mut h, 'o');
        let r = review(&h).clone();
        assert_eq!(r.items.len(), 1);
        assert_eq!(r.items[0].status, crate::review::Status::Skipped);
        h.key(KeyCode::Esc);

        // the next day the series goes straight to the remembered project
        h.app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        h.pump();
        ctrl(&mut h, 'o');
        let sync = review(&h).items.iter().find(|i| i.note == "Weekly team sync").unwrap().clone();
        assert_eq!(sync.tag.as_deref(), Some("103-123"));
        assert!(sync.detail.contains("remembered"));
    }

    #[test]
    fn a_meeting_counts_as_booked_only_while_simplicate_has_its_entry() {
        let mut h = Harness::new();
        h.app.cal_enabled = true;
        ctrl(&mut h, 'o');
        h.key(KeyCode::Enter); // Acme standup, booked
        h.key(KeyCode::Char('q'));
        assert!(h.app.review.is_none());
        assert_eq!(h.app.cal_memory.done.len(), 1);
        let standup = |h: &Harness| review(h).items.iter().find(|i| i.label.contains("Acme standup")).map(|i| i.status);
        // booked, and the entry is there: not offered again
        ctrl(&mut h, 'o');
        assert_eq!(standup(&h), None);
        h.key(KeyCode::Char('q'));
        // the entry is gone from Simplicate (never made, or removed): the local memory
        // doesn't hide the meeting any more
        h.backend.hours.retain(|x| !x.note.contains("Acme standup"));
        ctrl(&mut h, 'r');
        ctrl(&mut h, 'o');
        assert_eq!(standup(&h), Some(crate::review::Status::Open));
    }

    #[test]
    fn declining_a_recurring_meeting_can_skip_the_series() {
        let mut h = Harness::new();
        h.app.cal_enabled = true;
        ctrl(&mut h, 'o');
        h.key(KeyCode::Char('n'));
        assert!(matches!(&h.app.mode, Mode::Ask(Ask::SkipSeries { key, .. }) if key == "series:standup"));
        h.key(KeyCode::Char('y'));
        assert_eq!(h.app.cal_memory.skip["series:standup"], "Acme standup");
        assert_eq!(review(&h).selected, 1);
        h.key(KeyCode::Esc);
        // other days list it as skipped (struck through), not to do
        h.app.on_key(KeyEvent::new(KeyCode::Left, KeyModifiers::ALT));
        h.pump();
        ctrl(&mut h, 'o');
        let standup = review(&h).items.iter().find(|i| i.note == "Acme standup").unwrap().clone();
        assert_eq!(standup.status, crate::review::Status::Skipped);
        // declining without skipping the series only declines this one
        h.key(KeyCode::Char('n'));
        assert!(matches!(&h.app.mode, Mode::Ask(Ask::SkipSeries { .. })));
        h.key(KeyCode::Char('n'));
        assert!(!h.app.cal_memory.skip.contains_key("series:sync"));
    }

    #[test]
    fn keys_typed_while_a_suggestion_posts_are_dropped() {
        let mut h = Harness::new();
        h.app.send(Job::Services { project_id: "project:rensa".into() });
        h.pump();
        ctrl(&mut h, 'p');
        // book without letting the post finish, then press Enter again
        h.app.on_key(KeyEvent::from(KeyCode::Enter));
        assert!(h.app.inflight.contains("post"));
        h.app.on_key(KeyEvent::from(KeyCode::Enter));
        h.pump();
        assert_eq!(h.backend.posted.len(), 1, "the second Enter didn't book the next item");
        assert!(matches!(h.app.mode, Mode::Review));
        assert_eq!(review(&h).selected, 1);
    }

    #[test]
    fn review_keeps_what_is_typed() {
        let mut h = Harness::new();
        h.typ("rensa 1 wip");
        // the review opens whatever is typed …
        ctrl(&mut h, 'p');
        assert!(h.app.review.is_some());
        // ^Y in a review doesn't book
        ctrl(&mut h, 'y');
        assert!(h.backend.posted.is_empty());
        // … and booking from it leaves the typed text alone
        h.key(KeyCode::Enter);
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.app.input.text(), "rensa 1 wip");
    }

    #[test]
    fn asks_for_missing_hours() {
        let mut h = Harness::new();
        h.typ("rensa");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Hours { .. }), "{:?}", h.app.mode);
        assert!(h.backend.posted.is_empty());
        // a wrong value is explained in the dialog
        h.typ("abc");
        h.key(KeyCode::Enter);
        assert!(matches!(&h.app.mode, Mode::Hours { error: Some(_), .. }));
        for _ in 0..3 {
            h.key(KeyCode::Backspace);
        }
        h.typ("1.30");
        h.key(KeyCode::Enter);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted[0]["hours"], 1.5);
        assert_eq!(h.backend.posted[0]["project_id"], "project:rensa");
        // esc cancels without logging
        h.typ("tech");
        h.key(KeyCode::Enter);
        h.key(KeyCode::Esc);
        assert!(matches!(h.app.mode, Mode::Normal));
        assert_eq!(h.backend.posted.len(), 1);
        assert_eq!(h.app.input.text(), "tech");
    }

    #[test]
    fn skipped_meetings_stay_listed_and_can_be_unskipped() {
        let mut h = Harness::new();
        h.app.cal_enabled = true;
        ctrl(&mut h, 'o');
        // skip the one-off meeting (the third)
        h.app.review.as_mut().unwrap().selected = 2;
        h.key(KeyCode::Char('n'));
        h.key(KeyCode::Esc);
        // next time it's listed, struck through (skipped), not hidden
        ctrl(&mut h, 'o');
        let r = review(&h).clone();
        assert_eq!(r.items.len(), 3);
        assert_eq!(r.items[2].status, crate::review::Status::Skipped);
        assert_eq!(r.selected, 0, "starts at the first one still to do");
        // unskip offers it again, and forgets the skip
        h.app.review.as_mut().unwrap().selected = 2;
        h.key(KeyCode::Char('u'));
        assert_eq!(review(&h).items[2].status, crate::review::Status::Open);
        assert!(h.app.cal_memory.skipped.is_empty());

        // a skipped series: unskip brings the whole series back
        h.app.review.as_mut().unwrap().selected = 0;
        h.key(KeyCode::Char('n'));
        h.key(KeyCode::Char('y'));
        assert!(h.app.cal_memory.skip.contains_key("series:standup"));
        h.key(KeyCode::Esc);
        ctrl(&mut h, 'o');
        assert_eq!(review(&h).items[0].status, crate::review::Status::Skipped);
        h.app.review.as_mut().unwrap().selected = 0;
        h.key(KeyCode::Char('u'));
        assert!(!h.app.cal_memory.skip.contains_key("series:standup"));
        assert_eq!(review(&h).items[0].status, crate::review::Status::Open);
    }

    #[test]
    fn esc_stops_waiting_for_the_calendar() {
        let mut h = Harness::new();
        h.app.cal_enabled = true;
        h.app.on_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL));
        assert!(h.app.want_review.is_some() && h.app.busy.is_some());
        h.key(KeyCode::Esc);
        assert!(!h.app.quit && h.app.want_review.is_none() && h.app.busy.is_none());
        // a late answer doesn't open the review anymore
        let day = h.app.cal_outbox.pop().unwrap();
        h.app.on_calendar(calendar::Event::Events { day, result: Ok(calendar::demo_events(day)) });
        assert!(h.app.review.is_none());
    }

    #[test]
    fn calendar_off_and_no_booking_without_a_key() {
        let mut h = Harness::new();
        ctrl(&mut h, 'o');
        assert!(h.app.review.is_none());
        assert!(h.app.toast.as_ref().unwrap().text.contains("turned off"));
        h.app.cal_enabled = true;
        ctrl(&mut h, 'o');
        ctrl(&mut h, 'p'); // ignored while a review is open
        h.key(KeyCode::Esc);
        assert!(h.backend.posted.is_empty());
    }

    #[test]
    fn esc_closes_dropdown_first() {
        let mut h = Harness::new();
        h.typ("re");
        assert!(!h.app.dropdown().is_empty());
        h.key(KeyCode::Esc);
        assert!(h.app.dropdown().is_empty());
        assert_eq!(h.app.input.text(), "re");
        h.typ("n");
        assert!(!h.app.dropdown().is_empty(), "reopens when the token changes");
        h.key(KeyCode::Esc);
        h.key(KeyCode::Esc);
        assert!(h.app.input.is_empty());
    }

    #[test]
    fn tab_completes_recent_tags() {
        let mut h = Harness::new();
        h.typ("re");
        assert_eq!(h.app.ghost().as_deref(), Some("nsa"));
        h.key(KeyCode::Tab);
        assert_eq!(h.app.input.text(), "rensa ");
    }
}
