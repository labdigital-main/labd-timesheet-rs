//! What the user chose in the app, kept in `~/.config/timesheet-rs/settings.json`:
//! the language, the work week, whether underbooked days are flagged, and the days whose
//! underbooking was dismissed.
//! Every field has a default, so older files (and a missing one) still load.

use crate::i18n::Choice;
use chrono::{Datelike, NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// Hours in a normal workday: the default for every weekday of the work week.
pub const DAY_TARGET: f64 = 8.0;

/// Hours expected on Monday to Friday (Saturday and Sunday: none).
pub type WorkWeek = [f64; 5];

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default)]
    pub language: Choice,
    /// the work week from a Monday onwards, until the next entry; before the first one (and
    /// when empty): [`DAY_TARGET`] on every weekday
    #[serde(default)]
    pub work_weeks: BTreeMap<NaiveDate, WorkWeek>,
    /// the time a working day starts: entries are booked from there, one after the other
    #[serde(default = "default_day_start")]
    pub day_start: NaiveTime,
    /// past days that may stay underbooked without being flagged
    #[serde(default)]
    pub dismissed: BTreeSet<NaiveDate>,
}

/// 8:30
pub fn default_day_start() -> NaiveTime {
    NaiveTime::from_hms_opt(8, 30, 0).expect("a valid time")
}

impl Default for Settings {
    fn default() -> Self {
        Settings { language: Choice::default(), work_weeks: BTreeMap::new(), day_start: default_day_start(), dismissed: BTreeSet::new() }
    }
}

/// The work week in force on a day.
pub fn work_week_on(weeks: &BTreeMap<NaiveDate, WorkWeek>, d: NaiveDate) -> WorkWeek {
    weeks.range(..=d).next_back().map_or([DAY_TARGET; 5], |(_, w)| *w)
}

fn path() -> PathBuf {
    crate::oauth::Session::path_named("settings.json")
}

/// The saved settings (the defaults when there are none, or they can't be read).
pub fn load() -> Settings {
    std::fs::read_to_string(path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Change one thing and save, keeping everything else as it is on disk. A file that is there
/// but can't be read (edited by hand, say) is left alone, not overwritten with the defaults.
pub fn update(change: impl FnOnce(&mut Settings)) -> anyhow::Result<()> {
    update_at(&path(), change)
}

fn update_at(path: &std::path::Path, change: impl FnOnce(&mut Settings)) -> anyhow::Result<()> {
    let mut s = match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{} can't be read, so it is left as it is: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(anyhow::anyhow!("cannot read {}: {e}", path.display())),
    };
    change(&mut s);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&s)?)?;
    Ok(())
}

/// The week as typed: `8 8 8 8 0`, `7:30 8 8 8 6`, or one number for the whole
/// week (`36`: spread evenly over Monday to Friday).
pub fn parse_work_week(text: &str) -> Result<WorkWeek, String> {
    let tokens: Vec<&str> = text.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()).collect();
    let bad = |t: &str| crate::t!("workweek.error_value", value = t);
    let hours = |t: &str, max: f64| -> Result<f64, String> {
        let (h, m) = t.split_once(':').unwrap_or((t, "0"));
        let digits = |s: &str| !s.is_empty() && s.len() <= 3 && s.chars().all(|c| c.is_ascii_digit());
        if !digits(h) || !digits(m) {
            return Err(bad(t));
        }
        let (h, m): (f64, f64) = (h.parse().map_err(|_| bad(t))?, m.parse().map_err(|_| bad(t))?);
        let v = h + m / 60.0;
        if m >= 60.0 || v > max { Err(bad(t)) } else { Ok(v) }
    };
    let week = match tokens.as_slice() {
        [one] => [hours(one, 24.0 * 5.0)? / 5.0; 5],
        [a, b, c, d, e] => [hours(a, 24.0)?, hours(b, 24.0)?, hours(c, 24.0)?, hours(d, 24.0)?, hours(e, 24.0)?],
        _ => return Err(crate::t!("workweek.error_count")),
    };
    if week.iter().all(|h| *h == 0.0) {
        return Err(crate::t!("workweek.error_none"));
    }
    Ok(week)
}

/// What the work week line asks for.
#[derive(Debug, PartialEq)]
pub struct WorkWeekLine {
    pub week: WorkWeek,
    /// the day it starts to apply from (`15-1-2027`: day first, or `2027-01-15`)
    pub start: Option<NaiveDate>,
    /// the time a day starts (`@8:30`, or `@9`)
    pub day_start: Option<NaiveTime>,
}

/// The week, then optionally a start date and the time a day starts, in either order:
/// `8 8 8 8 0`, `8 8 8 8 0 15-1-2027`, `8 8 8 8 0 @9:00`, `8 8 8 8 0 15-1-2027 @9:00`.
pub fn parse_work_week_from(text: &str) -> Result<WorkWeekLine, String> {
    let mut parts: Vec<&str> = text.split(|c: char| c.is_whitespace() || c == ',').filter(|t| !t.is_empty()).collect();
    let (mut start, mut day_start) = (None, None);
    // peel the optional parts off the end (a date has a - or /, a time starts with @)
    while let Some(last) = parts.last().copied() {
        if let Some(time) = last.strip_prefix('@') {
            if day_start.is_some() {
                break;
            }
            day_start = Some(parse_time(time).ok_or_else(|| crate::t!("workweek.error_time", value = last))?);
        } else if last.contains(['-', '/']) {
            if start.is_some() {
                break;
            }
            // a short year (`15-1-27`) is a typo, not the year 27
            start = Some(
                ["%Y-%m-%d", "%d-%m-%Y", "%d/%m/%Y"]
                    .iter()
                    .find_map(|f| NaiveDate::parse_from_str(last, f).ok().filter(|d| (2000..=2100).contains(&d.year())))
                    .ok_or_else(|| crate::t!("workweek.error_date", value = last))?,
            );
        } else {
            break;
        }
        parts.pop();
    }
    Ok(WorkWeekLine { week: parse_work_week(&parts.join(" "))?, start, day_start })
}

/// `8:30`, `08:30` or `9`: hours 0 to 23, minutes 0 to 59.
fn parse_time(text: &str) -> Option<NaiveTime> {
    let (h, m) = text.split_once(':').unwrap_or((text, "0"));
    let digits = |s: &str| !s.is_empty() && s.len() <= 2 && s.chars().all(|c| c.is_ascii_digit());
    if !digits(h) || !digits(m) {
        return None;
    }
    NaiveTime::from_hms_opt(h.parse().ok()?, m.parse().ok()?, 0)
}

/// A start time the way the popup shows it: `8:30`.
pub fn format_time(t: NaiveTime) -> String {
    t.format("%-H:%M").to_string()
}

/// A week the way the popup shows it: `8 8 8 8 0`, `7:30 8 8 8 6`.
pub fn format_work_week(week: &WorkWeek) -> String {
    week.iter().map(|h| format_hours(*h)).collect::<Vec<_>>().join(" ")
}

fn format_hours(h: f64) -> String {
    let minutes = (h * 60.0).round() as u32;
    if minutes.is_multiple_of(60) { (minutes / 60).to_string() } else { format!("{}:{:02}", minutes / 60, minutes % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_files_still_load() {
        let s: Settings = serde_json::from_str(r#"{"language":"nl"}"#).unwrap();
        assert_eq!(work_week_on(&s.work_weeks, NaiveDate::from_ymd_opt(2026, 11, 26).unwrap()), [8.0; 5]);
        assert!(s.dismissed.is_empty());
        assert_eq!(s.day_start, NaiveTime::from_hms_opt(8, 30, 0).unwrap(), "a day starts at 8:30 unless set");
        assert_eq!(serde_json::from_str::<Settings>("{}").unwrap(), Settings::default());
        // flagging used to be kept here: the old key is ignored
        assert_eq!(serde_json::from_str::<Settings>(r#"{"flag_underbooked":false}"#).unwrap(), Settings::default());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_overwritten() {
        let dir = std::env::temp_dir().join(format!("timesheet-settings-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        // a hand edit gone wrong: four numbers for a week
        let broken = r#"{"language":"nl","work_weeks":{"2026-11-23":[8,8,8,8]}}"#;
        std::fs::write(&path, broken).unwrap();
        assert!(update_at(&path, |s| s.language = Choice::default()).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken, "left as it was");
        // no file yet: made
        std::fs::remove_file(&path).unwrap();
        update_at(&path, |s| s.dismissed.insert(NaiveDate::from_ymd_opt(2026, 11, 26).unwrap()).then_some(()).unwrap()).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&std::fs::read_to_string(&path).unwrap()).unwrap().dismissed.len(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn roundtrip() {
        let mut s = Settings::default();
        s.work_weeks.insert(NaiveDate::from_ymd_opt(2026, 11, 23).unwrap(), [8.0, 8.0, 8.0, 8.0, 0.0]);
        s.dismissed.insert(NaiveDate::from_ymd_opt(2026, 11, 26).unwrap());
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn the_work_week_changes_over_time() {
        let d = |m, n| NaiveDate::from_ymd_opt(2027, m, n).unwrap();
        let weeks = BTreeMap::from([(d(1, 4), [8.0, 8.0, 8.0, 8.0, 0.0]), (d(6, 7), [8.0; 5])]);
        assert_eq!(work_week_on(&weeks, d(1, 4))[4], 0.0, "from its Monday");
        assert_eq!(work_week_on(&weeks, d(1, 1))[4], 8.0, "before the first one: the default");
        assert_eq!(work_week_on(&weeks, d(6, 6))[4], 0.0, "until the next one");
        assert_eq!(work_week_on(&weeks, d(6, 7))[4], 8.0);
        assert_eq!(work_week_on(&BTreeMap::new(), d(1, 1)), [8.0; 5]);
    }

    #[test]
    fn parses_a_week() {
        assert_eq!(parse_work_week("8 8 8 8 0").unwrap(), [8.0, 8.0, 8.0, 8.0, 0.0]);
        assert_eq!(parse_work_week("7:30, 8, 8 8 6").unwrap(), [7.5, 8.0, 8.0, 8.0, 6.0]);
        assert_eq!(parse_work_week("40").unwrap(), [8.0; 5]);
        assert_eq!(parse_work_week("36").unwrap(), [7.2; 5]);
    }

    #[test]
    fn a_start_date_may_follow() {
        let d = |y, m, n| NaiveDate::from_ymd_opt(y, m, n).unwrap();
        let line = |text| parse_work_week_from(text).unwrap();
        assert_eq!(line("8 8 8 8 0"), WorkWeekLine { week: [8.0, 8.0, 8.0, 8.0, 0.0], start: None, day_start: None });
        assert_eq!(line("8 8 8 8 0 15-1-2027").start, Some(d(2027, 1, 15)));
        assert_eq!(line("8 8 8 8 0 2027-01-15").start, Some(d(2027, 1, 15)));
        let (nine, half) = (NaiveTime::from_hms_opt(9, 0, 0).unwrap(), NaiveTime::from_hms_opt(8, 30, 0).unwrap());
        assert_eq!(line("36, 1/2/2027"), WorkWeekLine { week: [7.2; 5], start: Some(d(2027, 2, 1)), day_start: None });
        // the time a day starts, with or without a date, in either order
        assert_eq!(line("8 8 8 8 0 @9").day_start, Some(nine));
        assert_eq!(line("8 8 8 8 0 @08:30").day_start, Some(half));
        let both = line("8 8 8 8 0 15-1-2027 @9:00");
        assert_eq!((both.start, both.day_start), (Some(d(2027, 1, 15)), Some(nine)));
        let both = line("8 8 8 8 0 @9:00 15-1-2027");
        assert_eq!((both.start, both.day_start), (Some(d(2027, 1, 15)), Some(nine)));
        for bad in ["8 8 8 8 0 @", "8 8 8 8 0 @25", "8 8 8 8 0 @8:75", "8 8 8 8 0 @soon", "8 8 8 8 0 @9 @10"] {
            assert!(parse_work_week_from(bad).is_err(), "{bad:?}");
        }
        for bad in ["8 8 8 8 0 15-13-2027", "8 8 8 8 0 15-1-27", "8 8 8 8 0 1-1-1999", "8 8 8 8 0 soon-ish", "15-1-2027", "8 8 8 15-1-2027"] {
            assert!(parse_work_week_from(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn rejects_nonsense() {
        for bad in ["", "8 8 8", "8 8 8 8 8 8", "a b c d e", "25 8 8 8 8", "8 8 8 8 -1", "8:75 8 8 8 8", "0", "0 0 0 0 0", "121"] {
            assert!(parse_work_week(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn formats_what_it_parses() {
        for w in [[8.0; 5], [7.5, 8.0, 8.0, 8.0, 6.0], [8.0, 8.0, 8.0, 8.0, 0.0]] {
            assert_eq!(parse_work_week(&format_work_week(&w)).unwrap(), w);
        }
        assert_eq!(format_work_week(&[7.5, 8.0, 0.0, 8.0, 8.0]), "7:30 8 0 8 8");
    }
}
