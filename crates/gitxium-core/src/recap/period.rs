//! Whole days in local time, such as today or last week.

use jiff::{Timestamp, ZonedDateTime, civil::Date, tz::TimeZone};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeStruct as _};

use crate::{
    error::{GitError, Result},
    query::{QueryError, date},
};

/// The periods people report on. Weeks begin on Monday, as in ISO 8601.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Span {
    #[default]
    Today,
    Yesterday,
    ThisWeek,
    LastWeek,
}

impl Span {
    pub const ALL: [Self; 4] = [Self::Today, Self::Yesterday, Self::ThisWeek, Self::LastWeek];
}

/// From the beginning of the first day to the end of the last one.
#[derive(Debug, Clone, PartialEq)]
pub struct Period {
    first: Date,
    last: Date,
    zone: TimeZone,
    since: i64,
    until: i64,
}

impl Serialize for Period {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut period = serializer.serialize_struct("Period", 2)?;
        period.serialize_field("first", &self.first.to_string())?;
        period.serialize_field("last", &self.last.to_string())?;
        period.end()
    }
}

impl Period {
    /// This week ends today: what is dated later cannot have been done yet.
    pub fn of(span: Span, now: &ZonedDateTime) -> Result<Self> {
        let today = now.date();
        let back = |days: i64| {
            today
                .checked_sub(jiff::Span::new().days(days))
                .map_err(|error| GitError::invalid(error.to_string()))
        };
        let since_monday = i64::from(today.weekday().to_monday_zero_offset());
        let (first, last) = match span {
            Span::Today => (today, today),
            Span::Yesterday => (back(1)?, back(1)?),
            Span::ThisWeek => (back(since_monday)?, today),
            Span::LastWeek => (back(since_monday + 7)?, back(since_monday + 1)?),
        };
        Self::between(first, last, now.time_zone())
    }

    /// Counted from now, on the clock of this computer.
    pub fn current(span: Span) -> Result<Self> {
        Self::of(span, &ZonedDateTime::now())
    }

    /// Both days belong to it.
    pub fn between(first: Date, last: Date, zone: &TimeZone) -> Result<Self> {
        if first > last {
            return Err(QueryError::Range.describe());
        }
        let start = |day: Date| {
            day.to_zoned_datetime(zone.clone())
                .map(|time| time.timestamp().as_second())
                .map_err(|error| GitError::invalid(error.to_string()))
        };
        let next = last
            .tomorrow()
            .map_err(|error| GitError::invalid(error.to_string()))?;
        Ok(Self {
            first,
            last,
            zone: zone.clone(),
            since: start(first)?,
            until: start(next)?,
        })
    }

    /// Days as they are typed, for example `2026-12-24`, `yesterday` or `7d`; see [`crate::query::date`].
    pub fn parse(first: &str, last: &str, now: &ZonedDateTime) -> Result<Self> {
        let day = |text: &str| date(text.trim(), now.date()).map_err(|error| error.describe());
        Self::between(day(first)?, day(last)?, now.time_zone())
    }

    /// The same, counted from today.
    pub fn typed(first: &str, last: &str) -> Result<Self> {
        Self::parse(first, last, &ZonedDateTime::now())
    }

    /// `2026-12-24`.
    pub fn first(&self) -> String {
        self.first.to_string()
    }

    pub fn last(&self) -> String {
        self.last.to_string()
    }

    pub fn is_one_day(&self) -> bool {
        self.first == self.last
    }

    /// `2026-12-24`, or both days of a longer period.
    pub fn title(&self) -> String {
        if self.is_one_day() {
            self.first()
        } else {
            format!("{} – {}", self.first, self.last)
        }
    }

    /// The first second, in Unix time.
    pub fn since(&self) -> i64 {
        self.since
    }

    pub fn contains(&self, time: i64) -> bool {
        (self.since..self.until).contains(&time)
    }

    /// The day a moment belongs to.
    pub fn day_of(&self, time: i64) -> String {
        day_in(time, &self.zone)
    }
}

pub(super) fn day_in(time: i64, zone: &TimeZone) -> String {
    Timestamp::from_second(time).map_or_else(
        |_| String::new(),
        |time| time.to_zoned_datetime(zone.clone()).date().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> ZonedDateTime {
        text.parse().expect("time")
    }

    fn days(span: Span, now: &str) -> (String, String) {
        let period = Period::of(span, &at(now)).unwrap();
        (period.first(), period.last())
    }

    #[test]
    fn weeks_begin_on_monday() {
        // A Thursday, a Monday and a Sunday
        let cases = [
            ("2026-12-31T09:00[Asia/Shanghai]", "2026-12-28", "2026-12-31"),
            ("2026-12-28T00:00[Asia/Shanghai]", "2026-12-28", "2026-12-28"),
            ("2027-01-03T23:59[Asia/Shanghai]", "2026-12-28", "2027-01-03"),
        ];
        for (now, first, last) in cases {
            assert_eq!(days(Span::ThisWeek, now), (first.into(), last.into()));
            let week = ("2026-12-21".to_owned(), "2026-12-27".to_owned());
            assert_eq!(days(Span::LastWeek, now), week, "{now}");
        }
        let day = |text: &str| (text.to_owned(), text.to_owned());
        assert_eq!(days(Span::Yesterday, "2027-01-01T08:00[UTC]"), day("2026-12-31"));
        assert_eq!(days(Span::Today, "2027-01-01T08:00[UTC]"), day("2027-01-01"));
    }

    #[test]
    fn days_follow_the_local_clock() {
        // Clocks go forward on this day, so it has only 23 hours
        let now = at("2026-03-29T12:00[Europe/Berlin]");
        let today = Period::of(Span::Today, &now).unwrap();
        let midnight = at("2026-03-29T00:00[Europe/Berlin]").timestamp().as_second();
        assert_eq!(today.since(), midnight);
        assert!(today.contains(midnight) && !today.contains(midnight - 1));
        assert!(today.contains(midnight + 23 * 3600 - 1) && !today.contains(midnight + 23 * 3600));
        assert_eq!(today.day_of(midnight - 1), "2026-03-28");
    }

    #[test]
    fn typed_days_are_checked() {
        let now = at("2026-12-31T09:00[UTC]");
        let period = Period::parse("7d", " yesterday ", &now).unwrap();
        assert_eq!(period.title(), "2026-12-24 – 2026-12-30");
        assert_eq!(
            Period::parse("today", "today", &now).unwrap().title(),
            "2026-12-31"
        );
        for (first, last) in [("2026-02-30", "today"), ("", "today"), ("today", "yesterday")] {
            assert!(Period::parse(first, last, &now).is_err(), "{first} {last}");
        }
        let json = serde_json::to_value(period).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"first": "2026-12-24", "last": "2026-12-30"})
        );
    }
}
