//! A minimal MCP client (streamable HTTP, JSON-RPC): start a session and call a
//! tool. Used for Simplicate's MCP server (who is logged in) and Atlassian's
//! (Jira ticket titles).

use anyhow::{Context, Result, anyhow, bail};
use reqwest::StatusCode;
use reqwest::blocking::Client;
use serde_json::{Value, json};

/// Body of a JSON-RPC response, sent as plain JSON or as server-sent events.
pub fn rpc_body(text: &str) -> Result<Value> {
    if let Ok(v) = serde_json::from_str(text) {
        return Ok(v);
    }
    let data: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("data:")).map(str::trim).collect();
    data.iter()
        .rev()
        .find_map(|d| serde_json::from_str::<Value>(d).ok().filter(|v| v.get("result").is_some() || v.get("error").is_some()))
        .ok_or_else(|| anyhow!("unexpected answer from the MCP server"))
}

/// Why a tool call failed.
#[derive(Debug)]
pub enum CallError {
    /// the server refused the credentials (HTTP 401/403)
    Unauthorized,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for CallError {
    fn from(e: anyhow::Error) -> Self {
        CallError::Other(e)
    }
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unauthorized => write!(f, "the MCP server refused the credentials"),
            CallError::Other(e) => write!(f, "{e:#}"),
        }
    }
}

fn post(http: &Client, url: &str, bearer: &str, session: Option<&str>, body: &Value) -> Result<(StatusCode, Option<String>, String)> {
    let mut req = http.post(url).bearer_auth(bearer).header("Accept", "application/json, text/event-stream").json(body);
    if let Some(sid) = session {
        req = req.header("Mcp-Session-Id", sid);
    }
    let resp = req.send().with_context(|| format!("cannot reach {url}"))?;
    let status = resp.status();
    let sid = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()).map(String::from);
    Ok((status, sid, resp.text().unwrap_or_default()))
}

/// Start a session; its id (if the server uses them).
pub fn initialize(http: &Client, url: &str, bearer: &str) -> Result<Option<String>, CallError> {
    let init = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": {"name": "timesheet", "version": env!("CARGO_PKG_VERSION")}}});
    let (status, sid, _) = post(http, url, bearer, None, &init)?;
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(CallError::Unauthorized);
    }
    if !status.is_success() {
        return Err(anyhow!("the MCP server answered HTTP {status}").into());
    }
    let sid = sid.filter(|s| !s.is_empty());
    let _ = post(http, url, bearer, sid.as_deref(), &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    Ok(sid)
}

/// Call `tool` in a session; the raw response text.
pub fn call(http: &Client, url: &str, bearer: &str, session: Option<&str>, tool: &str, args: Value) -> Result<String, CallError> {
    let body = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    let (status, _, text) = post(http, url, bearer, session, &body)?;
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(CallError::Unauthorized);
    }
    if !status.is_success() {
        return Err(anyhow!("the MCP server answered HTTP {status}").into());
    }
    Ok(text)
}

/// A tool's answer: its text parts, each parsed as JSON when it is.
pub fn tool_result(text: &str) -> Result<Vec<Value>> {
    let v = rpc_body(text)?;
    if let Some(e) = v.get("error") {
        bail!("MCP error: {}", e["message"].as_str().unwrap_or("unknown"));
    }
    let result = &v["result"];
    let texts: Vec<&str> = result["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).collect();
    if result["isError"].as_bool() == Some(true) {
        bail!("{}", texts.join(" ").chars().take(200).collect::<String>());
    }
    let mut out: Vec<Value> = texts.iter().map(|t| serde_json::from_str(t).unwrap_or_else(|_| Value::String(t.to_string()))).collect();
    if let Some(s) = result.get("structuredContent").filter(|s| !s.is_null()) {
        out.insert(0, s.clone());
    }
    Ok(out)
}

// ------------------------------------------------------------------ Simplicate

/// `https://x.simplicate.nl/api/v2` -> `https://x.mcp.simplicate.app/mcp`
pub fn simplicate_url(api_url: &str) -> Result<String> {
    let u = url::Url::parse(api_url).with_context(|| format!("invalid url `{api_url}`"))?;
    let host = u.host_str().unwrap_or_default();
    let name = host.split('.').next().filter(|n| !n.is_empty() && host.contains(".simplicate.")).ok_or_else(|| anyhow!("not a Simplicate url: {api_url}"))?;
    Ok(format!("https://{name}.mcp.simplicate.app/mcp"))
}

/// The employee behind the credentials: (id, name if given), from Simplicate's
/// `identify-current-employee` tool.
pub fn identify_employee(http: &Client, url: &str, bearer: &str) -> Result<(String, Option<String>), CallError> {
    let session = initialize(http, url, bearer)?;
    let text = call(http, url, bearer, session.as_deref(), "identify-current-employee", json!({}))?;
    Ok(parse_employee(&tool_result(&text)?)?)
}

/// The employee id (`employee:…`) and name in a tool answer.
fn parse_employee(parts: &[Value]) -> Result<(String, Option<String>)> {
    fn find<'a>(v: &'a Value, keys: &[&str], want: &dyn Fn(&str) -> bool) -> Option<&'a str> {
        match v {
            Value::Object(m) => keys
                .iter()
                .find_map(|k| m.get(*k).and_then(Value::as_str).filter(|s| want(s)))
                .or_else(|| m.values().find_map(|x| find(x, keys, want))),
            Value::Array(a) => a.iter().find_map(|x| find(x, keys, want)),
            _ => None,
        }
    }
    let is_id = |s: &str| s.starts_with("employee:");
    let id = parts
        .iter()
        .find_map(|p| find(p, &["employee_id", "id"], &is_id))
        .map(String::from)
        // plain text: the first `employee:…` in it
        .or_else(|| {
            parts.iter().filter_map(Value::as_str).find_map(|t| {
                let i = t.find("employee:")?;
                Some(t[i..].chars().take_while(|c| c.is_alphanumeric() || *c == ':').collect())
            })
        })
        .ok_or_else(|| anyhow!("Simplicate didn't say which employee you are: {}", Value::Array(parts.to_vec()).to_string().chars().take(200).collect::<String>()))?;
    let name = parts
        .iter()
        .find_map(|p| find(p, &["name", "employee_name", "full_name", "person_name"], &|s: &str| !s.trim().is_empty() && !is_id(s)))
        .map(String::from);
    Ok((id, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simplicate_mcp_url() {
        assert_eq!(simplicate_url("https://labdigital.simplicate.nl/api/v2").unwrap(), "https://labdigital.mcp.simplicate.app/mcp");
        assert!(simplicate_url("https://example.com/api").is_err());
    }

    #[test]
    fn finds_the_employee_in_answers() {
        let json = |v: Value| vec![v];
        assert_eq!(
            parse_employee(&json(json!({"employee": {"id": "employee:abc123", "name": "Jane Doe"}}))).unwrap(),
            ("employee:abc123".into(), Some("Jane Doe".into()))
        );
        assert_eq!(
            parse_employee(&json(json!({"employee_id": "employee:abc123", "person": {"full_name": "Jane Doe"}}))).unwrap(),
            ("employee:abc123".into(), Some("Jane Doe".into()))
        );
        let text = vec![Value::String("You are Jane Doe (employee:abc123).".into())];
        assert_eq!(parse_employee(&text).unwrap(), ("employee:abc123".into(), None));
        assert!(parse_employee(&json(json!({"nothing": 1}))).is_err());
    }

    #[test]
    fn tool_answers() {
        let ok = json!({"jsonrpc": "2.0", "id": 2, "result": {"content": [{"type": "text", "text": "{\"id\": \"employee:x\"}"}]}}).to_string();
        assert_eq!(tool_result(&format!("event: message\ndata: {ok}\n\n")).unwrap(), vec![json!({"id": "employee:x"})]);
        let err = json!({"jsonrpc": "2.0", "id": 2, "result": {"isError": true, "content": [{"type": "text", "text": "no access"}]}}).to_string();
        assert!(tool_result(&err).unwrap_err().to_string().contains("no access"));
    }
}
