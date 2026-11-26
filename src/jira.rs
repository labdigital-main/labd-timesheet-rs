//! Jira ticket titles for ticket-style tags (`ABC-123`).
//!
//! Titles are read through Atlassian's (Rovo) MCP server, v2, with its `getJiraIssue`
//! tool. Its OAuth server allows public clients with dynamic registration and
//! loopback redirects, so no Atlassian developer app or client secret is needed.
//! The Jira REST API doesn't accept these tokens (it answers 404 as if anonymous),
//! so it isn't used. (MCP v1 at `/v1/mcp` is deprecated, sunset 2027-03-01.)
//!
//! Lookups run on their own thread, so a slow Jira (or a pending browser login)
//! never holds up Simplicate.

use crate::oauth::{self, Fresh, Pending, Session};
use anyhow::{Context, Result, anyhow, bail};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

pub const DEFAULT_URL: &str = "https://labdigital.atlassian.net";
/// the MCP server, also the `resource` the token is for
const MCP_RESOURCE: &str = "https://mcp.atlassian.com/v2/mcp";
/// `tools=all`: plain tools like `getJiraIssue` instead of v2's discover/execute
const MCP_URL: &str = "https://mcp.atlassian.com/v2/mcp?tools=all";
/// names the MCP server's authorization server (RFC 9728)
const MCP_METADATA: &str = "https://mcp.atlassian.com/.well-known/oauth-protected-resource/v2/mcp";
const SESSION_FILE: &str = "jira-oauth.json";

/// Tested: the login is refused with any `scope`; with only `resource` the token
/// gets the user's read scopes (incl. `read:jira:agent-interface`) and a refresh token.
const PROVIDER: oauth::Provider = oauth::Provider { name: "Atlassian", scope: None, resource: Some(MCP_RESOURCE) };
const MAX_TITLE: usize = 200;

/// `ABC-123` / `abc-123` -> `ABC-123`: a letter, then letters, digits or `_`,
/// a dash and a number. Project numbers like `103-265` are not tickets.
pub fn ticket_key(tag: &str) -> Option<String> {
    let (prefix, num) = tag.split_once('-')?;
    let mut chars = prefix.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !num.is_empty()
        && num.chars().all(|c| c.is_ascii_digit());
    ok.then(|| tag.to_ascii_uppercase())
}

/// `ABC-123` -> (`ABC`, `ABC-123`): the tag a ticket resolves through, and its key.
pub fn split_ticket(tag: &str) -> Option<(String, String)> {
    let key = ticket_key(tag)?;
    Some((key.split_once('-')?.0.to_string(), key))
}

/// A title fit for a one-line note: no control characters, single spaces, bounded.
pub fn clean_title(s: &str) -> String {
    let flat: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let mut out = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if out.chars().count() > MAX_TITLE {
        out = out.chars().take(MAX_TITLE - 1).collect::<String>().trim_end().to_string() + "…";
    }
    out
}

/// Description for a booking on a ticket: the ticket title, followed by what the
/// user typed (unless that already starts with the title, e.g. when editing).
pub fn describe(title: &str, typed: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() || typed == title {
        title.to_string()
    } else if typed.starts_with(title) || title.is_empty() {
        typed.to_string()
    } else {
        format!("{title} — {typed}")
    }
}

// ------------------------------------------------------------------ client

/// Why a title couldn't be fetched.
#[derive(Debug)]
pub enum FetchError {
    /// no (usable) login: the browser is needed
    NeedsLogin,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for FetchError {
    fn from(e: anyhow::Error) -> Self {
        FetchError::Other(e)
    }
}

pub struct JiraClient {
    http: Client,
    site: String,
    cloud_id: Option<String>,
    session: Session,
    path: PathBuf,
    mcp_session: Option<String>,
}

impl JiraClient {
    pub fn new(site: &str) -> Result<Self> {
        // TLS crypto provider first: reqwest (rustls-no-provider) needs it to build a client
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::blocking::Client::builder()
            .user_agent(concat!("timesheet-rs/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(10))
            .build()?;
        let path = Session::path_named(SESSION_FILE);
        // the authorization server is discovered at login; a stored session knows it
        let session = Session::load_any(&path).unwrap_or_default();
        Ok(JiraClient {
            http,
            site: site.trim_end_matches('/').to_string(),
            cloud_id: None,
            session,
            path,
            mcp_session: None,
        })
    }

    /// A usable access token, refreshing when needed (never opens the browser).
    fn token(&mut self) -> Result<String, FetchError> {
        match self.session.ensure_fresh(&self.http, &self.path)? {
            Fresh::Ready => Ok(self.session.access_token.clone()),
            Fresh::NeedsLogin => Err(FetchError::NeedsLogin),
        }
    }

    /// Start a browser login; the result goes to [`JiraClient::finish_login`].
    pub fn start_login(&self) -> Result<Pending> {
        #[derive(Deserialize)]
        struct Resource {
            authorization_servers: Vec<String>,
        }
        let meta: Resource = self
            .http
            .get(MCP_METADATA)
            .send()
            .and_then(|r| r.error_for_status())
            .context("cannot reach the Atlassian MCP server")?
            .json()
            .context("invalid Atlassian MCP metadata")?;
        let issuer = meta.authorization_servers.into_iter().next().ok_or_else(|| anyhow!("Atlassian names no login server"))?;
        oauth::start_login(&self.http, &issuer, Some(&self.session), PROVIDER)
    }

    pub fn finish_login(&mut self, s: Session) -> Result<()> {
        s.save(&self.path)?;
        self.session = s;
        self.mcp_session = None;
        Ok(())
    }

    fn cloud_id(&mut self) -> Result<String> {
        if let Some(id) = &self.cloud_id {
            return Ok(id.clone());
        }
        // public, unauthenticated: maps the site to its cloud id
        let url = format!("{}/_edge/tenant_info", self.site);
        let v: Value = self
            .http
            .get(&url)
            .send()
            .and_then(|r| r.error_for_status())
            .with_context(|| format!("cannot reach {}", self.site))?
            .json()
            .context("invalid Jira site info")?;
        let id = v["cloudId"].as_str().ok_or_else(|| anyhow!("{} is not a Jira Cloud site", self.site))?.to_string();
        self.cloud_id = Some(id.clone());
        Ok(id)
    }

    /// Title of `key`; `Ok(None)` when the ticket doesn't exist (or isn't visible).
    pub fn title(&mut self, key: &str) -> Result<Option<String>, FetchError> {
        let token = self.token()?;
        let cloud = self.cloud_id()?;
        match self.mcp_title(&token, &cloud, key) {
            // the MCP session may have expired: start a new one once
            Err(FetchError::Other(_)) if self.mcp_session.is_some() => {
                self.mcp_session = None;
                self.mcp_title(&token, &cloud, key)
            }
            r => r,
        }
    }

    fn mcp_post(&self, token: &str, body: &Value) -> Result<(StatusCode, Option<String>, String)> {
        let mut req = self
            .http
            .post(MCP_URL)
            .bearer_auth(token)
            .header("Accept", "application/json, text/event-stream")
            .json(body);
        if let Some(sid) = &self.mcp_session {
            req = req.header("Mcp-Session-Id", sid);
        }
        let resp = req.send().context("cannot reach the Atlassian MCP server")?;
        let status = resp.status();
        let sid = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(String::from);
        Ok((status, sid, resp.text().unwrap_or_default()))
    }

    fn mcp_title(&mut self, token: &str, cloud: &str, key: &str) -> Result<Option<String>, FetchError> {
        if self.mcp_session.is_none() {
            let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-06-18", "capabilities": {},
                "clientInfo": {"name": "timesheet", "version": env!("CARGO_PKG_VERSION")}}});
            let (status, sid, _) = self.mcp_post(token, &init)?;
            if status == StatusCode::UNAUTHORIZED {
                return Err(FetchError::NeedsLogin);
            }
            if !status.is_success() {
                return Err(anyhow!("Atlassian MCP server answered HTTP {status}").into());
            }
            self.mcp_session = Some(sid.unwrap_or_default()).filter(|s| !s.is_empty());
            let _ = self.mcp_post(token, &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        }
        let call = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "getJiraIssue", "arguments": {"cloudId": cloud, "issueIdOrKey": key, "fields": ["summary"]}}});
        let (status, _, text) = self.mcp_post(token, &call)?;
        if status == StatusCode::UNAUTHORIZED {
            return Err(FetchError::NeedsLogin);
        }
        if !status.is_success() {
            return Err(anyhow!("Atlassian MCP server answered HTTP {status}").into());
        }
        Ok(parse_mcp_title(&text)?)
    }
}

/// Body of a JSON-RPC response, sent as plain JSON or as server-sent events.
fn rpc_body(text: &str) -> Result<Value> {
    if let Ok(v) = serde_json::from_str(text) {
        return Ok(v);
    }
    let data: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim).collect();
    data.iter()
        .rev()
        .find_map(|d| serde_json::from_str::<Value>(d).ok().filter(|v| v.get("result").is_some() || v.get("error").is_some()))
        .ok_or_else(|| anyhow!("unexpected answer from the Atlassian MCP server"))
}

/// First string `summary` field in `v` (`fields.summary` of an issue).
fn find_summary(v: &Value) -> Option<&str> {
    match v {
        Value::Object(m) => m
            .get("fields")
            .and_then(|f| f.get("summary"))
            .and_then(Value::as_str)
            .or_else(|| m.get("summary").and_then(Value::as_str))
            .or_else(|| m.values().find_map(find_summary)),
        Value::Array(a) => a.iter().find_map(find_summary),
        _ => None,
    }
}

fn parse_mcp_title(text: &str) -> Result<Option<String>> {
    let v = rpc_body(text)?;
    if let Some(e) = v.get("error") {
        bail!("Atlassian MCP error: {}", e["message"].as_str().unwrap_or("unknown"));
    }
    let result = &v["result"];
    let texts: Vec<&str> = result["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect();
    if result["isError"].as_bool() == Some(true) {
        let msg = texts.join(" ");
        let lower = msg.to_lowercase();
        if lower.contains("not exist") || lower.contains("not found") || lower.contains("404") {
            return Ok(None);
        }
        bail!("Jira: {}", msg.chars().take(160).collect::<String>());
    }
    let from_structured = find_summary(&result["structuredContent"]);
    let parsed: Vec<Value> = texts.iter().filter_map(|t| serde_json::from_str(t).ok()).collect();
    let title = from_structured.or_else(|| parsed.iter().find_map(find_summary));
    match title {
        Some(t) => Ok(Some(clean_title(t))),
        None => bail!("no title in the Jira answer"),
    }
}

// ------------------------------------------------------------------ thread

#[derive(Debug)]
pub enum Event {
    /// title of a ticket: `Ok(None)` when it doesn't exist
    Title { key: String, result: Result<Option<String>, String> },
    /// a browser login started; titles follow once it's done
    /// a browser login started (its page, to open again or copy)
    LoginStarted { url: String },
    LoginDone(Result<(), String>),
}

/// Fetch titles for ticket keys sent to the returned channel.
pub fn spawn(mut client: JiraClient) -> (Sender<String>, Receiver<Event>) {
    let (key_tx, key_rx) = channel::<String>();
    let (ev_tx, ev_rx) = channel::<Event>();
    std::thread::spawn(move || {
        let mut pending: Option<Pending> = None;
        // a failed or abandoned login isn't retried in this run (see --jira-login)
        let mut login_failed = false;
        loop {
            let key = match key_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(k) => Some(k),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            if let Some(outcome) = pending.as_ref().and_then(Pending::poll) {
                pending = None;
                let r = outcome.and_then(|s| client.finish_login(s)).map_err(|e| format!("{e:#}"));
                login_failed = r.is_err();
                if ev_tx.send(Event::LoginDone(r)).is_err() {
                    return;
                }
            }
            let Some(key) = key else { continue };
            let result = match client.title(&key) {
                Ok(t) => Ok(t),
                Err(FetchError::NeedsLogin) => {
                    if pending.is_none() && !login_failed {
                        start(&client, &mut pending, &ev_tx);
                    }
                    Err("not logged in to Jira".to_string())
                }
                Err(FetchError::Other(e)) => Err(format!("{e:#}")),
            };
            if ev_tx.send(Event::Title { key, result }).is_err() {
                return;
            }
        }
    });
    (key_tx, ev_rx)
}

fn start(client: &JiraClient, pending: &mut Option<Pending>, ev_tx: &Sender<Event>) {
    match client.start_login() {
        Ok(p) => {
            let _ = ev_tx.send(Event::LoginStarted { url: p.url.clone() });
            *pending = Some(p);
        }
        Err(e) => {
            let _ = ev_tx.send(Event::LoginDone(Err(format!("{e:#}"))));
        }
    }
}

/// `timesheet --jira-login`: log in from the shell, printing the link.
pub fn login_interactive(site: &str) -> Result<()> {
    let mut client = JiraClient::new(site)?;
    let pending = client.start_login()?;
    eprintln!("Log in to Atlassian in your browser. If it didn't open, visit:\n  {}\n", pending.url);
    let s = pending.wait()?;
    client.finish_login(s)?;
    eprintln!("logged in to Jira ({site})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_builds_on_its_own() {
        // like `--jira-login`: nothing else has set up TLS in this process yet
        JiraClient::new(DEFAULT_URL).unwrap();
    }

    #[test]
    fn ticket_keys() {
        assert_eq!(ticket_key("abc-123").as_deref(), Some("ABC-123"));
        assert_eq!(ticket_key("LABD2-7").as_deref(), Some("LABD2-7"));
        assert_eq!(ticket_key("103-265"), None);
        assert_eq!(ticket_key("ABC"), None);
        assert_eq!(ticket_key("ABC-"), None);
        assert_eq!(ticket_key("ABC-12x"), None);
        assert_eq!(ticket_key("-12"), None);
        assert_eq!(ticket_key("A-B-1"), None);
    }

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(clean_title("  Fix\nlogin\t\u{1b}[31m bug "), "Fix login [31m bug");
        let long = "x".repeat(500);
        assert_eq!(clean_title(&long).chars().count(), MAX_TITLE);
    }

    #[test]
    fn description_combines_title_and_typed_note() {
        assert_eq!(describe("Fix login", ""), "Fix login");
        assert_eq!(describe("Fix login", "pairing"), "Fix login — pairing");
        // editing an entry: its note already holds the title
        assert_eq!(describe("Fix login", "Fix login"), "Fix login");
        assert_eq!(describe("Fix login", "Fix login — pairing"), "Fix login — pairing");
        assert_eq!(describe(&describe("Fix login", "pairing"), ""), "Fix login — pairing");
    }

    #[test]
    fn parses_mcp_answers() {
        let issue = json!({"key": "ABC-1", "fields": {"summary": "Fix\nlogin"}}).to_string();
        let ok = json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": issue}]}}).to_string();
        assert_eq!(parse_mcp_title(&ok).unwrap().as_deref(), Some("Fix login"));
        let sse = format!("event: message\ndata: {ok}\n\n");
        assert_eq!(parse_mcp_title(&sse).unwrap().as_deref(), Some("Fix login"));
        let missing = json!({"jsonrpc": "2.0", "id": 2, "result": {"isError": true,
            "content": [{"type": "text", "text": "Issue does not exist or you do not have permission to see it."}]}}).to_string();
        assert_eq!(parse_mcp_title(&missing).unwrap(), None);
        let err = json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -1, "message": "boom"}}).to_string();
        assert!(parse_mcp_title(&err).is_err());
    }
}
