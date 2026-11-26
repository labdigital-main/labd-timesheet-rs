//! OAuth 2.0 browser login (authorization code + PKCE) for Simplicate and Atlassian (Jira).
//!
//! Simplicate's authorization server isn't in their public docs. It's the one
//! their MCP endpoint uses, but its tokens are accepted by API v2 as
//! `Authorization: Bearer`. It allows public clients (no secret), dynamic client
//! registration and refresh tokens. Redirect URIs must be on an allow-list, which
//! accepts `http://localhost:<port>/callback` (not `127.0.0.1`).
//!
//! Atlassian's MCP server (`mcp.atlassian.com/v2/mcp`) names its authorization
//! server (`auth.atlassian.com/<id>`) in its resource metadata. That one also
//! allows public clients, dynamic registration and `localhost` redirects. It wants
//! the MCP server as `resource` (RFC 8707) and refuses an explicit `scope`.
//!
//! Sessions (client id, tokens) are kept in `~/.config/timesheet-rs/` (`oauth.json`
//! for Simplicate, `jira-oauth.json` for Atlassian; `$XDG_CONFIG_HOME` when set),
//! mode 600. They're never written to `~/.timesheet`.

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// How long to wait for the user to finish logging in in the browser.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
/// Refresh this long before the access token expires.
const EXPIRY_MARGIN: i64 = 60;

/// Who we log in to: shown on the browser page and in messages.
#[derive(Debug, Clone, Copy)]
pub struct Provider {
    pub name: &'static str,
    /// `scope` to request (None: the server's default)
    pub scope: Option<&'static str>,
    /// `resource` the token is for (RFC 8707), None: not sent
    pub resource: Option<&'static str>,
}

pub const SIMPLICATE: Provider = Provider { name: "Simplicate", scope: Some("all"), resource: None };

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Session {
    /// authorization server origin this session belongs to (`https://<name>.simplicate.nl`)
    pub origin: String,
    pub client_id: String,
    pub redirect_uri: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    /// unix seconds
    pub expires_at: i64,
    /// remembered so a refresh needs no metadata lookup
    #[serde(default)]
    pub token_endpoint: String,
}

/// Outcome of trying to get a usable access token without the browser.
#[derive(Debug, PartialEq)]
pub enum Fresh {
    /// the access token is usable (maybe just refreshed)
    Ready,
    /// no token, or the server rejected the refresh token: log in again
    NeedsLogin,
}

impl Session {
    /// `$XDG_CONFIG_HOME/timesheet-rs/oauth.json`, else `~/.config/…` (on macOS too).
    pub fn path() -> PathBuf {
        Self::path_named("oauth.json")
    }

    /// `name` in the same directory as [`Session::path`].
    pub fn path_named(name: &str) -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config"))
            .join("timesheet-rs")
            .join(name)
    }

    /// The stored session for `origin`, if any.
    pub fn load(path: &Path, origin: &str) -> Option<Session> {
        let s: Session = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        (s.origin == origin).then_some(s)
    }

    /// The stored session, whatever server it's for.
    pub fn load_any(path: &Path) -> Option<Session> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    /// Write atomically, readable by the owner only.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
            }
        }
        // per-process temp file: several timesheets may save at the same time
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut f = opts.open(&tmp).with_context(|| format!("cannot write {}", tmp.display()))?;
            f.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        }
        std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
        Ok(())
    }

    /// Access token still usable for a while.
    pub fn valid(&self) -> bool {
        !self.access_token.is_empty() && self.expires_at - EXPIRY_MARGIN > now()
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// `https://x.simplicate.nl/api/v2` -> `https://x.simplicate.nl`
pub fn origin(api_url: &str) -> Result<String> {
    let u = url::Url::parse(api_url).with_context(|| format!("invalid url `{api_url}`"))?;
    Ok(u.origin().ascii_serialization())
}

#[derive(Debug, Clone, Deserialize)]
struct Metadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
}

fn discover(http: &Client, origin: &str) -> Result<Metadata> {
    let url = format!("{origin}/.well-known/oauth-authorization-server");
    let resp = http.get(&url).send().with_context(|| format!("cannot reach {url}"))?;
    if !resp.status().is_success() {
        bail!("{origin} does not offer OAuth login (HTTP {})", resp.status());
    }
    resp.json().context("invalid OAuth metadata")
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

enum TokenError {
    /// the server refused the grant (4xx)
    Rejected(anyhow::Error),
    Other(anyhow::Error),
}

impl From<TokenError> for anyhow::Error {
    fn from(e: TokenError) -> Self {
        match e {
            TokenError::Rejected(e) | TokenError::Other(e) => e,
        }
    }
}

fn token_request(http: &Client, endpoint: &str, form: &[(&str, &str)]) -> Result<TokenResponse, TokenError> {
    let resp = http
        .post(endpoint)
        .form(form)
        .send()
        .with_context(|| format!("cannot reach the login server at {}", host_of(endpoint)))
        .map_err(TokenError::Other)?;
    let status = resp.status();
    let text = resp.text().unwrap_or_default();
    if !status.is_success() {
        let detail = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v.get("error_description").or_else(|| v.get("error")).map(|e| e.as_str().unwrap_or_default().to_string()))
            .unwrap_or_else(|| text.chars().take(200).collect());
        let e = anyhow!("login failed (HTTP {status}): {detail}");
        return Err(if status.is_client_error() { TokenError::Rejected(e) } else { TokenError::Other(e) });
    }
    serde_json::from_str(&text).context("invalid token response").map_err(TokenError::Other)
}

impl Session {
    fn apply(&mut self, t: TokenResponse) {
        self.access_token = t.access_token;
        if t.refresh_token.is_some() {
            self.refresh_token = t.refresh_token;
        }
        self.expires_at = now() + t.expires_in.unwrap_or(3600);
    }

    /// Get a new access token with the refresh token.
    fn refresh(&mut self, http: &Client) -> Result<Fresh> {
        let Some(rt) = self.refresh_token.clone() else { return Ok(Fresh::NeedsLogin) };
        if self.token_endpoint.is_empty() {
            self.token_endpoint = discover(http, &self.origin)?.token_endpoint;
        }
        let endpoint = self.token_endpoint.clone();
        match token_request(http, &endpoint, &[("grant_type", "refresh_token"), ("refresh_token", &rt), ("client_id", &self.client_id)]) {
            Ok(t) => {
                self.apply(t);
                Ok(Fresh::Ready)
            }
            // 4xx (invalid_grant, unknown client): the login is gone
            Err(TokenError::Rejected(_)) => Ok(Fresh::NeedsLogin),
            // network trouble or a 5xx: report it, don't throw the login away
            Err(TokenError::Other(e)) => Err(e),
        }
    }

    /// Make the access token usable without a browser: adopt a newer session
    /// another timesheet saved, else refresh. Saves what changed.
    pub fn ensure_fresh(&mut self, http: &Client, path: &Path) -> Result<Fresh> {
        if self.valid() {
            return Ok(Fresh::Ready);
        }
        if let Some(disk) = Session::load(path, &self.origin)
            && disk.expires_at > self.expires_at
        {
            *self = disk; // refreshed (and maybe rotated) by another timesheet
            if self.valid() {
                return Ok(Fresh::Ready);
            }
        }
        let fresh = self.refresh(http)?;
        if fresh == Fresh::Ready {
            self.save(path)?;
        }
        Ok(fresh)
    }
}

/// A login waiting for the browser to come back.
pub struct Pending {
    /// page to open (shown to the user in case the browser doesn't open)
    pub url: String,
    rx: Receiver<Result<Session>>,
    cancel: Arc<AtomicBool>,
}

impl Pending {
    /// The outcome, once the browser has returned (non-blocking).
    pub fn poll(&self) -> Option<Result<Session>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(anyhow!("login stopped unexpectedly"))),
        }
    }

    /// Block until done (or timed out).
    pub fn wait(self) -> Result<Session> {
        self.rx.recv_timeout(LOGIN_TIMEOUT + Duration::from_secs(30)).unwrap_or_else(|_| Err(anyhow!("login timed out")))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Loopback listeners for `localhost:<port>` (IPv4 and, when available, IPv6:
/// browsers may resolve `localhost` to either).
fn listen(port: u16) -> std::io::Result<Vec<TcpListener>> {
    let v4 = TcpListener::bind(("127.0.0.1", port))?;
    let port = v4.local_addr()?.port();
    let mut out = vec![v4];
    if let Ok(v6) = TcpListener::bind(("::1", port)) {
        out.push(v6);
    }
    for l in &out {
        l.set_nonblocking(true)?;
    }
    Ok(out)
}

fn host_of(url: &str) -> String {
    url::Url::parse(url).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or_else(|| url.to_string())
}

fn port_of(redirect_uri: &str) -> Option<u16> {
    url::Url::parse(redirect_uri).ok()?.port()
}

fn random_b64(n: usize) -> Result<String> {
    let mut buf = vec![0u8; n];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut buf).map_err(|_| anyhow!("no randomness"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, verifier.as_bytes()))
}

fn register(http: &Client, meta: &Metadata, redirect_uri: &str, provider: &Provider) -> Result<String> {
    let name = provider.name;
    let endpoint = meta.registration_endpoint.as_deref().ok_or_else(|| anyhow!("{name} does not allow registering this app"))?;
    let mut body = serde_json::json!({
        "client_name": "timesheet (terminal)",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(scope) = provider.scope {
        body["scope"] = scope.into();
    }
    let resp = http.post(endpoint).json(&body).send().with_context(|| format!("cannot reach the {name} login server"))?;
    let status = resp.status();
    let v: serde_json::Value = resp.json().unwrap_or_default();
    if !status.is_success() {
        bail!("registering with {name} failed (HTTP {status}): {}", v.get("error_description").unwrap_or(&v));
    }
    v.get("client_id").and_then(|c| c.as_str()).map(String::from).ok_or_else(|| anyhow!("no client_id from {name}"))
}

/// Open `url` in the default browser (best effort).
pub fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let cmd = "open";
    #[cfg(not(target_os = "macos"))]
    let cmd = "xdg-open";
    let _ = std::process::Command::new(cmd)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Start a browser login for `origin`. Reuses the registered client of
/// `previous` when its redirect port is free, else registers a new one.
pub fn start_login(http: &Client, origin: &str, previous: Option<&Session>, provider: Provider) -> Result<Pending> {
    let meta = discover(http, origin)?;
    let reuse = previous.filter(|p| p.origin == origin && !p.client_id.is_empty());
    let (listeners, client_id, redirect_uri) =
        match reuse.and_then(|p| Some((p, listen(port_of(&p.redirect_uri)?).ok()?))) {
            Some((p, l)) => (l, p.client_id.clone(), p.redirect_uri.clone()),
            None => {
                let l = listen(0).context("cannot listen on localhost for the login callback")?;
                let redirect = format!("http://localhost:{}/callback", l[0].local_addr()?.port());
                let id = register(http, &meta, &redirect, &provider)?;
                (l, id, redirect)
            }
        };
    begin(http, meta, listeners, client_id, redirect_uri, origin, provider)
}

/// Endpoints of a server whose client is registered beforehand (Microsoft Entra:
/// no discovery at `/.well-known/oauth-authorization-server`, no registration).
pub struct Registered<'a> {
    pub issuer: &'a str,
    pub authorization_endpoint: &'a str,
    pub token_endpoint: &'a str,
    pub client_id: &'a str,
}

/// Start a browser login with a pre-registered public client. Its redirect URI
/// must be `http://localhost/callback` (loopback: any port is accepted).
pub fn start_login_registered(http: &Client, r: Registered, provider: Provider) -> Result<Pending> {
    let meta = Metadata {
        issuer: r.issuer.to_string(),
        authorization_endpoint: r.authorization_endpoint.to_string(),
        token_endpoint: r.token_endpoint.to_string(),
        registration_endpoint: None,
    };
    let listeners = listen(0).context("cannot listen on localhost for the login callback")?;
    let redirect = format!("http://localhost:{}/callback", listeners[0].local_addr()?.port());
    begin(http, meta, listeners, r.client_id.to_string(), redirect, r.issuer, provider)
}

fn begin(
    http: &Client,
    meta: Metadata,
    listeners: Vec<TcpListener>,
    client_id: String,
    redirect_uri: String,
    origin: &str,
    provider: Provider,
) -> Result<Pending> {
    let verifier = random_b64(48)?;
    let state = random_b64(16)?;
    let mut url = url::Url::parse(&meta.authorization_endpoint).context("invalid authorization endpoint")?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri);
        if let Some(scope) = provider.scope {
            q.append_pair("scope", scope);
        }
        if let Some(resource) = provider.resource {
            q.append_pair("resource", resource);
        }
        q.append_pair("state", &state)
            .append_pair("code_challenge", &pkce_challenge(&verifier))
            .append_pair("code_challenge_method", "S256");
    }
    let url = url.to_string();

    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let http = http.clone();
    let origin = origin.to_string();
    std::thread::spawn(move || {
        let result = wait_for_code(&listeners, &state, &meta.issuer, provider.name, &flag).and_then(|code| {
            let mut form = vec![
                ("grant_type", "authorization_code"),
                ("code", code.as_str()),
                ("redirect_uri", redirect_uri.as_str()),
                ("client_id", client_id.as_str()),
                ("code_verifier", verifier.as_str()),
            ];
            if let Some(resource) = provider.resource {
                form.push(("resource", resource));
            }
            let t = token_request(&http, &meta.token_endpoint, &form)?;
            let token_endpoint = meta.token_endpoint.clone();
            let mut s = Session { origin, client_id, redirect_uri, token_endpoint, ..Default::default() };
            s.apply(t);
            Ok(s)
        });
        let _ = tx.send(result);
    });
    open_browser(&url);
    Ok(Pending { url, rx, cancel })
}

/// Serve the loopback redirect until the browser delivers the code.
fn wait_for_code(listeners: &[TcpListener], state: &str, issuer: &str, name: &str, cancel: &AtomicBool) -> Result<String> {
    let deadline = Instant::now() + LOGIN_TIMEOUT;
    while Instant::now() < deadline {
        if cancel.load(Ordering::Relaxed) {
            bail!("login cancelled");
        }
        for l in listeners {
            if let Ok((stream, _)) = l.accept()
                && let Some(outcome) = handle_callback(stream, state, issuer, name)
            {
                return outcome;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    bail!("login timed out")
}

/// One request on the loopback server: `None` for anything that isn't the
/// callback (favicon, stray requests), else the code or the error.
fn handle_callback(mut stream: TcpStream, state: &str, issuer: &str, name: &str) -> Option<Result<String>> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let target = head.lines().next()?.split_whitespace().nth(1)?.to_string();
    let url = url::Url::parse(&format!("http://localhost{target}")).ok()?;
    if url.path() != "/callback" {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return None;
    }
    let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
    if q.get("state").map(String::as_str) != Some(state) {
        // an old login tab or a stray request: not ours, keep waiting
        let page = "<!doctype html><meta charset=utf-8><title>timesheet</title>\
                    <body style=\"font:16px system-ui;margin:4em auto;max-width:32em;text-align:center\">\
                    <p>This login link is out of date. Use the tab timesheet opened most recently.</p></body>";
        let _ = write!(
            stream,
            "HTTP/1.1 400 Bad Request\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        return None;
    }
    let outcome = callback_outcome(&q, state, issuer, name);
    let (title, msg) = match &outcome {
        Ok(_) => ("Logged in", format!("You're logged in to {name}. You can close this tab and go back to the terminal.")),
        Err(_) => ("Login failed", format!("Logging in to {name} failed. Go back to the terminal for details.")),
    };
    let page = format!(
        "<!doctype html><meta charset=utf-8><title>timesheet · {title}</title>\
         <body style=\"font:16px system-ui;margin:4em auto;max-width:32em;text-align:center\">\
         <h2>◷ timesheet</h2><p>{msg}</p></body>"
    );
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    Some(outcome)
}

fn callback_outcome(q: &std::collections::HashMap<String, String>, state: &str, issuer: &str, name: &str) -> Result<String> {
    if let Some(e) = q.get("error") {
        bail!("{name} refused the login: {}", q.get("error_description").unwrap_or(e));
    }
    if q.get("state").map(String::as_str) != Some(state) {
        bail!("login response did not match this login (state mismatch)");
    }
    if let Some(iss) = q.get("iss")
        && iss != issuer
    {
        bail!("login response came from an unexpected issuer");
    }
    q.get("code").cloned().ok_or_else(|| anyhow!("no authorization code in the login response"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_base64url_sha256() {
        // expected value from python: urlsafe_b64encode(sha256(verifier)).rstrip("=")
        assert_eq!(pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r-wW1gFWFOEjXk"), "NPsYzawS-__wqk67X9gyb4dr3JBo3hnlEi5MNyD5jX0");
    }

    #[test]
    fn origin_of_api_url() {
        assert_eq!(origin("https://labdigital.simplicate.nl/api/v2").unwrap(), "https://labdigital.simplicate.nl");
    }

    #[test]
    fn callback_checks_state_and_issuer() {
        let q = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(callback_outcome(&q(&[("code", "c"), ("state", "s"), ("iss", "https://i")]), "s", "https://i", "X").unwrap(), "c");
        assert!(callback_outcome(&q(&[("code", "c"), ("state", "x")]), "s", "https://i", "X").is_err());
        assert!(callback_outcome(&q(&[("code", "c"), ("state", "s"), ("iss", "https://evil")]), "s", "https://i", "X").is_err());
        assert!(callback_outcome(&q(&[("error", "access_denied"), ("state", "s")]), "s", "https://i", "X").is_err());
    }

    #[test]
    fn loopback_callback_roundtrip() {
        let listeners = listen(0).unwrap();
        let port = listeners[0].local_addr().unwrap().port();
        let cancel = AtomicBool::new(false);
        let client = std::thread::spawn(move || {
            // stray requests (incl. an old login tab) first, then the real callback
            for path in ["/favicon.ico", "/callback?code=old&state=stale", "/callback?code=abc&state=st8&iss=https%3A%2F%2Fi"] {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(s, "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
            }
        });
        assert_eq!(wait_for_code(&listeners, "st8", "https://i", "X", &cancel).unwrap(), "abc");
        client.join().unwrap();
    }

    #[test]
    fn ensure_fresh_adopts_a_newer_session_from_disk() {
        let dir = std::env::temp_dir().join(format!("timesheet-oauth-fresh-{}", std::process::id()));
        let path = dir.join("oauth.json");
        let origin = "https://a.simplicate.nl".to_string();
        // another instance refreshed: the file holds a newer, valid token
        let newer = Session { origin: origin.clone(), access_token: "new".into(), expires_at: now() + 3600, ..Default::default() };
        newer.save(&path).unwrap();
        let mut mine = Session { origin, access_token: "old".into(), refresh_token: Some("rotated-away".into()), expires_at: now() - 10, ..Default::default() };
        // no network needed: the token from disk is used
        let http = crate::api::http_client().unwrap();
        assert_eq!(mine.ensure_fresh(&http, &path).unwrap(), Fresh::Ready);
        assert_eq!(mine.access_token, "new");
        // nothing on disk and no refresh token: needs the browser
        let mut none = Session { origin: "https://b.simplicate.nl".into(), ..Default::default() };
        assert_eq!(none.ensure_fresh(&http, &path).unwrap(), Fresh::NeedsLogin);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn session_file_is_private_and_scoped_to_origin() {
        let dir = std::env::temp_dir().join(format!("timesheet-oauth-test-{}", std::process::id()));
        let path = dir.join("oauth.json");
        let s = Session { origin: "https://a.simplicate.nl".into(), client_id: "c".into(), access_token: "t".into(), expires_at: now() + 3600, ..Default::default() };
        s.save(&path).unwrap();
        assert_eq!(Session::load(&path, "https://a.simplicate.nl"), Some(s.clone()));
        assert_eq!(Session::load(&path, "https://b.simplicate.nl"), None);
        assert!(s.valid());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
