//! Simplicate API: lenient models, a `Backend` trait, the HTTP client and an
//! in-memory fake used for tests and `--demo`.

use crate::config::Config;
use anyhow::{Result, anyhow};
use chrono::NaiveDate;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

// ---------------------------------------------------------------- models

fn lenient_f64<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::String(s) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    })
}

fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s,
        Value::Null => String::new(),
        v => v.to_string(),
    })
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Named {
    #[serde(default, deserialize_with = "lenient_string")]
    pub id: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Employee {
    pub id: String,
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Project {
    pub id: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub name: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub project_number: String,
    #[serde(default)]
    pub end_date: Option<String>,
    #[serde(default)]
    pub organization: Option<Named>,
}

impl Project {
    pub fn org(&self) -> &str {
        self.organization.as_ref().map(|o| o.name.as_str()).unwrap_or("")
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct HourType {
    pub id: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub label: String,
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct ServiceHourType {
    pub hourstype: HourType,
    #[serde(default)]
    pub billable: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Service {
    pub id: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub name: String,
    #[serde(default)]
    pub write_hours_end_date: Option<String>,
    #[serde(default)]
    pub hour_types: Vec<ServiceHourType>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
pub struct Hour {
    pub id: String,
    #[serde(default, deserialize_with = "lenient_string")]
    pub note: String,
    #[serde(default, deserialize_with = "lenient_f64")]
    pub hours: f64,
    #[serde(default, deserialize_with = "lenient_string")]
    pub start_date: String,
    /// `YYYY-MM-DD HH:MM:SS`, the start plus the duration
    #[serde(default, deserialize_with = "lenient_string")]
    pub end_date: String,
    #[serde(default)]
    pub project: Option<Named>,
    #[serde(default)]
    pub projectservice: Option<Named>,
    #[serde(default, rename = "type")]
    pub hourtype: Option<HourType>,
    #[serde(default)]
    pub billable: Option<bool>,
    #[serde(default)]
    pub locked: Option<bool>,
    #[serde(default)]
    pub leave_id: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
}

impl Hour {
    pub fn date(&self) -> Option<NaiveDate> {
        NaiveDate::parse_from_str(self.start_date.get(..10)?, "%Y-%m-%d").ok()
    }

    /// When the entry starts (`00:00` for entries booked without a time).
    pub fn start(&self) -> Option<chrono::NaiveDateTime> {
        chrono::NaiveDateTime::parse_from_str(self.start_date.get(..19)?, "%Y-%m-%d %H:%M:%S").ok()
    }

    /// When the entry ends (entries booked without a time end early in the morning).
    pub fn end(&self) -> Option<chrono::NaiveDateTime> {
        chrono::NaiveDateTime::parse_from_str(self.end_date.get(..19)?, "%Y-%m-%d %H:%M:%S").ok()
    }

    /// Leave, holidays, scheduled rows: not regular work.
    pub fn is_leave(&self) -> bool {
        self.leave_id.as_deref().is_some_and(|s| !s.is_empty())
            || self.hourtype.as_ref().and_then(|t| t.kind.as_deref()).is_some_and(|k| k != "normal")
            || self.source.as_deref() == Some("schedule")
    }

    /// Whether we allow deleting / editing this row.
    pub fn editable(&self) -> bool {
        !self.is_leave() && !self.locked.unwrap_or(false)
    }

    /// `[TAG] summary` -> (TAG, summary)
    pub fn tag_and_summary(&self) -> Option<(String, String)> {
        split_note(&self.note)
    }

    pub fn project_name(&self) -> &str {
        self.project.as_ref().map(|p| p.name.as_str()).unwrap_or("")
    }
    pub fn service_name(&self) -> &str {
        self.projectservice.as_ref().map(|p| p.name.as_str()).unwrap_or("")
    }
    pub fn type_label(&self) -> &str {
        self.hourtype.as_ref().map(|p| p.label.as_str()).unwrap_or("")
    }
}

pub fn split_note(note: &str) -> Option<(String, String)> {
    let rest = note.trim_start().strip_prefix('[')?;
    let (tag, summary) = rest.split_once(']')?;
    let tag = tag.trim();
    if tag.is_empty() || tag.contains(char::is_whitespace) {
        return None;
    }
    Some((tag.to_uppercase(), summary.trim().to_string()))
}

/// An assignment planned for the user on one day (Simplicate's capacity planner).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Planned {
    /// assignment id
    pub id: String,
    pub name: String,
    pub project_id: String,
    pub service_id: Option<String>,
    pub service_name: String,
    pub hourtype_id: Option<String>,
    pub hourtype_name: String,
    /// hours planned on that day
    pub hours: f64,
}

/// Rows of a v3 `planning.assignment.list` answer (grouped by day) planned in
/// `[from, to)` for `employee_id` (checked here too, not only by the server's
/// filter), with their hours in that range.
pub fn parse_planning(v: &Value, from: NaiveDate, to: NaiveDate, employee_id: &str) -> Vec<Planned> {
    let in_range = |p: &Value| {
        p.get("start")
            .and_then(Value::as_str)
            .and_then(|s| NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok())
            .is_some_and(|d| d >= from && d < to)
    };
    let s = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let data = v.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
    data.iter()
        .filter(|a| a.get("isPlanned").and_then(Value::as_bool) != Some(false))
        .filter(|a| {
            a.get("employees").and_then(Value::as_array).is_some_and(|es| es.iter().any(|e| e["id"].as_str() == Some(employee_id)))
        })
        .filter_map(|a| {
            let hours: f64 = a
                .get("spread")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| in_range(p))
                .filter_map(|p| p.get("hours").and_then(Value::as_f64))
                .sum();
            let project_id = s(&a["projectId"]);
            (hours > 0.0 && !project_id.is_empty()).then(|| Planned {
                id: s(&a["id"]),
                name: s(&a["name"]),
                project_id,
                service_id: a["service"]["id"].as_str().map(String::from),
                service_name: s(&a["service"]["name"]),
                hourtype_id: a["hourType"]["id"].as_str().map(String::from),
                hourtype_name: s(&a["hourType"]["name"]),
                hours: (hours * 100.0).round() / 100.0,
            })
        })
        .collect()
}

/// A Simplicate person's name: `full_name`, else first name, prefix and family name.
pub fn person_name(p: &Value) -> Option<String> {
    let field = |k: &str| p[k].as_str().map(str::trim).filter(|s| !s.is_empty());
    if let Some(full) = field("full_name") {
        return Some(full.to_string());
    }
    let parts: Vec<&str> = ["first_name", "family_name_prefix", "family_name"].iter().filter_map(|k| field(k)).collect();
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The POST body: like the python implementation's, but with the time the entry starts
/// (`start_date` is `YYYY-MM-DD HH:MM:SS`; Simplicate adds the hours to get the end).
#[allow(clippy::too_many_arguments)]
pub fn hours_payload(
    employee_id: &str,
    project_id: &str,
    service_id: &str,
    type_id: &str,
    note: &str,
    start: chrono::NaiveDateTime,
    hours: f64,
) -> Value {
    json!({
        "employee_id": employee_id,
        "project_id": project_id,
        "projectservice_id": service_id,
        "type_id": type_id,
        "note": note,
        "source": "timesheet",
        "start_date": start.format("%Y-%m-%d %H:%M:%S").to_string(),
        "hours": (hours * 100.0).round() / 100.0,
        "is_time_defined": true,
    })
}

/// An API key Simplicate can't name the employee of (it lacks "MCP usage").
#[derive(Debug)]
pub struct KeyCannotIdentify;

impl std::fmt::Display for KeyCannotIdentify {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", crate::t!("setup.key_needs_mcp"))
    }
}

impl std::error::Error for KeyCannotIdentify {}

// ---------------------------------------------------------------- backend

pub type Query = Vec<(String, String)>;

pub trait Backend: Send {
    /// The employee behind the credentials.
    fn current_employee(&mut self) -> Result<Employee>;
    fn projects(&mut self, query: &Query) -> Result<Vec<Project>>;
    fn services(&mut self, query: &Query) -> Result<Vec<Service>>;
    fn hours(&mut self, employee_id: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<Hour>>;
    fn post_hours(&mut self, body: &Value) -> Result<Value>;
    fn delete_hours(&mut self, id: &str) -> Result<()>;
    /// What's planned for the employee in `[from, to)`, hours summed over the range.
    fn planning(&mut self, employee_id: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<Planned>>;
}

/// `https://x.simplicate.nl/api/v2` -> `https://x.simplicate.app/api/v3`
pub fn v3_base(v2_url: &str) -> Result<String> {
    let origin = crate::oauth::origin(v2_url)?;
    let origin = match origin.strip_suffix(".simplicate.nl") {
        Some(name) => format!("{name}.simplicate.app"),
        None => origin,
    };
    Ok(format!("{origin}/api/v3"))
}

/// HTTP client for Simplicate (Simplicate answers 403 without a User-Agent).
pub fn http_client() -> Result<reqwest::blocking::Client> {
    // TLS crypto: ring (already installed on a second call, which is fine)
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(reqwest::blocking::Client::builder()
        .user_agent(concat!("timesheet-rs/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .build()?)
}

pub struct HttpBackend {
    cfg: Config,
    http: reqwest::blocking::Client,
    dry_run: bool,
    /// browser-login session (`auth=oauth`), else key/secret headers
    session: Option<std::cell::RefCell<crate::oauth::Session>>,
    session_path: std::path::PathBuf,
}

const PAGE: usize = 100;

impl HttpBackend {
    pub fn new(cfg: Config, dry_run: bool) -> Result<Self> {
        let http = http_client()?;
        let session_path = crate::oauth::Session::path();
        let session = if cfg.oauth {
            let origin = crate::oauth::origin(&cfg.url)?;
            let s = crate::oauth::Session::load(&session_path, &origin)
                .unwrap_or(crate::oauth::Session { origin, ..Default::default() });
            Some(std::cell::RefCell::new(s))
        } else {
            None
        };
        Ok(Self { cfg, http, dry_run, session, session_path })
    }

    /// With `auth=oauth`: make sure there's a usable access token, logging in
    /// through the browser when needed (blocks until done). Call this before
    /// the TUI starts; `notice` gets the login URL to show in case the browser
    /// doesn't open.
    pub fn authenticate(&self, notice: &dyn Fn(&str)) -> Result<()> {
        if !self.needs_login()? {
            return Ok(());
        }
        let pending = self.start_login()?;
        notice(&pending.url);
        self.finish_login(pending.wait()?)
    }

    /// Who Simplicate says is behind the credentials, asked through its MCP
    /// server (the REST API has no "who am I"); never from `user=`.
    pub fn whoami(&self) -> Result<Employee, crate::mcp::CallError> {
        let bearer = match &self.session {
            Some(_) => self.token()?,
            None => format!("{}:{}", self.cfg.key, self.cfg.secret),
        };
        let url = crate::mcp::simplicate_url(&self.cfg.url)?;
        let (id, name) = crate::mcp::identify_employee(&self.http, &url, &bearer)?;
        // the person's full name: the employee's `name` (and so the MCP answer) can
        // lack the family-name prefix ("Wouter Kamp" for "Wouter van de Kamp")
        let name = self.full_name(&id).ok().flatten().or(name).unwrap_or_default();
        Ok(Employee { id, name })
    }

    /// The full name of the person behind an employee (with "van", "de", …).
    fn full_name(&self, employee_id: &str) -> Result<Option<String>> {
        let e = self.send(reqwest::Method::GET, &format!("/hrm/employee/{employee_id}"), &|rb| rb)?;
        let from_employee = e["data"]["name"].as_str().filter(|n| !n.trim().is_empty()).map(String::from);
        let Some(person) = e["data"]["person_id"].as_str().filter(|p| !p.is_empty()) else { return Ok(from_employee) };
        let p = self.send(reqwest::Method::GET, &format!("/crm/person/{person}"), &|rb| rb)?;
        Ok(person_name(&p["data"]).or(from_employee))
    }

    /// With `auth=oauth`: no usable login (after trying a refresh).
    pub fn needs_login(&self) -> Result<bool> {
        let Some(cell) = &self.session else { return Ok(false) };
        let mut s = cell.borrow_mut();
        Ok(s.ensure_fresh(&self.http, &self.session_path)? != crate::oauth::Fresh::Ready)
    }

    /// Start the browser login (doesn't wait for it).
    pub fn start_login(&self) -> Result<crate::oauth::Pending> {
        let Some(cell) = &self.session else { return Err(anyhow!("this config doesn't use the browser login")) };
        let s = cell.borrow();
        crate::oauth::start_login(&self.http, &s.origin.clone(), Some(&s), crate::oauth::SIMPLICATE)
    }

    /// Keep the login a browser login produced.
    pub fn finish_login(&self, session: crate::oauth::Session) -> Result<()> {
        let Some(cell) = &self.session else { return Ok(()) };
        let mut s = cell.borrow_mut();
        *s = session;
        s.save(&self.session_path)
    }

    /// Usable token without user interaction (refresh only). A browser login
    /// never starts from here: it would block the worker without the user
    /// knowing why.
    fn token(&self) -> Result<String> {
        let Some(cell) = &self.session else { return Ok(String::new()) };
        let mut s = cell.borrow_mut();
        match s.ensure_fresh(&self.http, &self.session_path)? {
            crate::oauth::Fresh::Ready => Ok(s.access_token.clone()),
            crate::oauth::Fresh::NeedsLogin => Err(anyhow!("your Simplicate login has expired — restart timesheet to log in again")),
        }
    }

    /// Send a request with credentials; with OAuth, a rejected token is
    /// refreshed (or logged in again) and the request retried once.
    fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        build: &dyn Fn(reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder,
    ) -> Result<Value> {
        self.send_url(method, &format!("{}{}", self.cfg.url, path), false, build)
    }

    /// [`HttpBackend::send`] to a full url; `v3`: API v3 wants key/secret as a bearer token.
    fn send_url(
        &self,
        method: reqwest::Method,
        url: &str,
        v3: bool,
        build: &dyn Fn(reqwest::blocking::RequestBuilder) -> reqwest::blocking::RequestBuilder,
    ) -> Result<Value> {
        for attempt in 0.. {
            let rb = build(self.http.request(method.clone(), url));
            let rb = match &self.session {
                None if v3 => rb.bearer_auth(format!("{}:{}", self.cfg.key, self.cfg.secret)),
                None => rb.header("Authentication-Key", &self.cfg.key).header("Authentication-Secret", &self.cfg.secret),
                Some(_) => rb.bearer_auth(self.token()?),
            };
            let resp = rb.send()?;
            if resp.status() == reqwest::StatusCode::UNAUTHORIZED
                && attempt == 0
                && let Some(cell) = &self.session
            {
                cell.borrow_mut().expires_at = 0;
                continue;
            }
            return Self::check(resp);
        }
        unreachable!()
    }

    fn check(resp: reqwest::blocking::Response) -> Result<Value> {
        let status = resp.status();
        let text = resp.text()?;
        if !status.is_success() {
            let msg = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|v| {
                    v.get("errors")
                        .or_else(|| v.get("message"))
                        .or_else(|| v.get("detail"))
                        .map(|e| e.to_string())
                })
                .unwrap_or_else(|| text.chars().take(200).collect());
            return Err(anyhow!("HTTP {status}: {msg}"));
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }

    /// Paged GET returning all rows of `data`.
    fn get_all<T: serde::de::DeserializeOwned>(&self, path: &str, query: &Query) -> Result<Vec<T>> {
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let mut q = query.clone();
            q.push(("limit".into(), PAGE.to_string()));
            q.push(("offset".into(), offset.to_string()));
            let body = self.send(reqwest::Method::GET, path, &|rb| rb.query(&q))?;
            let rows = body.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default();
            let n = rows.len();
            offset += n;
            for row in rows {
                // skip rows we cannot understand instead of failing the whole list
                if let Ok(v) = serde_json::from_value(row) {
                    out.push(v);
                }
            }
            if n < PAGE {
                return Ok(out);
            }
        }
    }
}

fn q(pairs: &[(&str, &str)]) -> Query {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

impl Backend for HttpBackend {
    fn current_employee(&mut self) -> Result<Employee> {
        match self.whoami() {
            Ok(e) => Ok(e),
            // an older config may still name the user (`user=`, from the python tool)
            Err(e) if !self.cfg.user.is_empty() => {
                let rows: Vec<Employee> = self.get_all("/hrm/employee", &q(&[("q[name]", &self.cfg.user)]))?;
                rows.into_iter().next().ok_or_else(|| anyhow!("no Simplicate employee named `{}` ({e})", self.cfg.user))
            }
            Err(crate::mcp::CallError::Unauthorized) if self.session.is_none() => Err(KeyCannotIdentify.into()),
            Err(e) => Err(anyhow!("Simplicate didn't say who you are: {e}")),
        }
    }

    fn projects(&mut self, query: &Query) -> Result<Vec<Project>> {
        self.get_all("/projects/project", query)
    }

    fn services(&mut self, query: &Query) -> Result<Vec<Service>> {
        self.get_all("/projects/service", query)
    }

    fn hours(&mut self, employee_id: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<Hour>> {
        let from = format!("{} 00:00:00", from.format("%Y-%m-%d"));
        let to = format!("{} 23:59:59", to.format("%Y-%m-%d"));
        self.get_all(
            "/hours/hours",
            &q(&[
                ("q[employee.id]", employee_id),
                ("q[start_date][ge]", &from),
                ("q[start_date][le]", &to),
                ("sort", "-start_date"),
            ]),
        )
    }

    fn post_hours(&mut self, body: &Value) -> Result<Value> {
        if self.dry_run {
            return Ok(json!({"id": "hours:dry-run"}));
        }
        let v = self.send(reqwest::Method::POST, "/hours/hours", &|rb| rb.json(body))?;
        Ok(v.get("data").cloned().unwrap_or(v))
    }

    fn delete_hours(&mut self, id: &str) -> Result<()> {
        if self.dry_run {
            return Ok(());
        }
        self.send(reqwest::Method::DELETE, &format!("/hours/hours/{id}"), &|rb| rb)?;
        Ok(())
    }

    fn planning(&mut self, employee_id: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<Planned>> {
        const PER_PAGE: usize = 30;
        let url = format!("{}/planning.assignment.list", v3_base(&self.cfg.url)?);
        let (start, end) = (from.format("%Y-%m-%d").to_string(), to.format("%Y-%m-%d").to_string());
        let mut out = Vec::new();
        for page in 1.. {
            let query = q(&[
                ("start", &start),
                ("end", &end),
                ("groupBy", "day"),
                ("employees[]", employee_id),
                ("page", &page.to_string()),
                ("itemsPerPage", &PER_PAGE.to_string()),
            ]);
            let body = self.send_url(reqwest::Method::GET, &url, true, &|rb| rb.query(&query))?;
            let n = body.get("data").and_then(Value::as_array).map_or(0, Vec::len);
            out.extend(parse_planning(&body, from, to, employee_id));
            if n < PER_PAGE || page >= 20 {
                break;
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------- fake

/// In-memory backend for tests and `--demo`.
#[derive(Default)]
pub struct FakeBackend {
    pub planned: Vec<Planned>,
    pub projects: Vec<Project>,
    pub services: Vec<(String, Service)>, // (project_id, service)
    pub hours: Vec<Hour>,
    pub posted: Vec<Value>,
    pub deleted: Vec<String>,
    pub delay: Option<Duration>,
}

fn wildcard_match(pattern: &str, value: &str) -> bool {
    let (p, v) = (pattern.to_lowercase(), value.to_lowercase());
    match p.strip_suffix('*') {
        Some(prefix) => v.starts_with(prefix),
        None => v == p,
    }
}

impl FakeBackend {
    fn nap(&self) {
        if let Some(d) = self.delay {
            std::thread::sleep(d);
        }
    }

    pub fn demo() -> Self {
        let org = |n: &str| Some(Named { id: format!("organization:{n}"), name: n.into() });
        let p = |id: &str, num: &str, name: &str, o: &str| Project {
            id: format!("project:{id}"),
            name: name.into(),
            project_number: num.into(),
            end_date: None,
            organization: org(o),
        };
        let ht = |id: &str, label: &str, billable: bool| ServiceHourType {
            hourstype: HourType { id: format!("hourstype:{id}"), label: label.into(), kind: Some("normal".into()), color: None },
            billable: Some(billable),
        };
        let s = |id: &str, name: &str, types: Vec<ServiceHourType>| Service {
            id: format!("service:{id}"),
            name: name.into(),
            write_hours_end_date: None,
            hour_types: types,
        };
        let projects = vec![
            p("tech", "103-265", "Tech meeting", "Lab Digital B.V."),
            p("rensa", "353-003", "Rensa - Development Fase", "Rensa"),
            p("acme1", "400-001", "Acme - Webshop", "Acme"),
            p("acme2", "400-002", "Acme - Operate & Optimise", "Acme"),
            p("intern", "103-123", "Internal", "Lab Digital B.V."),
        ];
        let services = vec![
            ("project:tech".into(), s("tech", "Tech meeting", vec![ht("be", "Backend developer", false), ht("fe", "Frontend developer", false)])),
            ("project:rensa".into(), s("rensa-dev", "Development", vec![ht("be", "Backend developer", true), ht("fe", "Frontend developer", true)])),
            ("project:rensa".into(), s("rensa-ops", "Hosting & support", vec![ht("be", "Backend developer", true)])),
            ("project:acme1".into(), s("acme-build", "Build", vec![ht("be", "Backend developer", true)])),
            ("project:acme2".into(), s("acme-oo", "Operate & Optimise", vec![ht("be", "Backend developer", true), ht("ops", "Cloud engineer", true)])),
            ("project:intern".into(), s("intern", "Internal", vec![ht("int", "Intern", false)])),
        ];
        let today = chrono::Local::now().date_naive();
        let mut hours = Vec::new();
        let mk = |id: usize, d: NaiveDate, h: f64, note: &str, pid: &str, pname: &str, sid: &str, sname: &str, billable: bool| Hour {
            id: format!("hours:{id}"),
            note: note.into(),
            hours: h,
            start_date: format!("{} 00:00:00", d.format("%Y-%m-%d")),
            end_date: format!("{} {:02}:{:02}:00", d.format("%Y-%m-%d"), (h * 60.0) as u32 / 60, (h * 60.0) as u32 % 60),
            project: Some(Named { id: format!("project:{pid}"), name: pname.into() }),
            projectservice: Some(Named { id: format!("service:{sid}"), name: sname.into() }),
            hourtype: Some(HourType { id: "hourstype:be".into(), label: "Backend developer".into(), kind: Some("normal".into()), color: None }),
            billable: Some(billable),
            locked: Some(false),
            leave_id: None,
            source: Some("timesheet".into()),
        };
        for back in 1..=10i64 {
            let d = today - chrono::Duration::days(back);
            use chrono::Datelike;
            if d.weekday().number_from_monday() > 5 {
                continue;
            }
            hours.push(mk(hours.len(), d, 6.5, "[RENSA] development", "rensa", "Rensa - Development Fase", "rensa-dev", "Development", true));
            hours.push(mk(hours.len(), d, 1.0, "[TECH] tech sync", "tech", "Tech meeting", "tech", "Tech meeting", false));
            hours.push(mk(hours.len(), d, 0.5, "[ACME] standup", "acme2", "Acme - Operate & Optimise", "acme-oo", "Operate & Optimise", true));
        }
        hours.push(mk(hours.len(), today, 2.0, "[RENSA] api work", "rensa", "Rensa - Development Fase", "rensa-dev", "Development", true));
        let plan = |id: &str, name: &str, pid: &str, sid: &str, sname: &str, hours: f64| Planned {
            id: format!("assignment:{id}"),
            name: name.into(),
            project_id: format!("project:{pid}"),
            service_id: Some(format!("service:{sid}")),
            service_name: sname.into(),
            hourtype_id: Some("hourstype:be".into()),
            hourtype_name: "Backend developer".into(),
            hours,
        };
        let planned = vec![
            plan("rensa", "Sprint work", "rensa", "rensa-dev", "Development", 6.0),
            plan("acme", "Operate", "acme2", "acme-oo", "Operate & Optimise", 1.5),
        ];
        FakeBackend { planned, projects, services, hours, delay: Some(Duration::from_millis(250)), ..Default::default() }
    }
}

impl Backend for FakeBackend {
    fn current_employee(&mut self) -> Result<Employee> {
        self.nap();
        Ok(Employee { id: "employee:me".into(), name: "Demo User".into() })
    }

    fn projects(&mut self, query: &Query) -> Result<Vec<Project>> {
        self.nap();
        Ok(self
            .projects
            .iter()
            .filter(|p| {
                query.iter().all(|(k, v)| match k.as_str() {
                    "q[project_number]" => wildcard_match(v, &p.project_number),
                    "q[name]" => wildcard_match(v, &p.name),
                    "q[organization.name]" => wildcard_match(v, p.org()),
                    _ => true,
                })
            })
            .cloned()
            .collect())
    }

    fn services(&mut self, query: &Query) -> Result<Vec<Service>> {
        self.nap();
        let pid = query.iter().find(|(k, _)| k == "q[project_id]").map(|(_, v)| v.clone());
        Ok(self
            .services
            .iter()
            .filter(|(p, _)| pid.as_ref().is_none_or(|id| id == p))
            .map(|(_, s)| s.clone())
            .collect())
    }

    fn hours(&mut self, _employee_id: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<Hour>> {
        self.nap();
        Ok(self
            .hours
            .iter()
            .filter(|h| h.date().is_some_and(|d| d >= from && d <= to))
            .cloned()
            .collect())
    }

    fn post_hours(&mut self, body: &Value) -> Result<Value> {
        self.nap();
        self.posted.push(body.clone());
        let s = |k: &str| body.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
        let pid = s("project_id");
        let sid = s("projectservice_id");
        let tid = s("type_id");
        let pname = self.projects.iter().find(|p| p.id == pid).map(|p| p.name.clone()).unwrap_or_default();
        let svc = self.services.iter().find(|(_, x)| x.id == sid).map(|(_, x)| x.clone()).unwrap_or_default();
        let ht = svc.hour_types.iter().find(|t| t.hourstype.id == tid).cloned().unwrap_or_default();
        let id = format!("hours:new{}", self.posted.len());
        self.hours.push(Hour {
            id: id.clone(),
            note: s("note"),
            hours: body.get("hours").and_then(|v| v.as_f64()).unwrap_or(0.0),
            start_date: if s("start_date").len() > 10 { s("start_date") } else { format!("{} 00:00:00", s("start_date")) },
            end_date: {
                let start = chrono::NaiveDateTime::parse_from_str(&s("start_date"), "%Y-%m-%d %H:%M:%S")
                    .or_else(|_| chrono::NaiveDateTime::parse_from_str(&format!("{} 00:00:00", s("start_date")), "%Y-%m-%d %H:%M:%S"));
                let hours = body.get("hours").and_then(|v| v.as_f64()).unwrap_or(0.0);
                start.map(|t| (t + chrono::Duration::minutes((hours * 60.0).round() as i64)).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
            },
            project: Some(Named { id: pid, name: pname }),
            projectservice: Some(Named { id: sid, name: svc.name.clone() }),
            hourtype: Some(ht.hourstype.clone()),
            billable: ht.billable,
            locked: Some(false),
            leave_id: None,
            source: Some("timesheet".into()),
        });
        Ok(json!({ "id": id }))
    }

    fn delete_hours(&mut self, id: &str) -> Result<()> {
        self.nap();
        self.deleted.push(id.to_string());
        self.hours.retain(|h| h.id != id);
        Ok(())
    }

    /// The same plan every day (one day), or every weekday (longer ranges).
    fn planning(&mut self, _employee_id: &str, from: NaiveDate, to: NaiveDate) -> Result<Vec<Planned>> {
        use chrono::Datelike;
        self.nap();
        let days = (to - from).num_days();
        let n = if days <= 1 {
            1
        } else {
            (0..days).filter(|i| (from + chrono::Duration::days(*i)).weekday().number_from_monday() <= 5).count()
        };
        Ok(self.planned.iter().map(|p| Planned { hours: p.hours * n as f64, ..p.clone() }).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn person_names_keep_the_prefix() {
        let p = json!({"first_name": "Wouter", "family_name_prefix": "van de", "family_name": "Kamp", "full_name": "Wouter van de Kamp"});
        assert_eq!(person_name(&p).as_deref(), Some("Wouter van de Kamp"));
        let p = json!({"first_name": "Wouter", "family_name_prefix": "van de", "family_name": "Kamp"});
        assert_eq!(person_name(&p).as_deref(), Some("Wouter van de Kamp"));
        let p = json!({"first_name": "Jane", "family_name_prefix": "", "family_name": "Doe", "full_name": " "});
        assert_eq!(person_name(&p).as_deref(), Some("Jane Doe"));
        assert_eq!(person_name(&json!({})), None);
    }

    #[test]
    fn parses_planned_assignments() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 26).unwrap();
        let row = |id: &str, emp: &str, hours: f64, planned: bool| {
            json!({"id": id, "name": "Sprint", "isPlanned": planned, "projectId": "project:p",
                   "service": {"id": "service:s", "name": "Dev"}, "hourType": {"id": "hourstype:be", "name": "Backend"},
                   "employees": [{"id": emp, "name": "x"}],
                   "spread": [{"start": "2026-11-26", "end": "2026-11-27", "hours": hours}]})
        };
        let v = json!({"metadata": {}, "data": [
            row("a1", "employee:me", 3.5, true),
            row("a2", "employee:other", 2.0, true),  // the filter was ignored: not mine
            row("a3", "employee:me", 0.0, true),     // nothing on this day
            row("a4", "employee:me", 1.0, false),    // still to plan
        ]});
        let got = parse_planning(&v, day, day + chrono::Duration::days(1), "employee:me");
        assert!(parse_planning(&v, day + chrono::Duration::days(1), day + chrono::Duration::days(8), "employee:me").is_empty());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], Planned {
            id: "a1".into(), name: "Sprint".into(), project_id: "project:p".into(),
            service_id: Some("service:s".into()), service_name: "Dev".into(),
            hourtype_id: Some("hourstype:be".into()), hourtype_name: "Backend".into(), hours: 3.5,
        });
        assert_eq!(v3_base("https://labdigital.simplicate.nl/api/v2").unwrap(), "https://labdigital.simplicate.app/api/v3");
    }

    #[test]
    fn dry_run_never_sends_writes() {
        // nothing listens on port 1: any real request would fail
        let cfg = Config { url: "http://127.0.0.1:1/api/v2".into(), key: "k".into(), secret: "s".into(), ..Default::default() };
        let mut b = HttpBackend::new(cfg.clone(), true).unwrap();
        assert_eq!(b.post_hours(&json!({"hours": 1})).unwrap()["id"], "hours:dry-run");
        b.delete_hours("hours:1").unwrap();
        // the same backend without dry-run does try the network
        let mut live = HttpBackend::new(cfg, false).unwrap();
        assert!(live.post_hours(&json!({"hours": 1})).is_err());
        assert!(live.delete_hours("hours:1").is_err());
    }

    #[test]
    fn payload_matches_python() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 12).unwrap().and_hms_opt(8, 30, 0).unwrap();
        let v = hours_payload("employee:1", "project:2", "service:3", "hourstype:4", "[TECH] sync", d, 1.333333);
        assert_eq!(
            v,
            json!({
                "employee_id": "employee:1",
                "project_id": "project:2",
                "projectservice_id": "service:3",
                "type_id": "hourstype:4",
                "note": "[TECH] sync",
                "source": "timesheet",
                "start_date": "2026-11-12 08:30:00",
                "hours": 1.33,
                "is_time_defined": true,
            })
        );
    }

    #[test]
    fn lenient_hour_row() {
        let row = json!({
            "id": "hours:1", "note": "[RENSA] dev", "hours": "6.5", "start_date": "2026-11-06 00:00:00",
            "project": {"id": "project:1", "name": "Rensa", "organization": {"id": "o", "name": "R"}},
            "projectservice": {"id": "019b0c44-60cb", "name": "Dev", "start_date": "2026-01-01"},
            "type": {"id": "hourstype:1", "label": "Backend developer", "tariff": "0.000000", "type": "normal"},
            "updated_at": "0000-00-00 00:00:00", "tariff": 0, "locked": false
        });
        let h: Hour = serde_json::from_value(row).unwrap();
        assert_eq!(h.hours, 6.5);
        assert_eq!(h.date(), NaiveDate::from_ymd_opt(2026, 11, 6));
        assert_eq!(h.tag_and_summary(), Some(("RENSA".into(), "dev".into())));
        assert!(h.editable());
    }

    #[test]
    fn leave_is_not_editable() {
        let row = json!({
            "id": "hours:2", "note": "Christmas", "hours": 8, "start_date": "2026-12-25 08:30:00",
            "source": "schedule", "type": {"id": "hourstype:x", "label": "Public holiday leave", "type": "leave"},
            "leave_id": "leave:1", "locked": false
        });
        let h: Hour = serde_json::from_value(row).unwrap();
        assert!(h.is_leave());
        assert!(!h.editable());
        assert_eq!(split_note("no tag here"), None);
    }
}
