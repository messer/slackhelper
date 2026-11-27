//! Time window computation and Slack `ts` helpers.

use anyhow::{bail, Result};
use chrono::{
    DateTime, Datelike, Duration, LocalResult, NaiveDate, NaiveDateTime, TimeZone, Weekday,
};
use chrono_tz::Tz;

#[derive(Debug, Clone)]
pub struct Window {
    pub start: DateTime<Tz>,
    pub end: DateTime<Tz>,
}

impl Window {
    /// Default: 72h on Mondays, otherwise 24h, ending at `now`.
    pub fn compute(now: DateTime<Tz>, hours: Option<u32>, since: Option<&str>) -> Result<Self> {
        let start = match (hours, since) {
            (Some(_), Some(_)) => bail!("--hours and --since are mutually exclusive"),
            (Some(0), None) => bail!("--hours must be greater than 0"),
            (Some(h), None) => now - Duration::hours(h.into()),
            (None, Some(s)) => parse_since(s, now.timezone())?,
            (None, None) => {
                let h = if now.weekday() == Weekday::Mon {
                    72
                } else {
                    24
                };
                now - Duration::hours(h)
            }
        };
        if start >= now {
            bail!("window start {start} is not before now {now}");
        }
        Ok(Self { start, end: now })
    }

    pub fn start_ts(&self) -> String {
        dt_to_ts(&self.start)
    }

    pub fn end_ts(&self) -> String {
        dt_to_ts(&self.end)
    }

    pub fn start_micros(&self) -> i64 {
        self.start.timestamp_micros()
    }

    pub fn end_micros(&self) -> i64 {
        self.end.timestamp_micros()
    }

    pub fn contains(&self, ts: &str) -> bool {
        ts_micros(ts).is_some_and(|m| m >= self.start_micros() && m <= self.end_micros())
    }

    pub fn hours(&self) -> f64 {
        (self.end - self.start).num_minutes() as f64 / 60.0
    }

    /// `after:` date for search.messages. The modifier is day-granular and exclusive,
    /// so use the day before the window start; results are filtered by ts afterwards.
    pub fn search_after_date(&self) -> String {
        (self.start.date_naive() - Duration::days(1))
            .format("%Y-%m-%d")
            .to_string()
    }

    pub fn tz(&self) -> Tz {
        self.end.timezone()
    }
}

fn dt_to_ts(dt: &DateTime<Tz>) -> String {
    format!("{}.{:06}", dt.timestamp(), dt.timestamp_subsec_micros())
}

/// Parse a `--since` value as RFC 3339, or a naive date/datetime in `tz`.
pub fn parse_since(s: &str, tz: Tz) -> Result<DateTime<Tz>> {
    let s = s.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&tz));
    }
    const FORMATS: [&str; 4] = [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
    ];
    let naive = FORMATS
        .iter()
        .find_map(|f| NaiveDateTime::parse_from_str(s, f).ok())
        .or_else(|| {
            NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        });
    let Some(naive) = naive else {
        bail!("cannot parse --since {s:?}; use YYYY-MM-DD, 'YYYY-MM-DD HH:MM', or RFC 3339");
    };
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Ok(dt),
        LocalResult::Ambiguous(earliest, _) => Ok(earliest),
        LocalResult::None => bail!("--since {s:?} does not exist in {tz} (DST gap)"),
    }
}

/// Slack ts "1700698278.123456" -> microseconds since epoch.
pub fn ts_micros(ts: &str) -> Option<i64> {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let secs: i64 = secs.parse().ok()?;
    let mut frac: String = frac.chars().take(6).collect();
    while frac.len() < 6 {
        frac.push('0');
    }
    let micros: i64 = frac.parse().ok()?;
    Some(secs * 1_000_000 + micros)
}

/// Short local display time, e.g. "11-26 14:02".
pub fn display_time(ts: &str, tz: Tz) -> String {
    ts_micros(ts)
        .and_then(|m| tz.timestamp_micros(m).single())
        .map(|dt| dt.format("%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono_tz::America::New_York;

    fn et(y: i32, m: u32, d: u32, h: u32, min: u32) -> DateTime<Tz> {
        New_York.with_ymd_and_hms(y, m, d, h, min, 0).unwrap()
    }

    #[test]
    fn friday_is_24h() {
        let now = et(2025, 6, 13, 9, 0); // Friday
        let w = Window::compute(now, None, None).unwrap();
        assert_eq!(w.start, et(2025, 6, 12, 9, 0));
    }

    #[test]
    fn monday_is_72h() {
        let now = et(2025, 6, 16, 9, 0); // Monday
        let w = Window::compute(now, None, None).unwrap();
        assert_eq!(w.start, et(2025, 6, 13, 9, 0));
    }

    #[test]
    fn monday_across_dst_start_is_72_real_hours() {
        let now = et(2025, 3, 10, 9, 0); // Monday after DST began on Sun 2025-03-09
        let w = Window::compute(now, None, None).unwrap();
        assert_eq!((w.end - w.start).num_hours(), 72);
        assert_eq!(w.start, et(2025, 3, 7, 8, 0)); // wall clock shifts by one hour
    }

    #[test]
    fn hours_override() {
        let now = et(2025, 6, 13, 9, 0);
        let w = Window::compute(now, Some(6), None).unwrap();
        assert_eq!(w.start, et(2025, 6, 13, 3, 0));
        assert!(Window::compute(now, Some(0), None).is_err());
        assert!(Window::compute(now, Some(1), Some("2025-06-12")).is_err());
    }

    #[test]
    fn since_formats() {
        let now = et(2025, 6, 13, 9, 0);
        for (s, want) in [
            ("2025-06-12", et(2025, 6, 12, 0, 0)),
            ("2025-06-12 14:30", et(2025, 6, 12, 14, 30)),
            ("2025-06-12T14:30", et(2025, 6, 12, 14, 30)),
            ("2025-06-12T18:30:00Z", et(2025, 6, 12, 14, 30)),
        ] {
            let w = Window::compute(now, None, Some(s)).unwrap();
            assert_eq!(w.start, want, "{s}");
        }
        assert!(Window::compute(now, None, Some("yesterday")).is_err());
        assert!(Window::compute(now, None, Some("2025-06-14")).is_err()); // future
        assert!(parse_since("2025-03-09 02:30", New_York).is_err()); // DST gap
    }

    #[test]
    fn ts_parsing_and_contains() {
        assert_eq!(ts_micros("1700698278.000123"), Some(1_700_698_278_000_123));
        assert_eq!(ts_micros("1700698278"), Some(1_700_698_278_000_000));
        assert_eq!(ts_micros("x"), None);
        let now = New_York.timestamp_opt(1_700_784_678, 0).unwrap();
        let w = Window::compute(now, Some(24), None).unwrap();
        assert_eq!(w.start_ts(), "1700698278.000000");
        assert!(w.contains("1700698278.000000"));
        assert!(!w.contains("1700698277.999999"));
        assert!(w.contains("1700784678.000000"));
    }

    #[test]
    fn search_date_is_day_before_start() {
        let w = Window::compute(et(2025, 6, 13, 9, 0), None, None).unwrap();
        assert_eq!(w.search_after_date(), "2025-06-11");
    }
}
