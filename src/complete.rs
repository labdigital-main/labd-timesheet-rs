//! Auto-completion in the input line.
//!
//! While typing the first token the dropdown offers:
//! - known tags (remembered or configured), matched on tag and project name;
//! - open Simplicate projects, matched on number, name and organisation.
//!   Accepting a project binds it to the typed tag (or reuses an existing
//!   tag for that project).
//!
//! After a `/` (`tag/service`) it offers the services of the tag's project.

use crate::api::{Project, Service};
use crate::app::{App, Mode};
use crate::resolve::{ProjectLookup, service_open};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use std::collections::HashSet;

pub const MAX_ITEMS: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Tag,
    Project,
    Service,
}

#[derive(Debug, Clone)]
pub struct Completion {
    pub kind: Kind,
    pub label: String,
    pub detail: String,
    pub billable: Option<bool>,
    /// replacement for the first token
    pub insert: String,
    /// project to bind to the inserted tag
    pub bind: Option<Project>,
}

/// `Hosting & Support` -> `hosting-support`
pub fn slug(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// Services matching a `tag/query`: exact slug, else prefix, else substring,
/// else fuzzy. Several results means a real choice.
pub fn match_services(list: &[Service], query: &str) -> Vec<Service> {
    let q = slug(query);
    if q.is_empty() {
        return list.to_vec();
    }
    let by = |f: &dyn Fn(&str) -> bool| -> Vec<Service> { list.iter().filter(|s| f(&slug(&s.name))).cloned().collect() };
    for found in [by(&|n| n == q), by(&|n| n.starts_with(&q)), by(&|n| n.contains(&q))] {
        if !found.is_empty() {
            return found;
        }
    }
    let m = SkimMatcherV2::default().ignore_case();
    list.iter().filter(|s| m.fuzzy_match(&s.name, query).is_some()).cloned().collect()
}

impl App {
    /// First token of the input as (start, end, text), in chars.
    pub fn first_token(&self) -> Option<(usize, usize, String)> {
        let chars: Vec<char> = self.input.text().chars().collect();
        let start = chars.iter().position(|c| !c.is_whitespace())?;
        let end = chars[start..].iter().position(|c| c.is_whitespace()).map_or(chars.len(), |i| start + i);
        Some((start, end, chars[start..end].iter().collect()))
    }

    /// Project id a tag currently resolves to without asking.
    pub fn project_id_for_tag(&self, tag: &str) -> Option<String> {
        if let Some(m) = self.memo(tag) {
            return Some(m.project.id.clone());
        }
        self.lookups
            .get(tag)
            .filter(|lk| !lk.fallback && lk.candidates.len() == 1)
            .map(|lk| lk.candidates[0].id.clone())
    }

    /// Services of the tag's project that can take hours on the selected date.
    pub fn open_services_for_tag(&self, tag: &str) -> Option<Vec<Service>> {
        let pid = self.project_id_for_tag(tag)?;
        let all = self.services.get(&pid)?;
        Some(all.iter().filter(|s| !s.hour_types.is_empty() && service_open(s, self.date)).cloned().collect())
    }

    /// Current dropdown items (empty = hidden).
    pub fn dropdown(&self) -> Vec<Completion> {
        if !matches!(self.mode, Mode::Normal) || self.draft.is_some() {
            return vec![];
        }
        let Some((start, end, tok)) = self.first_token() else { return vec![] };
        let cur = self.input.cursor();
        if cur < start || cur > end || self.dd_dismissed.as_deref() == Some(tok.as_str()) {
            return vec![];
        }
        match tok.split_once('/') {
            Some((tag, q)) => self.service_completions(tag, q),
            None => self.tag_completions(&tok),
        }
    }

    fn tag_detail(&self, tag: &str) -> String {
        if let Some(m) = self.memo(tag) {
            let svc = m.service.as_ref().map(|s| format!(" › {}", s.name)).unwrap_or_default();
            return format!("{}{svc}", m.project.name);
        }
        if let Some(n) = self.configured_number(tag) {
            let name = self
                .open_projects
                .iter()
                .find(|p| p.project_number == *n)
                .map(|p| format!(" {}", p.name))
                .unwrap_or_default();
            return format!("{n}{name}");
        }
        String::new()
    }

    fn tag_completions(&self, tok: &str) -> Vec<Completion> {
        let bang = if tok.ends_with('!') { "!" } else { "" };
        let q = tok.trim_end_matches('!').to_uppercase();
        // a complete ticket (`abc-123`) is what the user means: nothing to complete
        if q.is_empty() || crate::jira::ticket_key(&q).is_some() {
            return vec![];
        }
        let m = SkimMatcherV2::default().ignore_case();

        // known tags: exact, then prefix (most recent first), then fuzzy on tag + project
        let mut tags: Vec<String> = self.cache.tags_by_recency().into_iter().cloned().collect();
        let mut cfg_tags: Vec<&String> = self.cfg.known_tags().collect();
        cfg_tags.sort();
        for t in cfg_tags {
            if !tags.contains(t) {
                tags.push(t.clone());
            }
        }
        // exact, prefix (most recent first), then project name containing the text;
        // fuzzy only when nothing contains it
        let ql = q.to_lowercase();
        let mut scored: Vec<((u8, i64, usize), &String)> = tags
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                if *t == q {
                    Some(((0, 0, i), t))
                } else if t.starts_with(&q) {
                    Some(((1, 0, i), t))
                } else if q.len() >= 2 && self.tag_detail(t).to_lowercase().contains(&ql) {
                    Some(((2, 0, i), t))
                } else {
                    None
                }
            })
            .collect();
        if scored.is_empty() && q.len() >= 3 {
            scored = tags
                .iter()
                .enumerate()
                .filter_map(|(i, t)| m.fuzzy_match(&format!("{t} {}", self.tag_detail(t)), &ql).map(|s| ((3, -s, i), t)))
                .collect();
        }
        scored.sort_by_key(|(k, _)| *k);

        let mut out = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (_, t) in scored.into_iter().take(6) {
            if let Some(pid) = self.tag_project_hint(t) {
                seen.insert(pid);
            }
            out.push(Completion {
                kind: Kind::Tag,
                label: t.clone(),
                detail: self.tag_detail(t),
                billable: self.memo(t).and_then(|m| m.billable),
                insert: format!("{}{bang}", t.to_lowercase()),
                bind: None,
            });
        }

        // open projects: containing the text (recently used first), else fuzzy
        if q.len() >= 2 {
            let rank = |p: &Project| self.stats.recent_projects.iter().position(|r| *r == p.id).unwrap_or(usize::MAX);
            let candidates = self.open_projects.iter().filter(|p| !seen.contains(&p.id));
            let mut projects: Vec<((usize, i64), &Project)> = candidates
                .clone()
                .filter(|p| format!("{} {} {}", p.project_number, p.name, p.org()).to_lowercase().contains(&ql))
                .map(|p| ((rank(p), 0), p))
                .collect();
            if projects.is_empty() && out.is_empty() && q.len() >= 3 {
                projects = candidates
                    .filter_map(|p| {
                        m.fuzzy_match(&format!("{} {} {}", p.project_number, p.name, p.org()), &ql)
                            .map(|s| ((usize::MAX, -s), p))
                    })
                    .collect();
            }
            projects.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.project_number.cmp(&b.1.project_number)));
            for (_, p) in projects.into_iter().take(MAX_ITEMS.saturating_sub(out.len())) {
                // reuse a tag that already points at this project, else the typed
                // word (or the project number when the word is taken) for it
                let (tag, bind) = match self.existing_tag_for(p) {
                    Some(t) => (t, None),
                    None if !self.known_tag(&q) => (q.clone(), Some(p.clone())),
                    None => (p.project_number.clone(), Some(p.clone())),
                };
                out.push(Completion {
                    kind: Kind::Project,
                    label: format!("{}  {}", p.project_number, p.name),
                    detail: format!("{} · as {}", p.org(), tag.to_lowercase()),
                    billable: None,
                    insert: format!("{}{bang}", tag.to_lowercase()),
                    bind,
                });
            }
        }
        out
    }

    fn known_tag(&self, tag: &str) -> bool {
        self.cache.tags.contains_key(tag) || self.cfg.aliases.contains_key(tag) || self.cfg.project_numbers.contains_key(tag)
    }

    /// Project id a tag points at, also via configured numbers (for de-duplication).
    fn tag_project_hint(&self, tag: &str) -> Option<String> {
        self.project_id_for_tag(tag).or_else(|| {
            let n = self.configured_number(tag)?;
            self.open_projects.iter().find(|p| p.project_number == *n).map(|p| p.id.clone())
        })
    }

    fn service_completions(&self, tag_part: &str, q: &str) -> Vec<Completion> {
        let tag = resolve_tag(tag_part);
        let Some(list) = self.open_services_for_tag(&tag) else { return vec![] };
        let current = self.memo(&tag).and_then(|m| m.service.as_ref().map(|s| s.id.clone()));
        let mut found = if q.trim_end_matches('!').is_empty() { list } else { match_services(&list, q.trim_end_matches('!')) };
        // the remembered service first
        found.sort_by_key(|s| (Some(&s.id) != current.as_ref(), s.name.to_lowercase()));
        found
            .into_iter()
            .take(MAX_ITEMS)
            .map(|s| Completion {
                kind: Kind::Service,
                detail: s.hour_types.iter().map(|t| t.hourstype.label.as_str()).collect::<Vec<_>>().join(", "),
                billable: Some(s.hour_types.iter().any(|t| t.billable.unwrap_or(false))),
                insert: format!("{tag_part}/{}", slug(&s.name)),
                label: s.name,
                bind: None,
            })
            .collect()
    }

    /// Replace the first token with the completion; a new project is bound to
    /// the inserted tag (saved to the config once an entry is logged).
    pub fn accept(&mut self, c: Completion) {
        let Some((start, end, _)) = self.first_token() else { return };
        self.dd_sel = None;
        if let Some(p) = c.bind {
            let tag = c.insert.trim_end_matches('!').to_uppercase();
            self.bound_tags.insert(tag.clone());
            self.lookups.insert(tag, ProjectLookup { candidates: vec![p], fallback: false });
        }
        self.input.replace_range(start, end, &c.insert);
        if self.input.peek().is_some_and(char::is_whitespace) {
            self.input.right();
        } else {
            self.input.insert(' ');
        }
        self.prefetch();
    }
}


/// Tag a dropdown token resolves through: `abc-123!` -> `ABC`, `tech` -> `TECH`.
pub fn resolve_tag(token: &str) -> String {
    let tag = token.trim_end_matches('!').to_uppercase();
    crate::jira::split_ticket(&tag).map(|(prefix, _)| prefix).unwrap_or(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn svc(id: &str, name: &str) -> Service {
        Service { id: id.into(), name: name.into(), ..Default::default() }
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Hosting & Support"), "hosting-support");
        assert_eq!(slug("  7% Korting "), "7-korting");
        assert_eq!(slug("Maandelijkse vaste updates en upgrades"), "maandelijkse-vaste-updates-en-upgrades");
    }

    #[test]
    fn matching_services() {
        let list = vec![svc("a", "Development"), svc("b", "Dev ops"), svc("c", "Hosting & support")];
        assert_eq!(match_services(&list, "development").len(), 1); // exact beats prefix
        assert_eq!(match_services(&list, "dev").len(), 2); // real choice
        assert_eq!(match_services(&list, "support")[0].id, "c"); // substring
        assert_eq!(match_services(&list, "hsup")[0].id, "c"); // fuzzy
        assert!(match_services(&list, "zzz").is_empty());
    }
}
