//! When a review comment or a reply was written, and when a comment was last edited, as both
//! apps and the Markdown export show it.
//!
//! Every function takes the time zone, and those that compare with the present take `now`:
//! nothing here reads the clock. The apps pass `Utc::now()` and [`chrono::Local`] each time
//! they draw, so a time refreshes with the next frame and no timer exists for it; tests pass
//! a fixed instant and a fixed offset.

use chrono::{DateTime, Datelike, FixedOffset, Local, TimeZone, Utc};

/// Below this a time is "just now".
const MINUTE: i64 = 60;
/// Below this a time is minutes ago.
const HOUR: i64 = 60 * MINUTE;
/// Below this a time is hours ago; from here on it is a date.
const DAY: i64 = 24 * HOUR;

/// `at` in the short form a card shows: relative while recent ("just now", "5m ago",
/// "2h ago"), then the date in `tz` ("Dec 3"), with the year when it is not the year of `now`
/// in `tz` ("Dec 31, 2025"). A time after `now` (another machine's clock) is "just now".
pub fn short<Tz: TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let ago = (now - at).num_seconds();
    if ago < MINUTE {
        return "just now".to_string();
    }
    if ago < HOUR {
        return format!("{}m ago", ago / MINUTE);
    }
    if ago < DAY {
        return format!("{}h ago", ago / HOUR);
    }
    day(at, now, tz)
}

/// The day of `at` in `tz`: "Dec 3", with the year when it is not the year of `now`.
pub fn day<Tz: TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let local = at.with_timezone(tz);
    if local.year() == now.with_timezone(tz).year() {
        local.format("%b %-d").to_string()
    } else {
        local.format("%b %-d, %Y").to_string()
    }
}

/// How long ago `at` is, written out for a line of prose: "just now", "5 minutes ago",
/// "16 hours ago", "4 days ago", "3 months ago".
pub fn ago(at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = (now - at).num_seconds();
    let (n, unit) = match seconds {
        s if s < MINUTE => return "just now".to_string(),
        s if s < HOUR => (s / MINUTE, "minute"),
        s if s < DAY => (s / HOUR, "hour"),
        s if s < 60 * DAY => (s / DAY, "day"),
        s if s < 730 * DAY => (s / (30 * DAY), "month"),
        s => (s / (365 * DAY), "year"),
    };
    let plural = if n == 1 { "" } else { "s" };
    format!("{n} {unit}{plural} ago")
}

/// `at` in full, in `tz`: "Thu, Dec 3, 2026 at 14:05". The desktop app shows it on hover.
pub fn full<Tz: TimeZone>(at: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    at.with_timezone(tz)
        .format("%a, %b %-d, %Y at %H:%M")
        .to_string()
}

/// `at` with its time of day in `tz`, and with the year when it is not the year of `now` there:
/// "Dec 3, 14:05", "Dec 31, 2025, 14:05". The rows of a list of commits show it, where several
/// of one day follow each other.
pub fn date_time<Tz: TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let local = at.with_timezone(tz);
    let this_year = local.year() == now.with_timezone(tz).year();
    let form = if this_year {
        "%b %-d, %H:%M"
    } else {
        "%b %-d, %Y, %H:%M"
    };
    local.format(form).to_string()
}

/// `at` as a fixed stamp in `tz`, for text that is kept: "2026-12-03 14:05". The Markdown
/// export writes it, where a relative time would be wrong the next day.
pub fn stamp<Tz: TimeZone>(at: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    at.with_timezone(tz).format("%Y-%m-%d %H:%M").to_string()
}

/// The times line of a comment card: when it was written and, once it has been edited, when
/// that was ("Dec 3 · edited 5m ago").
pub fn card_line<Tz: TimeZone>(
    created_at: DateTime<Utc>,
    edited_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    tz: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let written = short(created_at, now, tz);
    match edited_at {
        Some(edited) => format!("{written} · edited {}", short(edited, now, tz)),
        None => written,
    }
}

/// What the desktop app shows on hover over a card's times: the full time it was written
/// and, once edited, the full time of the edit.
pub fn card_tooltip<Tz: TimeZone>(
    created_at: DateTime<Utc>,
    edited_at: Option<DateTime<Utc>>,
    tz: &Tz,
) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let written = format!("Written {}", full(created_at, tz));
    match edited_at {
        Some(edited) => format!("{written}\nEdited {}", full(edited, tz)),
        None => written,
    }
}

/// Where an app reads the present and the time zone from: the system clock and the local
/// time zone, or a fixed instant and offset for tests and headless scenes, whose pictures must
/// not depend on when or where they are drawn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Clock {
    #[default]
    System,
    Fixed {
        now: DateTime<Utc>,
        offset: FixedOffset,
    },
}

impl Clock {
    /// `now` in UTC.
    pub fn fixed(now: DateTime<Utc>) -> Self {
        Self::Fixed {
            now,
            offset: FixedOffset::east_opt(0).expect("zero is a valid offset"),
        }
    }

    /// The time it is.
    pub fn now(&self) -> DateTime<Utc> {
        match self {
            Self::System => Utc::now(),
            Self::Fixed { now, .. } => *now,
        }
    }

    /// [`short`] for this clock.
    pub fn short(&self, at: DateTime<Utc>) -> String {
        match self {
            Self::System => short(at, Utc::now(), &Local),
            Self::Fixed { now, offset } => short(at, *now, offset),
        }
    }

    /// [`date_time`] for this clock.
    pub fn date_time(&self, at: DateTime<Utc>) -> String {
        match self {
            Self::System => date_time(at, Utc::now(), &Local),
            Self::Fixed { now, offset } => date_time(at, *now, offset),
        }
    }

    /// [`card_line`] for this clock.
    pub fn card_line(&self, created_at: DateTime<Utc>, edited_at: Option<DateTime<Utc>>) -> String {
        match self {
            Self::System => card_line(created_at, edited_at, Utc::now(), &Local),
            Self::Fixed { now, offset } => card_line(created_at, edited_at, *now, offset),
        }
    }

    /// [`card_tooltip`] for this clock.
    pub fn card_tooltip(
        &self,
        created_at: DateTime<Utc>,
        edited_at: Option<DateTime<Utc>>,
    ) -> String {
        match self {
            Self::System => card_tooltip(created_at, edited_at, &Local),
            Self::Fixed { offset, .. } => card_tooltip(created_at, edited_at, offset),
        }
    }

    /// [`day`] for this clock.
    pub fn day(&self, at: DateTime<Utc>) -> String {
        match self {
            Self::System => day(at, Utc::now(), &Local),
            Self::Fixed { now, offset } => day(at, *now, offset),
        }
    }

    /// [`ago`] for this clock.
    pub fn ago(&self, at: DateTime<Utc>) -> String {
        ago(at, self.now())
    }

    /// [`full`] for this clock.
    pub fn full(&self, at: DateTime<Utc>) -> String {
        match self {
            Self::System => full(at, &Local),
            Self::Fixed { offset, .. } => full(at, offset),
        }
    }

    /// [`time_of_day`] for this clock.
    pub fn time_of_day(&self, at: DateTime<Utc>) -> String {
        match self {
            Self::System => time_of_day(at, Utc::now(), &Local),
            Self::Fixed { now, offset } => time_of_day(at, *now, offset),
        }
    }

    /// [`next_midnight`] for this clock: the start of tomorrow where the clock is.
    pub fn next_midnight(&self) -> DateTime<Utc> {
        match self {
            Self::System => next_midnight(Utc::now(), &Local),
            Self::Fixed { now, offset } => next_midnight(*now, offset),
        }
    }
}

/// The first instant of the day after `now`'s in `tz`. Where that day does not start at 00:00
/// (a change of clocks at midnight), the first time it has is taken; a day that cannot be
/// placed at all ends 24 hours after `now`.
pub fn next_midnight<Tz: TimeZone>(now: DateTime<Utc>, tz: &Tz) -> DateTime<Utc> {
    let fallback = now + chrono::Duration::days(1);
    let Some(tomorrow) = now.with_timezone(tz).date_naive().succ_opt() else {
        return fallback;
    };
    (0..=3)
        .filter_map(|hour| tomorrow.and_hms_opt(hour, 0, 0))
        .find_map(|start| tz.from_local_datetime(&start).earliest())
        .map_or(fallback, |start| start.with_timezone(&Utc))
}

/// `at` as a time to wait for, in `tz`: "14:32" on the day of `now` in `tz`, and with its day
/// otherwise ("Thu 10 Dec 11:00").
pub fn time_of_day<Tz: TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, tz: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let local = at.with_timezone(tz);
    if local.date_naive() == now.with_timezone(tz).date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%a %-d %b %H:%M").to_string()
    }
}

/// When the canned comments of headless scenes and tests were written
/// ([`crate::store::sample_file_comments`] and its siblings).
#[doc(hidden)]
pub const SAMPLE_WRITTEN_AT: &str = "2026-12-03T09:00:00Z";

/// The clock of headless scenes and tests: two hours after [`SAMPLE_WRITTEN_AT`], in UTC,
/// so a canned comment says "2h ago" wherever and whenever it is drawn.
#[doc(hidden)]
pub fn sample_clock() -> Clock {
    Clock::fixed(sample_written_at() + chrono::Duration::hours(2))
}

/// [`SAMPLE_WRITTEN_AT`] as a time.
#[doc(hidden)]
pub fn sample_written_at() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(SAMPLE_WRITTEN_AT)
        .expect("a valid time")
        .with_timezone(&Utc)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn utc(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn recent_times_are_relative() {
        let now = utc("2026-12-05T12:00:00Z");
        let tz = Utc;
        let ago = |d: Duration| short(now - d, now, &tz);
        assert_eq!(ago(Duration::seconds(0)), "just now");
        assert_eq!(ago(Duration::seconds(59)), "just now");
        assert_eq!(ago(Duration::seconds(60)), "1m ago");
        assert_eq!(ago(Duration::minutes(5)), "5m ago");
        assert_eq!(
            ago(Duration::minutes(59) + Duration::seconds(59)),
            "59m ago"
        );
        assert_eq!(ago(Duration::hours(1)), "1h ago");
        assert_eq!(ago(Duration::hours(23) + Duration::minutes(59)), "23h ago");
        assert_eq!(ago(Duration::hours(24)), "Dec 4");
        assert_eq!(ago(Duration::days(2)), "Dec 3");
    }

    #[test]
    fn a_time_after_now_is_just_now() {
        let now = utc("2026-12-05T12:00:00Z");
        assert_eq!(short(now + Duration::hours(3), now, &Utc), "just now");
    }

    #[test]
    fn a_date_of_another_year_carries_the_year() {
        let now = utc("2026-01-02T12:00:00Z");
        assert_eq!(
            short(utc("2025-12-31T09:00:00Z"), now, &Utc),
            "Dec 31, 2025"
        );
        assert_eq!(short(utc("2026-01-01T09:00:00Z"), now, &Utc), "Jan 1");
        assert_eq!(
            short(utc("2024-03-15T09:00:00Z"), now, &Utc),
            "Mar 15, 2024"
        );
    }

    #[test]
    fn the_year_and_the_date_are_those_of_the_time_zone() {
        // 23:30 UTC on Dec 31 is already Jan 1 two hours east, and the clock there reads Jan 3.
        let east = FixedOffset::east_opt(2 * 3600).unwrap();
        let now = utc("2026-01-03T00:00:00Z");
        assert_eq!(short(utc("2025-12-31T23:30:00Z"), now, &east), "Jan 1");
        assert_eq!(
            short(utc("2025-12-31T23:30:00Z"), now, &Utc),
            "Dec 31, 2025"
        );
        // Five hours west, the present is still in 2025, so a date of 2025 has no year.
        let west = FixedOffset::west_opt(5 * 3600).unwrap();
        let now = utc("2026-01-01T03:00:00Z");
        assert_eq!(short(utc("2025-12-20T12:00:00Z"), now, &west), "Dec 20");
        assert_eq!(
            short(utc("2025-12-20T12:00:00Z"), now, &Utc),
            "Dec 20, 2025"
        );
    }

    #[test]
    fn a_date_with_its_time_is_local_and_never_relative() {
        let east = FixedOffset::east_opt(3600).unwrap();
        let at = utc("2026-12-03T13:05:00Z");
        assert_eq!(date_time(at, at, &east), "Dec 3, 14:05");
        assert_eq!(date_time(at, at, &Utc), "Dec 3, 13:05");
        let next_year = utc("2027-01-02T00:00:00Z");
        assert_eq!(date_time(at, next_year, &Utc), "Dec 3, 2026, 13:05");
    }

    #[test]
    fn full_and_stamp_are_local() {
        let east = FixedOffset::east_opt(3600).unwrap();
        let at = utc("2026-12-03T13:05:00Z");
        assert_eq!(full(at, &east), "Thu, Dec 3, 2026 at 14:05");
        assert_eq!(stamp(at, &east), "2026-12-03 14:05");
    }

    #[test]
    fn a_card_says_when_it_was_written_and_edited() {
        let now = utc("2026-12-05T12:00:00Z");
        let created = utc("2026-12-03T09:00:00Z");
        assert_eq!(card_line(created, None, now, &Utc), "Dec 3");
        assert_eq!(
            card_line(created, Some(now - Duration::minutes(5)), now, &Utc),
            "Dec 3 · edited 5m ago"
        );
        assert_eq!(
            card_tooltip(created, Some(utc("2026-12-05T11:55:00Z")), &Utc),
            "Written Thu, Dec 3, 2026 at 09:00\nEdited Sat, Dec 5, 2026 at 11:55"
        );
    }

    #[test]
    fn the_next_midnight_is_the_start_of_tomorrow_where_the_clock_is() {
        let now = utc("2026-12-09T22:30:00Z");
        assert_eq!(next_midnight(now, &Utc), utc("2026-12-10T00:00:00Z"));
        // Two hours east it is already the 10th: tomorrow is the 11th there.
        let east = FixedOffset::east_opt(2 * 3600).unwrap();
        assert_eq!(next_midnight(now, &east), utc("2026-12-10T22:00:00Z"));
        let west = FixedOffset::west_opt(5 * 3600).unwrap();
        assert_eq!(next_midnight(now, &west), utc("2026-12-10T05:00:00Z"));
        assert_eq!(
            Clock::Fixed { now, offset: east }.next_midnight(),
            utc("2026-12-10T22:00:00Z")
        );
        // Exactly at midnight, tomorrow is a whole day away.
        let midnight = utc("2026-12-10T00:00:00Z");
        assert_eq!(
            Clock::fixed(midnight).next_midnight(),
            utc("2026-12-11T00:00:00Z")
        );
    }

    #[test]
    fn a_time_in_a_sentence_is_written_out() {
        let now = sample_clock().now();
        let text = |ago_by: Duration| ago(now - ago_by, now);
        assert_eq!(text(Duration::seconds(20)), "just now");
        assert_eq!(text(-Duration::hours(1)), "just now");
        assert_eq!(text(Duration::minutes(1)), "1 minute ago");
        assert_eq!(text(Duration::hours(16)), "16 hours ago");
        assert_eq!(text(Duration::days(1)), "1 day ago");
        assert_eq!(text(Duration::days(59)), "59 days ago");
        assert_eq!(text(Duration::days(90)), "3 months ago");
        assert_eq!(text(Duration::days(800)), "2 years ago");
    }
}
