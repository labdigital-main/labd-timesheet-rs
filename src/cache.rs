//! Persistent memory of tag -> project/service/hourtype choices, plus
//! statistics derived from the user's recent hours.

use crate::api::{Hour, HourType, Named, Project};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TagMemo {
    pub project: Project,
    #[serde(default)]
    pub service: Option<Named>,
    #[serde(default)]
    pub hourtype: Option<HourType>,
    #[serde(default)]
    pub billable: Option<bool>,
    #[serde(default)]
    pub summary: String,
    /// unix seconds of last use (seeded entries: date of the hour row)
    #[serde(default)]
    pub used: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Cache {
    #[serde(default)]
    pub tags: BTreeMap<String, TagMemo>,
    /// project id -> last used service id
    #[serde(default)]
    pub project_service: HashMap<String, String>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Cache {
    pub fn default_path() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".cache"))
            .join("timesheet-rs")
            .join("cache.json")
    }

    pub fn load(path: Option<PathBuf>) -> Self {
        let mut cache: Cache = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        cache.path = path;
        cache.fold_tickets();
        cache
    }

    /// Ticket tags (`ABC-123`) are remembered under their prefix (`ABC`): fold
    /// entries older versions kept per ticket into it (the most recent wins;
    /// a ticket's note isn't carried over).
    pub fn fold_tickets(&mut self) {
        let tickets: Vec<String> = self.tags.keys().filter(|t| crate::jira::split_ticket(t).is_some()).cloned().collect();
        for t in tickets {
            let Some(mut memo) = self.tags.remove(&t) else { continue };
            let Some((prefix, _)) = crate::jira::split_ticket(&t) else { continue };
            match self.tags.get(&prefix) {
                Some(have) if have.used >= memo.used => {}
                have => {
                    memo.summary = have.map(|h| h.summary.clone()).unwrap_or_default();
                    self.tags.insert(prefix, memo);
                }
            }
        }
    }

    pub fn save(&self) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, text).is_ok() {
                let _ = std::fs::rename(tmp, path);
            }
        }
    }

    /// Stop persisting (dry-run).
    pub fn detach(&mut self) {
        self.path = None;
    }

    pub fn forget(&mut self, tag: &str) {
        self.tags.remove(tag);
    }

    /// Learn tags from `[TAG] summary` notes in history (newest wins) for
    /// tags we don't know yet.
    pub fn seed(&mut self, history: &[Hour]) {
        let mut rows: Vec<&Hour> = history.iter().filter(|h| !h.is_leave()).collect();
        rows.sort_by(|a, b| b.start_date.cmp(&a.start_date));
        for h in rows {
            let Some((tag, summary)) = h.tag_and_summary() else { continue };
            // tickets are remembered under their prefix, without the ticket's note
            let (tag, summary) = match crate::jira::split_ticket(&tag) {
                Some((prefix, _)) => (prefix, String::new()),
                None => (tag, summary),
            };
            if self.tags.contains_key(&tag) {
                continue;
            }
            let Some(p) = &h.project else { continue };
            let used = h
                .date()
                .and_then(|d| d.and_hms_opt(12, 0, 0))
                .map(|d| d.and_utc().timestamp())
                .unwrap_or(0);
            self.tags.insert(
                tag,
                TagMemo {
                    project: Project { id: p.id.clone(), name: p.name.clone(), ..Default::default() },
                    service: h.projectservice.clone(),
                    hourtype: h.hourtype.clone(),
                    billable: h.billable,
                    summary,
                    used,
                },
            );
        }
    }

    /// Known tags, most recently used first.
    pub fn tags_by_recency(&self) -> Vec<&String> {
        let mut v: Vec<(&String, &TagMemo)> = self.tags.iter().collect();
        v.sort_by(|a, b| b.1.used.cmp(&a.1.used).then(a.0.cmp(b.0)));
        v.into_iter().map(|(k, _)| k).collect()
    }
}

/// How often the user booked which hour type, from recent history.
#[derive(Debug, Default)]
pub struct Stats {
    pub by_service: HashMap<String, HashMap<String, usize>>,
    pub global: HashMap<String, usize>,
    /// project ids, most recent first
    pub recent_projects: Vec<String>,
}

impl Stats {
    pub fn from_history(history: &[Hour]) -> Self {
        let mut s = Stats::default();
        let mut rows: Vec<&Hour> = history.iter().filter(|h| !h.is_leave()).collect();
        rows.sort_by(|a, b| b.start_date.cmp(&a.start_date));
        for h in rows {
            if let Some(t) = &h.hourtype {
                *s.global.entry(t.id.clone()).or_default() += 1;
                if let Some(svc) = &h.projectservice {
                    *s.by_service.entry(svc.id.clone()).or_default().entry(t.id.clone()).or_default() += 1;
                }
            }
            if let Some(p) = &h.project
                && !s.recent_projects.contains(&p.id)
            {
                s.recent_projects.push(p.id.clone());
            }
        }
        s
    }

    /// Most used hour type among `candidates` (ids), service-specific first.
    pub fn favourite_type<'a>(&self, service_id: &str, candidates: &[&'a str]) -> Option<&'a str> {
        let best = |counts: &HashMap<String, usize>| {
            candidates
                .iter()
                .filter_map(|c| counts.get(*c).map(|n| (*n, *c)))
                .max_by_key(|(n, _)| *n)
                .map(|(_, c)| c)
        };
        self.by_service.get(service_id).and_then(best).or_else(|| best(&self.global))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FakeBackend;

    #[test]
    fn seeds_from_notes() {
        let fake = FakeBackend::demo();
        let mut c = Cache::default();
        c.seed(&fake.hours);
        let m = &c.tags["RENSA"];
        assert_eq!(m.project.id, "project:rensa");
        assert_eq!(m.service.as_ref().unwrap().id, "service:rensa-dev");
        assert_eq!(m.summary, "api work");
        assert_eq!(c.tags_by_recency()[0], "RENSA");
    }

    #[test]
    fn tickets_are_remembered_under_their_prefix() {
        let memo = |pid: &str, summary: &str, used: i64| TagMemo {
            project: Project { id: pid.into(), ..Default::default() },
            summary: summary.into(),
            used,
            ..Default::default()
        };
        let mut c = Cache::default();
        c.tags.insert("ABC".into(), memo("p:old", "abc note", 1));
        c.tags.insert("ABC-1".into(), memo("p:new", "ticket 1 note", 5));
        c.tags.insert("ABC-2".into(), memo("p:older", "ticket 2 note", 3));
        c.tags.insert("XYZ-9".into(), memo("p:x", "ticket 9 note", 2));
        c.tags.insert("103-265".into(), memo("p:n", "", 1));
        c.fold_tickets();
        let mut keys: Vec<&String> = c.tags.keys().collect();
        keys.sort();
        assert_eq!(keys, ["103-265", "ABC", "XYZ"]);
        assert_eq!((c.tags["ABC"].project.id.as_str(), c.tags["ABC"].summary.as_str()), ("p:new", "abc note"));
        assert_eq!((c.tags["XYZ"].project.id.as_str(), c.tags["XYZ"].summary.as_str()), ("p:x", ""));
    }

    #[test]
    fn favourite_type() {
        let fake = FakeBackend::demo();
        let s = Stats::from_history(&fake.hours);
        assert_eq!(s.favourite_type("service:none", &["hourstype:fe", "hourstype:be"]), Some("hourstype:be"));
        assert_eq!(s.favourite_type("service:none", &["hourstype:ops"]), None);
    }
}
