//! Project / service lookup, ported from the python `Client.get_project`,
//! `UI.get_project` and `Client.get_services`.

use crate::api::{Backend, Project, Query, Service};
use crate::config::Config;
use anyhow::Result;
use chrono::NaiveDate;

fn q(pairs: &[(&str, String)]) -> Query {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

fn ymd(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn open_on(p: &Project, date: NaiveDate) -> bool {
    match p.end_date.as_deref().filter(|s| !s.is_empty()) {
        None => true,
        Some(end) => NaiveDate::parse_from_str(end, "%Y-%m-%d").map_or(true, |e| e >= date),
    }
}

fn projects(b: &mut dyn Backend, mut query: Query, date: Option<NaiveDate>) -> Result<Vec<Project>> {
    if let Some(d) = date {
        query.push(("q[start_date][le]".into(), ymd(d)));
    }
    let mut rows = b.projects(&query)?;
    if let Some(d) = date {
        rows.retain(|p| open_on(p, d));
    }
    Ok(dedup(rows))
}

/// Dedup by project number (like the python tool), or id when unnumbered.
fn dedup(mut rows: Vec<Project>) -> Vec<Project> {
    let mut seen = std::collections::HashSet::new();
    rows.retain(|p| seen.insert(if p.project_number.is_empty() { p.id.clone() } else { p.project_number.clone() }));
    rows.sort_by(|a, b| a.project_number.cmp(&b.project_number));
    rows
}

pub fn looks_like_project_number(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 7 && b[3] == b'-' && b.iter().enumerate().all(|(i, c)| i == 3 || c.is_ascii_digit())
}

/// `Client.get_project`: aliases, configured numbers, then searches.
pub fn find_projects(b: &mut dyn Backend, cfg: &Config, key: &str, date: NaiveDate) -> Result<Vec<Project>> {
    let key = key.to_uppercase();
    let key = cfg.aliases.get(&key).cloned().unwrap_or(key);
    if let Some(number) = cfg.project_numbers.get(&key) {
        let rows = projects(b, q(&[("q[project_number]", number.clone())]), None)?;
        if !rows.is_empty() {
            return Ok(rows);
        }
    }
    let attempts: [(Query, Option<NaiveDate>); 4] = [
        (q(&[("q[project_number]", key.clone())]), None),
        (q(&[("q[organization.name]", format!("{key}*"))]), Some(date)),
        (q(&[("q[name]", format!("{key}*"))]), Some(date)),
        (q(&[("q[name]", format!("{key}*"))]), None),
    ];
    for (query, d) in attempts {
        let rows = projects(b, query, d)?;
        if !rows.is_empty() {
            return Ok(rows);
        }
    }
    Ok(vec![])
}

/// Outcome of resolving a tag to candidate projects.
#[derive(Debug)]
pub struct ProjectLookup {
    pub candidates: Vec<Project>,
    /// true when nothing matched and `candidates` is the full open list
    pub fallback: bool,
}

/// `UI.get_project`: tag, then ticket prefix (`ABC-123` -> `ABC`), then all open projects.
pub fn lookup_tag(b: &mut dyn Backend, cfg: &Config, tag: &str, date: NaiveDate) -> Result<ProjectLookup> {
    let mut found = find_projects(b, cfg, tag, date)?;
    if found.is_empty()
        && let Some((prefix, _)) = tag.split_once('-')
        && !looks_like_project_number(tag)
        && !prefix.is_empty()
    {
        found = find_projects(b, cfg, prefix, date)?;
    }
    if !found.is_empty() {
        return Ok(ProjectLookup { candidates: found, fallback: false });
    }
    Ok(ProjectLookup { candidates: open_projects(b, date)?, fallback: true })
}

/// All projects open for hours on `date`.
pub fn open_projects(b: &mut dyn Backend, date: NaiveDate) -> Result<Vec<Project>> {
    projects(b, vec![], Some(date))
}

/// Whether hours can still be written on `s` at `date`.
pub fn service_open(s: &Service, date: NaiveDate) -> bool {
    match s.write_hours_end_date.as_deref().filter(|s| !s.is_empty()) {
        None => true,
        Some(end) => NaiveDate::parse_from_str(end, "%Y-%m-%d").map_or(true, |e| e >= date),
    }
}

/// `Client.get_services`: hour-tracking services of a project, sorted by name.
/// Not filtered by date: callers apply `service_open` for the date at hand.
pub fn services(b: &mut dyn Backend, project_id: &str) -> Result<Vec<Service>> {
    let pid = ("q[project_id]", project_id.to_string());
    let mut rows = b.services(&q(&[("q[track_hours]", "true".into()), pid.clone()]))?;
    if rows.is_empty() {
        rows = b.services(&q(&[pid]))?;
    }
    rows.sort_by_key(|s| s.name.to_lowercase());
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::FakeBackend;

    fn cfg() -> Config {
        let mut c = Config::default();
        c.aliases.insert("RS".into(), "RENSA".into());
        c.project_numbers.insert("TECH".into(), "103-265".into());
        c
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 12).unwrap()
    }

    #[test]
    fn configured_number() {
        let mut b = FakeBackend::demo();
        b.delay = None;
        let r = lookup_tag(&mut b, &cfg(), "tech", today()).unwrap();
        assert_eq!(r.candidates.len(), 1);
        assert_eq!(r.candidates[0].project_number, "103-265");
    }

    #[test]
    fn alias_then_name_search() {
        let mut b = FakeBackend::demo();
        b.delay = None;
        let r = lookup_tag(&mut b, &cfg(), "RS", today()).unwrap();
        assert_eq!(r.candidates[0].name, "Rensa - Development Fase");
        assert!(!r.fallback);
    }

    #[test]
    fn org_search_multiple() {
        let mut b = FakeBackend::demo();
        b.delay = None;
        let r = lookup_tag(&mut b, &cfg(), "acme", today()).unwrap();
        assert_eq!(r.candidates.len(), 2);
    }

    #[test]
    fn ticket_prefix_and_fallback() {
        let mut b = FakeBackend::demo();
        b.delay = None;
        let r = lookup_tag(&mut b, &cfg(), "RENSA-12", today()).unwrap();
        assert_eq!(r.candidates.len(), 1);
        let r = lookup_tag(&mut b, &cfg(), "NOPE", today()).unwrap();
        assert!(r.fallback);
        assert_eq!(r.candidates.len(), 5);
    }

    #[test]
    fn service_open_by_date() {
        let s = Service { write_hours_end_date: Some("2026-11-10".into()), ..Default::default() };
        assert!(service_open(&s, NaiveDate::from_ymd_opt(2026, 11, 10).unwrap()));
        assert!(!service_open(&s, NaiveDate::from_ymd_opt(2026, 11, 11).unwrap()));
        assert!(service_open(&Service::default(), today()));
    }

    #[test]
    fn project_number_shape() {
        assert!(looks_like_project_number("103-265"));
        assert!(!looks_like_project_number("LDI-293"));
    }
}
