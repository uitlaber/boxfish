//! Which lines of the journal are shown: words and a stretch of time.

use boxfish_mcp::JournalEntry;
use jiff::{ToSpan as _, ZonedDateTime, civil};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Period {
    All,
    Hour,
    Today,
    Week,
    /// Between two moments the person typed.
    Range,
}

pub(crate) const PERIODS: [(Period, &str); 5] = [
    (Period::All, mark!("Всё время")),
    (Period::Hour, mark!("Час")),
    (Period::Today, mark!("Сегодня")),
    (Period::Week, mark!("7 дней")),
    (Period::Range, mark!("Период")),
];

/// Unix milliseconds, both ends included.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Span {
    pub from: Option<i64>,
    pub to: Option<i64>,
}

impl Span {
    pub(crate) fn holds(&self, ms: u64) -> bool {
        let ms = ms as i64;
        self.from.is_none_or(|from| from <= ms) && self.to.is_none_or(|to| ms <= to)
    }
}

/// The start of a period that is counted back from now.
pub(crate) fn since(period: Period, now: &ZonedDateTime) -> Option<i64> {
    let start = match period {
        Period::All | Period::Range => return None,
        Period::Hour => now.checked_sub(1.hour()),
        Period::Today => now.start_of_day(),
        // Today and the six days before it.
        Period::Week => now
            .checked_sub(6.days())
            .and_then(|start| start.start_of_day()),
    };
    Some(start.ok()?.timestamp().as_millisecond())
}

/// `25.12.2026 01:10`, `25.12 01:10`, `25.12` or `01:10` as Unix milliseconds.
/// A moment that ends a stretch includes its whole minute or day.
pub(crate) fn moment(text: &str, end: bool, now: &ZonedDateTime) -> Option<i64> {
    let mut date = None;
    let mut time = None;
    for word in text.split_whitespace() {
        if word.contains(':') && time.is_none() {
            let (hour, minute) = word.split_once(':')?;
            time = Some((hour.parse::<i8>().ok()?, minute.parse::<i8>().ok()?));
        } else if word.contains('.') && date.is_none() {
            let mut parts = word.trim_end_matches('.').split('.');
            let day = parts.next()?.parse::<i8>().ok()?;
            let month = parts.next()?.parse::<i8>().ok()?;
            let year = match parts.next() {
                Some(year) if year.len() == 4 => Some(year.parse::<i16>().ok()?),
                Some(_) => return None,
                None => None,
            };
            if parts.next().is_some() {
                return None;
            }
            date = Some((day, month, year));
        } else if word.contains('-') && date.is_none() {
            // `2026-12-25` or `12-25`, as the journal shows it in English.
            let parts: Vec<_> = word.split('-').collect();
            let (year, month, day) = match parts[..] {
                [year, month, day] if year.len() == 4 => {
                    (Some(year.parse::<i16>().ok()?), month, day)
                }
                [month, day] => (None, month, day),
                _ => return None,
            };
            date = Some((day.parse().ok()?, month.parse().ok()?, year));
        } else {
            return None;
        }
    }
    if date.is_none() && time.is_none() {
        return None;
    }
    let today = now.date();
    let date = match date {
        None => today,
        Some((day, month, Some(year))) => civil::Date::new(year, month, day).ok()?,
        // Without a year it is the last such day: the journal has no future.
        Some((day, month, None)) => match civil::Date::new(today.year(), month, day) {
            Ok(date) if date <= today => date,
            _ => civil::Date::new(today.year() - 1, month, day).ok()?,
        },
    };
    let (hour, minute) = time.unwrap_or(if end { (23, 59) } else { (0, 0) });
    let (second, nanos) = if end { (59, 999_999_999) } else { (0, 0) };
    let time = civil::Time::new(hour, minute, second, nanos).ok()?;
    let at = date
        .to_datetime(time)
        .to_zoned_datetime(now.time_zone().clone())
        .ok()?;
    Some(at.timestamp().as_millisecond())
}

/// Whether every word of `query` (in lower case) is somewhere in the line, in
/// the whole command or in what came back.
pub(crate) fn matches(entry: &JournalEntry, about: &str, query: &str) -> bool {
    let mut text = format!(
        "{about}\n{}\n{}\n{}\n",
        entry.host, entry.agent, entry.subject
    );
    if let Some(record) = &entry.record {
        for more in [&record.subject, &record.reason] {
            text.push_str(more);
            text.push('\n');
        }
        for (_, part) in &record.parts {
            text.push_str(part);
            text.push('\n');
        }
    }
    let text = text.to_lowercase();
    query.split_whitespace().all(|word| text.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> ZonedDateTime {
        text.parse().unwrap()
    }

    fn ms(text: &str) -> Option<i64> {
        Some(at(text).timestamp().as_millisecond())
    }

    #[test]
    fn moments_are_read_the_way_people_write_them() {
        let now = at("2027-01-02T12:00[Asia/Tokyo]");
        let from = |text| moment(text, false, &now);
        assert_eq!(from("01:10"), ms("2027-01-02T01:10[Asia/Tokyo]"));
        assert_eq!(from(" 02.01 "), ms("2027-01-02T00:00[Asia/Tokyo]"));
        assert_eq!(from("01-02"), from("02.01"));
        assert_eq!(from("2026-12-25 01:10"), from("25.12.2026 01:10"));
        assert_eq!(from("26-12-25"), None);
        // Not next December.
        assert_eq!(from("25.12 1:10"), ms("2026-12-25T01:10[Asia/Tokyo]"));
        assert_eq!(from("25.12.2025"), ms("2025-12-25T00:00[Asia/Tokyo]"));
        let to = |text| moment(text, true, &now);
        assert_eq!(to("25.12"), ms("2026-12-25T23:59:59.999[Asia/Tokyo]"));
        assert_eq!(to("01:10"), ms("2027-01-02T01:10:59.999[Asia/Tokyo]"));
        for wrong in [
            "",
            "завтра",
            "32.01",
            "25:00",
            "1.2.27",
            "25.12 1:10 2:20",
            "5",
        ] {
            assert_eq!(from(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn periods_count_back_from_now() {
        let now = at("2026-12-25T00:30[Asia/Tokyo]");
        assert_eq!(since(Period::All, &now), None);
        assert_eq!(
            since(Period::Hour, &now),
            ms("2026-12-24T23:30[Asia/Tokyo]")
        );
        assert_eq!(
            since(Period::Today, &now),
            ms("2026-12-25T00:00[Asia/Tokyo]")
        );
        assert_eq!(
            since(Period::Week, &now),
            ms("2026-12-19T00:00[Asia/Tokyo]")
        );
    }

    #[test]
    fn a_span_includes_its_ends() {
        let span = Span {
            from: Some(10),
            to: Some(20),
        };
        assert!(span.holds(10) && span.holds(20));
        assert!(!span.holds(9) && !span.holds(21));
        assert!(Span::default().holds(0));
    }
}
