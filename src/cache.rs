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
        cache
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
    fn favourite_type() {
        let fake = FakeBackend::demo();
        let s = Stats::from_history(&fake.hours);
        assert_eq!(s.favourite_type("service:none", &["hourstype:fe", "hourstype:be"]), Some("hourstype:be"));
        assert_eq!(s.favourite_type("service:none", &["hourstype:ops"]), None);
    }
}
