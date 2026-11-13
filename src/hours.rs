//! Parsing and formatting of `hours.minutes` values.
//!
//! Semantics follow the python implementation (and its tests):
//!
//! | input  | meaning          |
//! |--------|------------------|
//! | `1`    | 1:00             |
//! | `1.05` | 1:05             |
//! | `1.30` | 1:30             |
//! | `1.5`  | 1:05 (minutes are taken literally) |
//! | `.20`  | 0:20             |
//! | `10`   | 0:10 (integers >= 10 are minutes) |
//! | `30`   | 0:30             |
//! | `10.5` | not allowed      |
//!
//! Extra, unambiguous forms: `1:30`, `1h30`, `1h`, `90m`.

/// Parse to decimal hours rounded to 2 decimals (what Simplicate gets).
pub fn parse_hours(input: &str) -> Result<f64, String> {
    let s = input.trim().to_lowercase();
    if s.is_empty() {
        return Err("hours missing".into());
    }
    let minutes = parse_minutes(&s)?;
    if minutes == 0 {
        return Err("zero hours".into());
    }
    if minutes > 24 * 60 {
        return Err("more than 24 hours".into());
    }
    Ok(round2(minutes as f64 / 60.0))
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn num(s: &str) -> Result<u32, String> {
    if s.is_empty() {
        return Ok(0);
    }
    if !s.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("`{s}` is not a number"));
    }
    s.parse().map_err(|_| format!("`{s}` is too large"))
}

fn minutes_part(s: &str) -> Result<u32, String> {
    let m = num(s)?;
    if m >= 60 {
        return Err(format!("{m} minutes? use h.mm, e.g. 1.30 for 1½ hours"));
    }
    Ok(m)
}

fn parse_minutes(s: &str) -> Result<u32, String> {
    if let Some(m) = s.strip_suffix('m') {
        if let Some((h, m)) = m.split_once('h') {
            return Ok(num(h)? * 60 + minutes_part(m)?);
        }
        return num(m);
    }
    if let Some((h, m)) = s.split_once('h') {
        return Ok(num(h)? * 60 + minutes_part(m)?);
    }
    if let Some((h, m)) = s.split_once(':') {
        return Ok(num(h)? * 60 + minutes_part(m)?);
    }
    if let Some((h, m)) = s.split_once(['.', ',']) {
        let h = num(h)?;
        if h >= 10 {
            return Err("max 9.59 per entry, split it up".into());
        }
        return Ok(h * 60 + minutes_part(m)?);
    }
    let n = num(s)?;
    Ok(if n >= 10 { n } else { n * 60 })
}

/// Format decimal hours as `h:mm`.
pub fn fmt_hm(hours: f64) -> String {
    let mins = (hours * 60.0).round() as i64;
    format!("{}:{:02}", mins / 60, mins % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_compatible() {
        assert_eq!(parse_hours("1"), Ok(1.0));
        assert_eq!(parse_hours("20"), Ok(0.33));
        assert_eq!(parse_hours(".20"), Ok(0.33));
        assert_eq!(parse_hours("0.20"), Ok(0.33));
        assert_eq!(parse_hours("1.20"), Ok(1.33));
        assert_eq!(parse_hours("1.5"), Ok(round2(65.0 / 60.0)));
        assert_eq!(parse_hours("10"), Ok(round2(10.0 / 60.0)));
        assert_eq!(parse_hours("1.30"), Ok(1.5));
        assert!(parse_hours("10.10").is_err());
    }

    #[test]
    fn extra_forms() {
        assert_eq!(parse_hours("1:30"), Ok(1.5));
        assert_eq!(parse_hours("1h30"), Ok(1.5));
        assert_eq!(parse_hours("2h"), Ok(2.0));
        assert_eq!(parse_hours("90m"), Ok(1.5));
        assert_eq!(parse_hours("1,15"), Ok(1.25));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_hours("").is_err());
        assert!(parse_hours("0").is_err());
        assert!(parse_hours("abc").is_err());
        assert!(parse_hours("1.75").is_err());
        assert!(parse_hours("-1").is_err());
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_hm(1.5), "1:30");
        assert_eq!(fmt_hm(0.33), "0:20");
        assert_eq!(fmt_hm(8.0), "8:00");
    }
}
