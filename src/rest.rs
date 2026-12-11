//! Rest: the hours when the desk asks nothing of the monitor.
//!
//! Outside the working hours of `config.toml`, or from `bantou rest --until <time>` until that time, the
//! monitor rests. Events still go into the store and show on the desk, the poller slows down, but the
//! stop hook makes no demands, `bantou wait --as monitor` does not wake it, and it posts and merges
//! nothing. When the rest ends, what came in meanwhile is delivered once, as at any other time.

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Local, NaiveTime, TimeZone, Utc, Weekday};

use crate::config::Schedule;
use crate::store::Store;

/// The store key of the end of an asked-for rest, as an RFC 3339 time.
pub const REST_UNTIL: &str = "rest_until";

/// The schedule of the user's config; the default (always open) in tests, so they do not read the user's file.
pub fn current_schedule() -> Schedule {
    #[cfg(test)]
    {
        Schedule::default()
    }
    #[cfg(not(test))]
    {
        crate::config::Config::load().map(|config| config.schedule).unwrap_or_default()
    }
}

/// The end of the rest the user or the monitor asked for, while it is still ahead.
pub fn asked_until(store: &Store, now: DateTime<Utc>) -> Result<Option<DateTime<Utc>>> {
    Ok(store
        .meta(REST_UNTIL)?
        .and_then(|text| DateTime::parse_from_rfc3339(&text).ok())
        .map(|time| time.with_timezone(&Utc))
        .filter(|until| *until > now))
}

/// Starts resting until `until`.
pub fn start(store: &Store, until: DateTime<Utc>) -> Result<()> {
    store.set_meta(REST_UNTIL, &until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// Ends an asked-for rest now.
pub fn stop(store: &Store) -> Result<()> {
    store.set_meta(REST_UNTIL, "")
}

/// Whether the monitor rests at `now`: asked to, or outside the working hours.
pub fn resting(store: &Store, schedule: &Schedule, now: DateTime<Utc>) -> Result<bool> {
    Ok(asked_until(store, now)?.is_some() || !schedule.is_open(now.with_timezone(&Local)))
}

/// Like `resting`, for the time given as text by the hooks; a text that is not a time never rests.
pub fn resting_at(store: &Store, schedule: &Schedule, now: &str) -> Result<bool> {
    match DateTime::parse_from_rfc3339(now) {
        Ok(now) => resting(store, schedule, now.with_timezone(&Utc)),
        Err(_) => Ok(false),
    }
}

/// What the desk says while resting, or nothing.
pub fn status(store: &Store, schedule: &Schedule, now: DateTime<Utc>) -> Result<Option<String>> {
    if let Some(until) = asked_until(store, now)? {
        return Ok(Some(format!("resting until {}", until.with_timezone(&Local).format("%a %H:%M"))));
    }
    Ok((!schedule.is_open(now.with_timezone(&Local))).then(|| "outside working hours".to_string()))
}

/// `2030-01-04T08:57:00Z`, `08:57` (the next one), `Mon 08:57` or `monday 08:57` (the next such day),
/// `tomorrow 08:57`; times are local.
pub fn parse_until(text: &str, now: DateTime<Local>) -> Result<DateTime<Utc>> {
    if let Ok(time) = DateTime::parse_from_rfc3339(text.trim()) {
        return Ok(time.with_timezone(&Utc));
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let (day, clock) = match words.as_slice() {
        [clock] => (None, *clock),
        [day, clock] => (Some(*day), *clock),
        _ => bail!("`{text}` is not a time: use 17:00, Mon 08:57, tomorrow 08:00 or 2030-01-04T08:57:00Z"),
    };
    let clock = NaiveTime::parse_from_str(clock, "%H:%M").with_context(|| format!("`{clock}` is not a time like 08:57"))?;
    let at = |date: chrono::NaiveDate| Local.from_local_datetime(&date.and_time(clock)).single().context("that local time does not exist");
    let today = now.date_naive();
    let chosen = match day {
        None => {
            let first = at(today)?;
            if first > now {
                first
            } else {
                at(today + chrono::Duration::days(1))?
            }
        }
        Some(day) if day.eq_ignore_ascii_case("tomorrow") => at(today + chrono::Duration::days(1))?,
        Some(day) => {
            let weekday: Weekday = day.parse().map_err(|_| anyhow::anyhow!("`{day}` is not a weekday"))?;
            let ahead = (weekday.num_days_from_monday() + 7 - today.weekday().num_days_from_monday()) % 7;
            let first = at(today + chrono::Duration::days(ahead as i64))?;
            if first > now {
                first
            } else {
                at(today + chrono::Duration::days(ahead as i64 + 7))?
            }
        }
    };
    Ok(chosen.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DayEnd;

    fn local(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2030, 1, day, hour, minute, 0).unwrap()
    }

    #[test]
    fn times_are_read_as_the_next_such_time() {
        let now = local(2, 10, 0); // a Wednesday
        let at = |text: &str| parse_until(text, now).unwrap().with_timezone(&Local);
        assert_eq!(at("17:00"), local(2, 17, 0));
        assert_eq!(at("09:00"), local(3, 9, 0), "already past today: tomorrow");
        assert_eq!(at("tomorrow 08:00"), local(3, 8, 0));
        assert_eq!(at("Mon 08:57"), local(7, 8, 57));
        assert_eq!(at("monday 08:57"), local(7, 8, 57));
        assert_eq!(at("Wed 09:00"), local(9, 9, 0), "this Wednesday morning is past: next week");
        assert_eq!(at("Wed 11:00"), local(2, 11, 0));
        assert_eq!(parse_until("2030-01-04T08:57:00Z", now).unwrap().to_rfc3339(), "2030-01-04T08:57:00+00:00");
        for bad in ["", "soon", "Mon", "Funday 08:00", "25:00", "Mon 8:57 pm"] {
            assert!(parse_until(bad, now).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_rest_asked_for_holds_until_its_end_and_working_hours_rest_by_themselves() {
        let store = Store::in_memory().unwrap();
        let open = Schedule::default();
        let now = local(2, 10, 0).with_timezone(&Utc);
        assert!(!resting(&store, &open, now).unwrap());
        start(&store, now + chrono::Duration::hours(2)).unwrap();
        assert!(resting(&store, &open, now).unwrap());
        assert!(status(&store, &open, now).unwrap().unwrap().starts_with("resting until "));
        assert!(!resting(&store, &open, now + chrono::Duration::hours(3)).unwrap(), "over");
        start(&store, now + chrono::Duration::hours(2)).unwrap();
        stop(&store).unwrap();
        assert!(!resting(&store, &open, now).unwrap());
        // Weekdays 08:00 to 20:00, and 17:00 on a Friday.
        let hours = Schedule {
            days: vec![1, 2, 3, 4, 5],
            start_hour: 8,
            end_hour: 20,
            day_ends: vec![DayEnd { day: 5, end_hour: 17 }],
            ..Schedule::default()
        };
        let at = |day, hour| resting(&store, &hours, local(day, hour, 0).with_timezone(&Utc)).unwrap();
        assert!(!at(2, 19) && at(2, 20) && at(2, 7), "a Wednesday");
        assert!(!at(4, 16) && at(4, 17) && at(4, 19), "the Friday ends earlier");
        assert!(at(5, 12) && at(6, 12), "the weekend");
        assert_eq!(status(&store, &hours, local(5, 12, 0).with_timezone(&Utc)).unwrap().as_deref(), Some("outside working hours"));
        // A time that is not a time never rests.
        assert!(!resting_at(&store, &hours, "t").unwrap());
    }
}
