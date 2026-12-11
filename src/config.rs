//! Reads the `~/.timesheet` ini file shared with the python implementation.
//!
//! Hand-parsed on purpose: values (api key/secret) must be taken verbatim,
//! without any escape, quote or inline-comment processing.

use anyhow::{Context, Result, bail};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DEFAULT_URL: &str = "https://labdigital.simplicate.nl/api/v2";
const NUMBERS_SECTION: &str = "simplicate.project_numbers";

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Config {
    /// `user=`: no longer needed (Simplicate says who is logged in); still read
    /// from older configs, as a fallback for API keys that can't tell
    pub user: String,
    pub url: String,
    pub key: String,
    pub secret: String,
    /// `auth=oauth`: log in through the browser instead of key/secret
    pub oauth: bool,
    /// TAG -> other TAG (`[simplicate.project_aliases]`)
    pub aliases: HashMap<String, String>,
    /// TAG -> simplicate project number (`[simplicate.project_numbers]`)
    pub project_numbers: HashMap<String, String>,
    /// TICKET -> other TICKET (`[simplicate.tickets]`)
    pub tickets: HashMap<String, String>,
    /// `[jira] url`: None when missing, empty to turn Jira off
    pub jira_url: Option<String>,
    /// `[outlook] client_id`: None when missing, empty to turn the calendar off
    pub outlook_client_id: Option<String>,
    /// `[outlook] tenant`
    pub outlook_tenant: Option<String>,
    /// `[update] url`: where releases are published (None: the default; empty turns updating off)
    pub update_url: Option<String>,
    /// `[update] auto=false`: don't update by itself
    pub update_off: bool,
    /// `[underbooked] flag=true`: flag days under their target (orange today, red when past).
    /// Off unless the file says so.
    pub flag_underbooked: bool,
    /// file this config was read from (None: in-memory, e.g. --demo)
    pub path: Option<PathBuf>,
}

pub fn config_path() -> PathBuf {
    dirs::home_dir().unwrap_or_default().join(".timesheet")
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_path();
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let mut cfg = Self::parse(&text)?;
        cfg.path = Some(path);
        Ok(cfg)
    }

    /// Set `TAG=number` in `[simplicate.project_numbers]`, in memory and on disk.
    pub fn set_project_number(&mut self, tag: &str, number: &str) -> Result<()> {
        let tag = tag.to_uppercase();
        if let Some(path) = &self.path {
            let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
            write_preserving(path, &set_key(&text, NUMBERS_SECTION, &tag, number))?;
        }
        self.project_numbers.insert(tag, number.to_string());
        Ok(())
    }

    /// Set `flag=` in `[underbooked]`, in memory and (when there is a file) on disk.
    pub fn set_flag_underbooked(&mut self, on: bool) -> Result<()> {
        if let Some(path) = &self.path {
            let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
            write_preserving(path, &set_key(&text, "underbooked", "flag", if on { "true" } else { "false" }))?;
        }
        self.flag_underbooked = on;
        Ok(())
    }

    /// Where to look for new releases: `[update] url` (or `TIMESHEET_UPDATE_URL`), the default when
    /// missing, None when `auto=false` or the url is empty.
    pub fn update_base(&self) -> Option<String> {
        if self.update_off {
            return None;
        }
        let url = std::env::var("TIMESHEET_UPDATE_URL").ok().or_else(|| self.update_url.clone());
        match url {
            None => Some(crate::update::DEFAULT_URL.to_string()),
            Some(u) if u.trim().is_empty() => None,
            Some(u) => Some(u),
        }
    }

    /// Jira site for ticket titles: `[jira] url`, the default when missing, None when empty.
    pub fn jira_site(&self) -> Option<&str> {
        match self.jira_url.as_deref() {
            None => Some(crate::jira::DEFAULT_URL),
            Some("") => None,
            Some(u) => Some(u),
        }
    }

    /// Entra tenant and client id for the Outlook calendar; None when turned off.
    pub fn outlook(&self) -> Option<(&str, &str)> {
        let client = match self.outlook_client_id.as_deref() {
            None => crate::calendar::DEFAULT_CLIENT_ID,
            Some("") => return None,
            Some(c) => c,
        };
        let tenant = self.outlook_tenant.as_deref().filter(|t| !t.is_empty()).unwrap_or(crate::calendar::DEFAULT_TENANT);
        Some((tenant, client))
    }

    /// Write the default `[outlook]` tenant and client id when the file has none yet.
    pub fn add_default_outlook(&mut self) -> Result<()> {
        if self.outlook_client_id.is_some() {
            return Ok(());
        }
        if let Some(path) = &self.path {
            let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
            let text = set_key(&text, "outlook", "tenant", crate::calendar::DEFAULT_TENANT);
            write_preserving(path, &set_key(&text, "outlook", "client_id", crate::calendar::DEFAULT_CLIENT_ID))?;
        }
        self.outlook_tenant = Some(crate::calendar::DEFAULT_TENANT.to_string());
        self.outlook_client_id = Some(crate::calendar::DEFAULT_CLIENT_ID.to_string());
        Ok(())
    }

    /// Write `[jira] url=<default>` to the file when it has no Jira url yet.
    pub fn add_default_jira_url(&mut self) -> Result<()> {
        if self.jira_url.is_some() {
            return Ok(());
        }
        if let Some(path) = &self.path {
            let text = std::fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
            write_preserving(path, &set_key(&text, "jira", "url", crate::jira::DEFAULT_URL))?;
        }
        self.jira_url = Some(crate::jira::DEFAULT_URL.to_string());
        Ok(())
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut sections: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let mut current = String::new();
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                current = line[1..line.len() - 1].trim().to_lowercase();
                continue;
            }
            let Some(pos) = line.find(['=', ':']) else {
                continue;
            };
            let (k, v) = (line[..pos].trim(), line[pos + 1..].trim());
            sections
                .entry(current.clone())
                .or_default()
                .push((k.to_string(), v.to_string()));
        }

        let get = |section: &str, key: &str| -> String {
            sections
                .get(section)
                .and_then(|items| items.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case(key)))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        };
        let map = |section: &str, upper_values: bool| -> HashMap<String, String> {
            sections
                .get(section)
                .map(|items| {
                    items
                        .iter()
                        .map(|(k, v)| {
                            let v = if upper_values { v.to_uppercase() } else { v.clone() };
                            (k.to_uppercase(), v)
                        })
                        .collect()
                })
                .unwrap_or_default()
        };

        let cfg = Config {
            user: get("simplicate", "user"),
            url: get("simplicate", "url").trim_end_matches('/').to_string(),
            key: get("simplicate", "key"),
            secret: get("simplicate", "secret"),
            oauth: get("simplicate", "auth").eq_ignore_ascii_case("oauth"),
            aliases: map("simplicate.project_aliases", true),
            project_numbers: map("simplicate.project_numbers", false),
            tickets: map("simplicate.tickets", true),
            jira_url: sections
                .get("jira")
                .and_then(|items| items.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("url")))
                .map(|(_, v)| v.trim_end_matches('/').to_string()),
            outlook_client_id: sections
                .get("outlook")
                .and_then(|items| items.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("client_id")))
                .map(|(_, v)| v.clone()),
            outlook_tenant: sections
                .get("outlook")
                .and_then(|items| items.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("tenant")))
                .map(|(_, v)| v.clone()),
            update_url: sections
                .get("update")
                .and_then(|items| items.iter().rev().find(|(k, _)| k.eq_ignore_ascii_case("url")))
                .map(|(_, v)| v.trim_end_matches('/').to_string()),
            update_off: ["false", "no", "off", "0"].contains(&get("update", "auto").to_lowercase().as_str()),
            flag_underbooked: ["true", "yes", "on", "1"].contains(&get("underbooked", "flag").to_lowercase().as_str()),
            path: None,
        };
        let mut required = vec![("url", &cfg.url)];
        if !cfg.oauth {
            required.extend([("key", &cfg.key), ("secret", &cfg.secret)]);
        }
        for (name, val) in required {
            if val.is_empty() {
                bail!("missing `{name}` in [simplicate] section of {}", config_path().display());
            }
        }
        Ok(cfg)
    }

    /// All tags the config knows about (for completion).
    pub fn known_tags(&self) -> impl Iterator<Item = &String> {
        self.aliases.keys().chain(self.project_numbers.keys())
    }
}

/// Set `key=value` in `[section]`: replaces an existing entry for `key`
/// (case-insensitive; duplicates are dropped), else appends it after the last
/// entry of the section (created at the end of the file when missing).
/// Everything else is left untouched.
pub fn set_key(text: &str, section: &str, key: &str, value: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let header = |l: &str| {
        let t = l.trim();
        (t.starts_with('[') && t.ends_with(']')).then(|| t[1..t.len() - 1].trim().to_lowercase())
    };
    let entry = format!("{key}={value}");
    let Some(start) = lines.iter().position(|l| header(l).as_deref() == Some(section)) else {
        let mut out = text.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        return format!("{out}[{section}]\n{entry}\n");
    };
    // after the last key line of the section (before trailing blanks/comments)
    let end = lines[start + 1..].iter().position(|l| header(l).is_some()).map_or(lines.len(), |i| start + 1 + i);
    let is_key = |l: &str| l.find(['=', ':']).is_some_and(|p| l[..p].trim().eq_ignore_ascii_case(key));
    if let Some(first) = (start + 1..end).find(|&i| is_key(lines[i])) {
        let mut out: Vec<&str> = Vec::with_capacity(lines.len());
        for (i, l) in lines.iter().enumerate() {
            if i == first {
                out.push(&entry);
            } else if !(i > first && i < end && is_key(l)) {
                out.push(l);
            }
        }
        let mut s = out.join("\n");
        s.push('\n');
        return s;
    }
    let last_key = (start + 1..end)
        .rev()
        .find(|&i| {
            let t = lines[i].trim();
            !t.is_empty() && !t.starts_with('#') && !t.starts_with(';')
        })
        .unwrap_or(start);
    let mut out: Vec<&str> = lines[..=last_key].to_vec();
    out.push(&entry);
    out.extend_from_slice(&lines[last_key + 1..]);
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Write `text` to `path` atomically; keeps the file private (it holds secrets).
pub fn write_preserving(path: &Path, text: &str) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).with_context(|| format!("cannot write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path).map(|m| m.permissions().mode() & 0o777).unwrap_or(0o600);
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// How a fresh config authenticates.
pub enum Auth<'a> {
    /// browser login; tokens are kept outside the config
    OAuth,
    Key { key: &'a str, secret: &'a str },
}

/// Contents of a fresh `~/.timesheet`.
pub fn initial_config(url: &str, auth: Auth) -> String {
    let creds = match auth {
        Auth::OAuth => "auth=oauth\n".to_string(),
        Auth::Key { key, secret } => format!("key={key}\nsecret={secret}\n"),
    };
    format!(
        "[simplicate]\nurl={url}\n{creds}\n\
         [simplicate.project_aliases]\n\n\
         [simplicate.project_numbers]\n\n\
         [jira]\nurl={}\n\n\
         [outlook]\ntenant={}\nclient_id={}\n",
        crate::jira::DEFAULT_URL,
        crate::calendar::DEFAULT_TENANT,
        crate::calendar::DEFAULT_CLIENT_ID
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserts_into_existing_section() {
        let text = "[simplicate]\nuser=x\n\n[simplicate.project_numbers]\n# c\nA=1\nB=2\n\n[simplicate.tickets]\n";
        let out = set_key(text, NUMBERS_SECTION, "NEW", "103-001");
        assert_eq!(out, "[simplicate]\nuser=x\n\n[simplicate.project_numbers]\n# c\nA=1\nB=2\nNEW=103-001\n\n[simplicate.tickets]\n");
        // empty section, last in file
        let out = set_key("[simplicate.project_numbers]\n", NUMBERS_SECTION, "X", "1");
        assert_eq!(out, "[simplicate.project_numbers]\nX=1\n");
        // existing key (any case) is replaced, duplicates dropped, other sections untouched
        let text = "[simplicate.project_numbers]\nA=1\nnew = 2\nB=3\nNEW=4\n[simplicate.project_aliases]\nNEW=X\n";
        let out = set_key(text, NUMBERS_SECTION, "NEW", "9");
        assert_eq!(out, "[simplicate.project_numbers]\nA=1\nNEW=9\nB=3\n[simplicate.project_aliases]\nNEW=X\n");
        // missing section
        let out = set_key("[simplicate]\nuser=x\n", NUMBERS_SECTION, "X", "1");
        assert_eq!(out, "[simplicate]\nuser=x\n\n[simplicate.project_numbers]\nX=1\n");
    }

    #[test]
    fn flagging_underbooked_days_is_off_unless_the_file_says_so() {
        let base = initial_config(DEFAULT_URL, Auth::Key { key: "k", secret: "s" });
        assert!(!Config::parse(&base).unwrap().flag_underbooked);
        assert!(Config::parse(&format!("{base}\n[underbooked]\nflag=true\n")).unwrap().flag_underbooked);
        assert!(Config::parse(&format!("{base}\n[underbooked]\nflag = Yes\n")).unwrap().flag_underbooked);
        assert!(!Config::parse(&format!("{base}\n[underbooked]\nflag=false\n")).unwrap().flag_underbooked);
        // setting it keeps the rest of the file and doesn't add a second line
        let dir = std::env::temp_dir().join(format!("timesheet-flag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timesheet");
        std::fs::write(&path, &base).unwrap();
        let mut cfg = Config::parse(&base).unwrap();
        cfg.path = Some(path.clone());
        cfg.set_flag_underbooked(true).unwrap();
        cfg.set_flag_underbooked(false).unwrap();
        cfg.set_flag_underbooked(true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("flag=").count(), 1, "{text}");
        assert!(text.contains("[jira]"), "{text}");
        assert!(Config::parse(&text).unwrap().flag_underbooked);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn initial_config_parses() {
        let text = initial_config(DEFAULT_URL, Auth::Key { key: "k", secret: "s" });
        let cfg = Config::parse(&text).unwrap();
        assert_eq!(cfg.url, DEFAULT_URL);
        assert!(cfg.project_numbers.is_empty());
        let text = set_key(&text, NUMBERS_SECTION, "TECH", "103-265");
        assert_eq!(Config::parse(&text).unwrap().project_numbers["TECH"], "103-265");
    }

    #[test]
    fn add_project_number_writes_file() {
        let dir = std::env::temp_dir().join(format!("timesheet-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timesheet");
        std::fs::write(&path, initial_config(DEFAULT_URL, Auth::Key { key: "k", secret: "s" })).unwrap();
        let mut cfg = Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        cfg.path = Some(path.clone());
        cfg.set_project_number("web", "400-001").unwrap();
        let back = Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(back.project_numbers["WEB"], "400-001");
        // setting it again replaces the line instead of adding a second one
        cfg.set_project_number("WEB", "400-002").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("WEB=").count(), 1, "{text}");
        assert_eq!(Config::parse(&text).unwrap().project_numbers["WEB"], "400-002");
        assert_eq!(back.key, "k");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_sections_verbatim() {
        let cfg = Config::parse(
            "# comment\n[simplicate]\nuser=Jane Doe\nurl=https://x.simplicate.nl/api/v2/\nkey=a#b;c\nsecret= s%3=x \n\n\
             [simplicate.project_aliases]\nlsf=lfs\n[simplicate.project_numbers]\n167=103-278\nTech=103-265\n[simplicate.tickets]\nlabd-1=ldi-2\n",
        )
        .unwrap();
        assert_eq!(cfg.user, "Jane Doe");
        assert_eq!(cfg.url, "https://x.simplicate.nl/api/v2");
        assert_eq!(cfg.key, "a#b;c");
        assert_eq!(cfg.secret, "s%3=x");
        assert_eq!(cfg.aliases["LSF"], "LFS");
        assert_eq!(cfg.project_numbers["167"], "103-278");
        assert_eq!(cfg.project_numbers["TECH"], "103-265");
        assert_eq!(cfg.tickets["LABD-1"], "LDI-2");
    }

    #[test]
    fn missing_credentials_is_error() {
        assert!(Config::parse("[simplicate]\nuser=x\n").is_err());
        assert!(Config::parse("[simplicate]\nuser=x\nurl=https://x\n").is_err());
    }

    #[test]
    fn oauth_needs_no_key() {
        let cfg = Config::parse(&initial_config(DEFAULT_URL, Auth::OAuth)).unwrap();
        assert!(cfg.oauth);
        assert!(cfg.key.is_empty() && cfg.secret.is_empty());
        assert!(!Config::parse("[simplicate]\nuser=x\nurl=https://x\nkey=k\nsecret=s\n").unwrap().oauth);
    }

    #[test]
    fn updates_come_from_the_default_unless_set_or_off() {
        let base = "[simplicate]\nuser=x\nurl=https://x\nauth=oauth\n";
        let default = Some(crate::update::DEFAULT_URL.to_string());
        assert_eq!(Config::parse(base).unwrap().update_base(), default);
        let other = Config::parse(&format!("{base}[update]\nurl=https://example.org/releases/\n")).unwrap();
        assert_eq!(other.update_base().as_deref(), Some("https://example.org/releases"));
        for off in ["auto=false", "auto=off", "auto=0", "url="] {
            assert_eq!(Config::parse(&format!("{base}[update]\n{off}\n")).unwrap().update_base(), None, "{off}");
        }
        assert_eq!(Config::parse(&format!("{base}[update]\nauto=true\n")).unwrap().update_base(), default);
    }

    #[test]
    fn jira_url_default_and_off() {
        let fresh = Config::parse(&initial_config(DEFAULT_URL, Auth::OAuth)).unwrap();
        assert_eq!(fresh.jira_url.as_deref(), Some(crate::jira::DEFAULT_URL));
        let base = "[simplicate]\nuser=x\nurl=https://x\nauth=oauth\n";
        let missing = Config::parse(base).unwrap();
        assert_eq!(missing.jira_url, None);
        assert_eq!(missing.jira_site(), Some(crate::jira::DEFAULT_URL));
        let off = Config::parse(&format!("{base}[jira]\nurl=\n")).unwrap();
        assert_eq!(off.jira_site(), None);
        let other = Config::parse(&format!("{base}[jira]\nurl=https://acme.atlassian.net/\n")).unwrap();
        assert_eq!(other.jira_site(), Some("https://acme.atlassian.net"));
    }

    #[test]
    fn outlook_defaults_and_off() {
        let fresh = Config::parse(&initial_config(DEFAULT_URL, Auth::OAuth)).unwrap();
        assert_eq!(fresh.outlook(), Some((crate::calendar::DEFAULT_TENANT, crate::calendar::DEFAULT_CLIENT_ID)));
        let base = "[simplicate]\nuser=x\nurl=https://x\nauth=oauth\n";
        assert_eq!(Config::parse(base).unwrap().outlook(), Some((crate::calendar::DEFAULT_TENANT, crate::calendar::DEFAULT_CLIENT_ID)));
        assert_eq!(Config::parse(&format!("{base}[outlook]\nclient_id=\n")).unwrap().outlook(), None);
        let own = Config::parse(&format!("{base}[outlook]\ntenant=t\nclient_id=c\n")).unwrap();
        assert_eq!(own.outlook(), Some(("t", "c")));

        let dir = std::env::temp_dir().join(format!("timesheet-outlook-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timesheet");
        std::fs::write(&path, base).unwrap();
        let mut cfg = Config::parse(base).unwrap();
        cfg.path = Some(path.clone());
        cfg.add_default_outlook().unwrap();
        cfg.add_default_outlook().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("[outlook]").count(), 1, "{text}");
        assert_eq!(Config::parse(&text).unwrap().outlook(), Some((crate::calendar::DEFAULT_TENANT, crate::calendar::DEFAULT_CLIENT_ID)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn default_jira_url_is_added_once() {
        let dir = std::env::temp_dir().join(format!("timesheet-jira-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("timesheet");
        let base = "[simplicate]\nuser=x\nurl=https://x\nauth=oauth\n\n[simplicate.project_numbers]\nA=1\n";
        std::fs::write(&path, base).unwrap();
        let mut cfg = Config::parse(base).unwrap();
        cfg.path = Some(path.clone());
        cfg.add_default_jira_url().unwrap();
        cfg.add_default_jira_url().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, format!("{base}\n[jira]\nurl={}\n", crate::jira::DEFAULT_URL));
        // an explicit empty url (Jira off) is left alone
        let mut off = Config::parse(&format!("{base}[jira]\nurl=\n")).unwrap();
        off.path = Some(path.clone());
        off.add_default_jira_url().unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
