//! Outlook calendar (Microsoft Graph): meetings of a day, offered for booking.
//!
//! Login is OAuth in the browser with a public client registered in the Entra
//! tenant (Microsoft has no self-registration): authorization code + PKCE,
//! redirect `http://localhost/callback`, scope `Calendars.Read`. The session is
//! kept in `~/.config/timesheet-rs/outlook-oauth.json` (0600); the token is only
//! sent to `graph.microsoft.com`.
//!
//! Decisions about meetings (remembered projects, skipped series, events already
//! booked or skipped) live in `~/.config/timesheet-rs/calendar.json`.

use crate::oauth::{self, Fresh, Pending, Session};
use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

/// labdigital's Entra tenant and the `timesheet (terminal)` app registered in it
pub const DEFAULT_TENANT: &str = "43624807-9192-4a5b-bc2b-4fa819a44bd5";
pub const DEFAULT_CLIENT_ID: &str = "02a2a938-07db-4322-a635-e6f30894be2e";
const GRAPH: &str = "https://graph.microsoft.com/v1.0";
const SESSION_FILE: &str = "outlook-oauth.json";
const MEMORY_FILE: &str = "calendar.json";
const PROVIDER: oauth::Provider = oauth::Provider { name: "Microsoft", scope: Some("offline_access Calendars.Read"), resource: None };

// ------------------------------------------------------------------ events

#[derive(Debug, Clone, PartialEq)]
pub struct CalEvent {
    /// id of this occurrence
    pub id: String,
    pub subject: String,
    pub start: DateTime<Local>,
    pub end: DateTime<Local>,
    /// series id for an occurrence of a recurring meeting
    pub series: Option<String>,
    pub all_day: bool,
    pub cancelled: bool,
    /// the user declined the invitation
    pub declined: bool,
    /// shown as out of office (time off, not work)
    pub out_of_office: bool,
    /// marked private
    pub private: bool,
}

impl CalEvent {
    /// Worth offering for booking at all.
    pub fn bookable(&self) -> bool {
        !self.all_day && !self.cancelled && !self.declined && !self.out_of_office && !self.private && self.end > self.start
    }

    /// Length in hours, within `day`, in whole minutes.
    pub fn hours_on(&self, day: NaiveDate) -> f64 {
        let day_start = local_midnight(day);
        let day_end = local_midnight(day + chrono::Duration::days(1));
        let (s, e) = (self.start.max(day_start), self.end.min(day_end));
        if e <= s { 0.0 } else { (e - s).num_minutes() as f64 / 60.0 }
    }

    /// What a remembered choice or a skipped series is stored under: the series
    /// for a recurring meeting, else the subject.
    pub fn key(&self) -> String {
        match &self.series {
            Some(s) => format!("series:{s}"),
            None => subject_key(&self.subject),
        }
    }
}

pub fn subject_key(subject: &str) -> String {
    format!("subject:{}", subject.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase())
}

fn local_midnight(day: NaiveDate) -> DateTime<Local> {
    let naive = day.and_hms_opt(0, 0, 0).unwrap();
    Local.from_local_datetime(&naive).earliest().unwrap_or_else(|| Local.from_utc_datetime(&naive))
}

/// Graph `dateTimeTimeZone` (asked for in UTC) -> local time.
fn graph_time(v: &Value) -> Option<DateTime<Local>> {
    let s = v.get("dateTime")?.as_str()?;
    let naive = NaiveDateTime::parse_from_str(s.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?;
    Some(Utc.from_utc_datetime(&naive).with_timezone(&Local))
}

/// Events of a `calendarView` page.
pub fn parse_events(v: &Value) -> Vec<CalEvent> {
    v.get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| {
            let s = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
            Some(CalEvent {
                id: s("id"),
                subject: crate::jira::clean_title(&s("subject")),
                start: graph_time(e.get("start")?)?,
                end: graph_time(e.get("end")?)?,
                series: e.get("seriesMasterId").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from),
                all_day: e.get("isAllDay").and_then(Value::as_bool).unwrap_or(false),
                cancelled: e.get("isCancelled").and_then(Value::as_bool).unwrap_or(false),
                declined: e["responseStatus"]["response"].as_str() == Some("declined"),
                out_of_office: e["showAs"].as_str() == Some("oof"),
                private: matches!(e["sensitivity"].as_str(), Some("private" | "confidential")),
            })
        })
        .collect()
}

/// A known tag in a meeting subject (`ACME sync`, `[rensa] planning`, `ABC-12 refinement`):
/// the tag and, for a ticket, its key.
pub fn tag_in_subject(subject: &str, known: &HashSet<String>) -> Option<(String, Option<String>)> {
    subject
        .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'))
        .filter(|w| w.len() >= 2)
        .find_map(|w| {
            let w = w.trim_matches('-').to_uppercase();
            if known.contains(&w) {
                return Some((w, None));
            }
            let (prefix, key) = crate::jira::split_ticket(&w)?;
            known.contains(&prefix).then_some((prefix, Some(key)))
        })
}

/// Made-up meetings for `--demo` (and tests), the same every day.
pub fn demo_events(day: NaiveDate) -> Vec<CalEvent> {
    let at = |h: u32, m: u32| Local.from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).earliest().unwrap();
    let ev = |id: &str, subject: &str, s: (u32, u32), e: (u32, u32), series: Option<&str>| CalEvent {
        id: format!("{id}-{day}"),
        subject: subject.into(),
        start: at(s.0, s.1),
        end: at(e.0, e.1),
        series: series.map(String::from),
        all_day: false,
        cancelled: false,
        declined: false,
        out_of_office: false,
        private: false,
    };
    vec![
        ev("standup", "Acme standup", (9, 30), (9, 45), Some("standup")),
        ev("sync", "Weekly team sync", (11, 0), (12, 0), Some("sync")),
        ev("review", "Design review checkout", (14, 0), (15, 30), None),
    ]
}

// ------------------------------------------------------------------ memory

/// Decisions about meetings, kept between runs.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Memory {
    /// event key ([`CalEvent::key`]) -> tag to book it on
    #[serde(default)]
    pub remember: BTreeMap<String, String>,
    /// series never to offer again -> its subject (to recognise it when undoing)
    #[serde(default)]
    pub skip: BTreeMap<String, String>,
    /// occurrences already booked -> their day (before 1.1 also the skipped ones)
    #[serde(default)]
    pub done: BTreeMap<String, NaiveDate>,
    /// occurrences skipped -> their day (shown struck through, can be unskipped)
    #[serde(default)]
    pub skipped: BTreeMap<String, NaiveDate>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Memory {
    pub fn path() -> PathBuf {
        Session::path_named(MEMORY_FILE)
    }

    pub fn load(path: Option<PathBuf>) -> Memory {
        let mut m: Memory = path
            .as_deref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        m.path = path;
        // occurrences can't be booked more than 60 days back: forget older ones
        let cutoff = Local::now().date_naive() - chrono::Duration::days(crate::app::MAX_DAYS_BACK + 30);
        m.done.retain(|_, d| *d >= cutoff);
        m.skipped.retain(|_, d| *d >= cutoff);
        m
    }

    /// Stop persisting (dry-run).
    pub fn detach(&mut self) {
        self.path = None;
    }

    pub fn save(&self) -> Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        save_private(path, &serde_json::to_string_pretty(self)?)
    }

    /// Already booked: not offered again.
    pub fn booked(&self, e: &CalEvent) -> bool {
        self.done.contains_key(&e.id)
    }

    /// Skipped, itself or as part of a skipped series: shown struck through.
    pub fn is_skipped(&self, e: &CalEvent) -> bool {
        self.skipped.contains_key(&e.id) || e.series.as_ref().is_some_and(|_| self.skip.contains_key(&e.key()))
    }
}

fn save_private(path: &Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

// ------------------------------------------------------------------ client

pub enum FetchError {
    NeedsLogin,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for FetchError {
    fn from(e: anyhow::Error) -> Self {
        FetchError::Other(e)
    }
}

pub struct Outlook {
    http: Client,
    tenant: String,
    client_id: String,
    session: Session,
    path: PathBuf,
}

impl Outlook {
    pub fn new(tenant: &str, client_id: &str) -> Result<Self> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::blocking::Client::builder()
            .user_agent(concat!("timesheet-rs/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(20))
            .build()?;
        let path = Session::path_named(SESSION_FILE);
        let issuer = issuer(tenant);
        let session = Session::load(&path, &issuer)
            .filter(|s| s.client_id == client_id)
            .unwrap_or(Session { origin: issuer, ..Default::default() });
        Ok(Outlook { http, tenant: tenant.into(), client_id: client_id.into(), session, path })
    }

    pub fn start_login(&self) -> Result<Pending> {
        let base = format!("https://login.microsoftonline.com/{}/oauth2/v2.0", self.tenant);
        let (authorize, token) = (format!("{base}/authorize"), format!("{base}/token"));
        let issuer = issuer(&self.tenant);
        oauth::start_login_registered(
            &self.http,
            oauth::Registered { issuer: &issuer, authorization_endpoint: &authorize, token_endpoint: &token, client_id: &self.client_id },
            PROVIDER,
        )
    }

    pub fn finish_login(&mut self, s: Session) -> Result<()> {
        s.save(&self.path)?;
        self.session = s;
        Ok(())
    }

    fn token(&mut self) -> Result<String, FetchError> {
        if self.session.client_id.is_empty() {
            return Err(FetchError::NeedsLogin);
        }
        match self.session.ensure_fresh(&self.http, &self.path)? {
            Fresh::Ready => Ok(self.session.access_token.clone()),
            Fresh::NeedsLogin => Err(FetchError::NeedsLogin),
        }
    }

    /// Meetings overlapping `day` (local time).
    pub fn events(&mut self, day: NaiveDate) -> Result<Vec<CalEvent>, FetchError> {
        let token = self.token()?;
        let iso = |t: DateTime<Local>| t.with_timezone(&Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string();
        let mut url = url::Url::parse(&format!("{GRAPH}/me/calendarView")).map_err(|e| anyhow!(e))?;
        url.query_pairs_mut()
            .append_pair("startDateTime", &iso(local_midnight(day)))
            .append_pair("endDateTime", &iso(local_midnight(day + chrono::Duration::days(1))))
            .append_pair("$select", "id,subject,start,end,isAllDay,isCancelled,seriesMasterId,responseStatus,showAs,sensitivity")
            .append_pair("$orderby", "start/dateTime")
            .append_pair("$top", "100");
        let mut next = Some(url.to_string());
        let mut out = Vec::new();
        let mut pages = 0;
        while let Some(u) = next.take() {
            // only ever send the token to Graph (nextLink comes from Graph's answer)
            if !u.starts_with(GRAPH) {
                return Err(anyhow!("unexpected calendar link").into());
            }
            let resp = self
                .http
                .get(&u)
                .bearer_auth(&token)
                .header("Prefer", "outlook.timezone=\"UTC\"")
                .send()
                .context("cannot reach Microsoft Graph")?;
            let status = resp.status();
            if status == reqwest::StatusCode::UNAUTHORIZED {
                self.session.expires_at = 0;
                return Err(FetchError::NeedsLogin);
            }
            let v: Value = resp.json().unwrap_or_default();
            if !status.is_success() {
                let msg = v["error"]["message"].as_str().unwrap_or("unknown error");
                return Err(anyhow!("Outlook answered HTTP {status}: {msg}").into());
            }
            out.extend(parse_events(&v));
            pages += 1;
            next = v.get("@odata.nextLink").and_then(Value::as_str).map(String::from).filter(|_| pages < 10);
        }
        Ok(out)
    }
}

fn issuer(tenant: &str) -> String {
    format!("https://login.microsoftonline.com/{tenant}/v2.0")
}

// ------------------------------------------------------------------ thread

#[derive(Debug)]
pub enum Event {
    Events { day: NaiveDate, result: Result<Vec<CalEvent>, String> },
    /// a browser login started (its page, to open again or copy)
    LoginStarted { url: String },
    LoginDone(Result<(), String>),
}

/// Fetch the meetings of days sent to the returned channel.
pub fn spawn(mut client: Outlook) -> (Sender<NaiveDate>, Receiver<Event>) {
    let (day_tx, day_rx) = channel::<NaiveDate>();
    let (ev_tx, ev_rx) = channel::<Event>();
    std::thread::spawn(move || {
        let mut pending: Option<Pending> = None;
        // days asked for while logging in: fetched once the login is done
        let mut waiting: Vec<NaiveDate> = Vec::new();
        loop {
            let day = match day_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(d) => Some(d),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if let Some(outcome) = pending.as_ref().and_then(Pending::poll) {
                pending = None;
                let r = outcome.and_then(|s| client.finish_login(s)).map_err(|e| format!("{e:#}"));
                let ok = r.is_ok();
                if ev_tx.send(Event::LoginDone(r)).is_err() {
                    return;
                }
                for d in std::mem::take(&mut waiting) {
                    let result = if ok {
                        client.events(d).map_err(|e| match e {
                            FetchError::NeedsLogin => "not logged in to Outlook".to_string(),
                            FetchError::Other(e) => format!("{e:#}"),
                        })
                    } else {
                        Err("not logged in to Outlook".into())
                    };
                    let _ = ev_tx.send(Event::Events { day: d, result });
                }
            }
            let Some(day) = day else { continue };
            if pending.is_some() {
                waiting.push(day);
                continue;
            }
            match client.events(day) {
                Ok(evs) => {
                    let _ = ev_tx.send(Event::Events { day, result: Ok(evs) });
                }
                Err(FetchError::NeedsLogin) => match client.start_login() {
                    Ok(p) => {
                        let url = p.url.clone();
                        pending = Some(p);
                        waiting.push(day);
                        let _ = ev_tx.send(Event::LoginStarted { url });
                    }
                    Err(e) => {
                        let _ = ev_tx.send(Event::Events { day, result: Err(format!("Outlook login: {e:#}")) });
                    }
                },
                Err(FetchError::Other(e)) => {
                    let _ = ev_tx.send(Event::Events { day, result: Err(format!("{e:#}")) });
                }
            }
        }
    });
    (day_tx, ev_rx)
}

/// `timesheet --outlook-login`: log in from the shell, printing the link.
pub fn login_interactive(tenant: &str, client_id: &str) -> Result<()> {
    let mut client = Outlook::new(tenant, client_id)?;
    let pending = client.start_login()?;
    eprintln!("Log in to Microsoft in your browser. If it didn't open, visit:\n  {}\n", pending.url);
    let s = pending.wait()?;
    client.finish_login(s)?;
    eprintln!("logged in to Outlook");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn local(day: NaiveDate, h: u32, m: u32) -> DateTime<Local> {
        Local.from_local_datetime(&day.and_hms_opt(h, m, 0).unwrap()).unwrap()
    }

    #[test]
    fn parses_graph_events() {
        let start = local(NaiveDate::from_ymd_opt(2026, 11, 26).unwrap(), 9, 30);
        let end = start + chrono::Duration::minutes(45);
        let utc = |t: DateTime<Local>| t.with_timezone(&Utc).format("%Y-%m-%dT%H:%M:%S.0000000").to_string();
        let v = json!({"value": [
            {"id": "a", "subject": "Weekly\nsync", "start": {"dateTime": utc(start), "timeZone": "UTC"},
             "end": {"dateTime": utc(end), "timeZone": "UTC"}, "isAllDay": false, "isCancelled": false,
             "seriesMasterId": "S1", "responseStatus": {"response": "accepted"}},
            {"id": "b", "subject": "Holiday", "start": {"dateTime": utc(start), "timeZone": "UTC"},
             "end": {"dateTime": utc(end), "timeZone": "UTC"}, "isAllDay": true, "responseStatus": {"response": "none"}},
            {"id": "c", "subject": "Declined", "start": {"dateTime": utc(start), "timeZone": "UTC"},
             "end": {"dateTime": utc(end), "timeZone": "UTC"}, "responseStatus": {"response": "declined"}},
            {"id": "d", "subject": "Dentist", "start": {"dateTime": utc(start), "timeZone": "UTC"},
             "end": {"dateTime": utc(end), "timeZone": "UTC"}, "showAs": "oof"},
            {"id": "e", "subject": "Private", "start": {"dateTime": utc(start), "timeZone": "UTC"},
             "end": {"dateTime": utc(end), "timeZone": "UTC"}, "sensitivity": "private"},
        ]});
        let evs = parse_events(&v);
        assert_eq!(evs.len(), 5);
        assert!(evs[3].out_of_office && !evs[3].bookable(), "out of office");
        assert!(evs[4].private && !evs[4].bookable(), "private");
        assert_eq!((evs[0].subject.as_str(), evs[0].start, evs[0].end), ("Weekly sync", start, end));
        assert_eq!(evs[0].key(), "series:S1");
        assert!(evs[0].bookable());
        assert_eq!(evs[0].hours_on(start.date_naive()), 0.75);
        assert!(!evs[1].bookable() && !evs[2].bookable());
    }

    #[test]
    fn hours_are_clipped_to_the_day() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let e = CalEvent {
            id: "x".into(),
            subject: "late".into(),
            start: local(day, 23, 0),
            end: local(day + chrono::Duration::days(1), 1, 0),
            series: None,
            all_day: false,
            cancelled: false,
            declined: false,
            out_of_office: false,
            private: false,
        };
        assert_eq!(e.hours_on(day), 1.0);
        assert_eq!(e.key(), "subject:late");
    }

    #[test]
    fn finds_known_tags_in_subjects() {
        let known: HashSet<String> = ["ACME", "RENSA"].iter().map(|s| s.to_string()).collect();
        assert_eq!(tag_in_subject("Acme weekly", &known), Some(("ACME".into(), None)));
        assert_eq!(tag_in_subject("[rensa] planning", &known), Some(("RENSA".into(), None)));
        assert_eq!(tag_in_subject("Refine ACME-12 and more", &known), Some(("ACME".into(), Some("ACME-12".into()))));
        assert_eq!(tag_in_subject("Lunch", &known), None);
    }

    #[test]
    fn memory_roundtrip_and_handled() {
        let dir = std::env::temp_dir().join(format!("timesheet-cal-{}", std::process::id()));
        let path = dir.join("calendar.json");
        let mut m = Memory::load(Some(path.clone()));
        m.remember.insert("series:S1".into(), "ACME".into());
        m.skip.insert("series:S2".into(), "Coffee".into());
        m.done.insert("occ1".into(), Local::now().date_naive());
        m.done.insert("ancient".into(), NaiveDate::from_ymd_opt(2000, 1, 1).unwrap());
        m.save().unwrap();
        let back = Memory::load(Some(path.clone()));
        assert_eq!(back.remember, m.remember);
        assert!(back.done.contains_key("occ1") && !back.done.contains_key("ancient"));
        let ev = |id: &str, series: Option<&str>| CalEvent {
            id: id.into(),
            subject: "s".into(),
            start: Local::now(),
            end: Local::now(),
            series: series.map(String::from),
            all_day: false,
            cancelled: false,
            declined: false,
            out_of_office: false,
            private: false,
        };
        assert!(back.booked(&ev("occ1", None)));
        assert!(!back.booked(&ev("other", Some("S2"))) && back.is_skipped(&ev("other", Some("S2"))));
        assert!(!back.is_skipped(&ev("other", Some("S1"))));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
