//! Episode dates in the user's time zone. Pocket Casts sends them as UTC
//! timestamps, such as "2026-12-11T04:30:00Z".

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, Unit};

/// Days for which a date is shown as "N days ago".
const RECENT_DAYS: i32 = 7;

/// Seconds for which the time since is shown instead of a date.
const RECENT_SECS: i64 = 24 * 60 * 60;

/// The time zone, and the time, that dates are shown for.
pub(super) struct Calendar {
    zone: TimeZone,
    /// The current time, unless fixed for tests.
    now: Option<Timestamp>,
}

impl Default for Calendar {
    /// The system's time zone (UTC if it can't be found) and clock.
    fn default() -> Self {
        Self {
            zone: TimeZone::system(),
            now: None,
        }
    }
}

impl Calendar {
    #[cfg(test)]
    pub fn fixed(now: &str, zone: TimeZone) -> Self {
        Self {
            zone,
            now: Some(now.parse().unwrap()),
        }
    }

    /// The local date, as "2026-12-10". Anything that isn't a timestamp is
    /// cut to the length of one.
    pub fn date(&self, published: &str) -> String {
        match self.local_date(published) {
            Some(date) => date.to_string(),
            None => published.get(..10).unwrap_or(published).to_string(),
        }
    }

    /// The time since in the last day ("just now", "25 min ago", "6 hours
    /// ago"), "yesterday" or "3 days ago" in the last week, and the date
    /// before that.
    pub fn relative(&self, published: &str) -> String {
        let Ok(timestamp) = published.parse::<Timestamp>() else {
            return self.date(published);
        };
        let now = self.now.unwrap_or_else(Timestamp::now);
        let secs = now.as_second() - timestamp.as_second();
        if (0..RECENT_SECS).contains(&secs) {
            return match (secs / 3600, secs / 60) {
                (0, 0) => "just now".into(),
                (0, minutes) => format!("{minutes} min ago"),
                (1, _) => "1 hour ago".into(),
                (hours, _) => format!("{hours} hours ago"),
            };
        }
        let date = self.zone.to_datetime(timestamp).date();
        let today = self.zone.to_datetime(now).date();
        match date.until((Unit::Day, today)).map(|span| span.get_days()) {
            Ok(0) => "today".into(),
            Ok(1) => "yesterday".into(),
            Ok(days @ 2..RECENT_DAYS) => format!("{days} days ago"),
            _ => date.to_string(),
        }
    }

    fn local_date(&self, published: &str) -> Option<Date> {
        let timestamp: Timestamp = published.parse().ok()?;
        Some(self.zone.to_datetime(timestamp).date())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::tz::offset;

    #[test]
    fn dates_are_local() {
        let utc = Calendar::fixed("2026-12-19T12:00:00Z", TimeZone::UTC);
        assert_eq!(utc.date("2026-12-11T04:30:00Z"), "2026-12-11");
        // Released on the evening of the 10th in California.
        let california = Calendar::fixed("2026-12-19T12:00:00Z", TimeZone::fixed(offset(-8)));
        assert_eq!(california.date("2026-12-11T04:30:00Z"), "2026-12-10");
        assert_eq!(california.date("2026-12-11T04:30:00+01:00"), "2026-12-10");
        // Not timestamps.
        assert_eq!(utc.date("2026-12-11 04:30:00"), "2026-12-11");
        assert_eq!(utc.date("soon"), "soon");
    }

    #[test]
    fn recent_dates_are_relative() {
        // 7:30 pm on the 18th in California.
        let calendar = Calendar::fixed("2026-12-19T03:30:00Z", TimeZone::fixed(offset(-8)));
        let relative = |published| calendar.relative(published);
        assert_eq!(relative("2026-12-19T03:29:30Z"), "just now");
        assert_eq!(relative("2026-12-19T03:05:00Z"), "25 min ago");
        assert_eq!(relative("2026-12-19T02:29:00Z"), "1 hour ago");
        assert_eq!(relative("2026-12-18T21:00:00Z"), "6 hours ago");
        assert_eq!(relative("2026-12-18T03:31:00Z"), "23 hours ago");
        // Over a day ago, by the calendar.
        assert_eq!(relative("2026-12-18T03:30:00Z"), "yesterday");
        assert_eq!(relative("2026-12-17T12:00:00Z"), "yesterday");
        assert_eq!(relative("2026-12-16T12:00:00Z"), "2 days ago");
        assert_eq!(relative("2026-12-12T12:00:00Z"), "6 days ago");
        assert_eq!(relative("2026-12-11T12:00:00Z"), "2026-12-11");
        // Clocks disagree.
        assert_eq!(relative("2026-12-19T03:40:00Z"), "today");
        assert_eq!(relative("2026-12-20T12:00:00Z"), "2026-12-20");
        assert_eq!(relative("unknown"), "unknown");
    }
}
