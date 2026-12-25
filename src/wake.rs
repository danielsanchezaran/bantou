//! Wake-ups of the monitor by the clock: a post to send at an exact time, and the start of the watch hours.
//!
//! `bantou wait --as monitor` asks here on every turn of its loop. A scheduled post (an `approve_post` item
//! with `send_at`) wakes the monitor once, when its time has come and the item is not done or dropped. The
//! start of the watch hours wakes it once per day, on the days of the schedule. Both are remembered in the
//! store, so a restart of the poller, the desk or the wait neither repeats nor loses them. While the monitor
//! rests nothing is asked; what is due is announced when the rest ends.

use anyhow::Result;
use chrono::{DateTime, Datelike, Local, Timelike, Utc};

use crate::config::Schedule;
use crate::store::{ItemRow, Store};

/// The store key of the last day on which the start of the watch hours woke the monitor.
pub const WATCH_WAKE_DAY: &str = "watch_wake_day";

/// The hour the watch hours start: the schedule's `start_hour`, 08:00 when the schedule has none.
pub fn start_hour(schedule: &Schedule) -> u32 {
    if schedule.start_hour > 0 {
        schedule.start_hour
    } else {
        8
    }
}

/// Whether the watch hours start on that day: the schedule's days, Monday to Friday when it names none.
pub fn is_watch_day(schedule: &Schedule, at: DateTime<Local>) -> bool {
    let weekday = at.weekday().number_from_monday();
    if schedule.days.is_empty() {
        weekday <= 5
    } else {
        schedule.days.contains(&weekday)
    }
}

/// Whether the watch hours' start has come today and has not woken the monitor yet.
fn day_start_due(store: &Store, schedule: &Schedule, now: DateTime<Local>) -> Result<bool> {
    Ok(is_watch_day(schedule, now)
        && now.hour() >= start_hour(schedule)
        && schedule.is_open(now)
        && !store.day_claimed(WATCH_WAKE_DAY, &now.format("%Y-%m-%d").to_string())?)
}

/// Whether anything is due, without claiming it: for a monitor that asks before it takes (`wait_for_changes`).
pub fn pending(store: &Store, schedule: &Schedule, now: DateTime<Local>) -> Result<bool> {
    let utc = now.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    Ok(!store.due_posts(&utc)?.is_empty() || day_start_due(store, schedule, now)?)
}

/// What wakes the monitor at `now`, as the text `bantou wait` prints, claiming it so it comes once; None if nothing does.
pub fn due(store: &mut Store, schedule: &Schedule, now: DateTime<Local>) -> Result<Option<String>> {
    let mut notes = Vec::new();
    let utc = now.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    for item in store.take_due_posts(&utc)? {
        notes.push(post_note(&item, now));
    }
    if is_watch_day(schedule, now)
        && now.hour() >= start_hour(schedule)
        && schedule.is_open(now)
        && store.claim_day(WATCH_WAKE_DAY, &now.format("%Y-%m-%d").to_string())?
    {
        notes.push(format!(
            "bantou: the watch hours started ({:02}:00): begin the day. Read the desk (get_overview) and the open items.",
            start_hour(schedule)
        ));
    }
    Ok((!notes.is_empty()).then(|| notes.join("\n")))
}

fn post_note(item: &ItemRow, now: DateTime<Local>) -> String {
    let at =
        DateTime::parse_from_rfc3339(&item.send_at).map(|at| at.with_timezone(&Local).format("%a %H:%M").to_string()).unwrap_or_default();
    let late =
        DateTime::parse_from_rfc3339(&item.send_at).map(|at| (now.with_timezone(&Utc) - at.with_timezone(&Utc)).num_minutes()).unwrap_or(0);
    let state = if item.status == "answered" {
        format!("the user's answer: \"{}\"", item.answer)
    } else {
        "still unanswered: ask once more, do not post it unapproved".to_string()
    };
    let late = if late >= 2 { format!(", {late} minutes late") } else { String::new() };
    format!(
        "bantou: a scheduled post is due (item #{}, send time {at}{late}): {}. {state}. Post it now if the answer is a go, then close the item with close_item.",
        item.id, item.title
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewItem;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        // 2030-01-07 is a Monday.
        Local.with_ymd_and_hms(2030, 1, day, hour, minute, 0).unwrap()
    }

    fn post(store: &Store, send_at: &str) -> i64 {
        let item = NewItem {
            kind: "approve_post".into(),
            title: "Reply in the widgets thread".into(),
            send_at: send_at.into(),
            ..Default::default()
        };
        store.add_item(&item, "2030-01-01T00:00:00Z").unwrap()
    }

    fn instant(local: DateTime<Local>) -> String {
        local.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    }

    #[test]
    fn a_scheduled_post_wakes_once_at_its_time_and_not_before() {
        let mut store = Store::in_memory().unwrap();
        let id = post(&store, &at(7, 9, 30).to_rfc3339());
        let schedule = Schedule::default();
        // Before the time, and with the day's start already claimed, nothing.
        assert!(due(&mut store, &schedule, at(7, 9, 0)).unwrap().unwrap().contains("watch hours started"));
        assert_eq!(due(&mut store, &schedule, at(7, 9, 29)).unwrap(), None);
        let woken = due(&mut store, &schedule, at(7, 9, 30)).unwrap().unwrap();
        assert!(woken.contains(&format!("item #{id}")) && woken.contains("Reply in the widgets thread"), "{woken}");
        assert_eq!(due(&mut store, &schedule, at(7, 9, 31)).unwrap(), None, "once only");
    }

    #[test]
    fn pending_looks_without_claiming() {
        let mut store = Store::in_memory().unwrap();
        let schedule = Schedule::default();
        post(&store, &instant(at(7, 9, 30)));
        assert!(!pending(&store, &schedule, at(7, 7, 0)).unwrap());
        assert!(pending(&store, &schedule, at(7, 9, 30)).unwrap());
        assert!(pending(&store, &schedule, at(7, 9, 30)).unwrap(), "looking claims nothing");
        assert!(due(&mut store, &schedule, at(7, 9, 30)).unwrap().is_some());
        assert!(!pending(&store, &schedule, at(7, 9, 31)).unwrap());
    }

    #[test]
    fn done_or_dropped_posts_do_not_wake_and_answered_ones_say_the_answer() {
        let mut store = Store::in_memory().unwrap();
        store.claim_day(WATCH_WAKE_DAY, "2030-01-07").unwrap();
        let sent = post(&store, &instant(at(7, 9, 30)));
        let dropped = post(&store, &instant(at(7, 9, 30)));
        let ready = post(&store, &instant(at(7, 9, 30)));
        store.answer_item(sent, "post", "inbox", "2030-01-07T00:00:00Z").unwrap();
        store.close_item(sent, "done", "2030-01-07T00:01:00Z").unwrap();
        store.close_item(dropped, "dropped", "2030-01-07T00:01:00Z").unwrap();
        store.answer_item(ready, "post it", "inbox", "2030-01-07T00:02:00Z").unwrap();
        let woken = due(&mut store, &Schedule::default(), at(7, 9, 40)).unwrap().unwrap();
        assert!(woken.contains(&format!("item #{ready}")) && woken.contains("post it") && woken.contains("10 minutes late"), "{woken}");
        assert!(!woken.contains(&format!("item #{sent}")) && !woken.contains(&format!("item #{dropped}")), "{woken}");
    }

    #[test]
    fn the_start_of_the_watch_hours_wakes_once_a_day_on_weekdays() {
        let mut store = Store::in_memory().unwrap();
        let schedule = Schedule::default();
        assert_eq!(due(&mut store, &schedule, at(7, 7, 59)).unwrap(), None, "before 08:00");
        assert!(due(&mut store, &schedule, at(7, 8, 0)).unwrap().is_some());
        assert_eq!(due(&mut store, &schedule, at(7, 8, 1)).unwrap(), None);
        assert_eq!(due(&mut store, &schedule, at(7, 15, 0)).unwrap(), None);
        assert!(due(&mut store, &schedule, at(8, 8, 0)).unwrap().is_some(), "the next day");
        assert_eq!(due(&mut store, &schedule, at(12, 9, 0)).unwrap(), None, "Saturday");
        assert_eq!(due(&mut store, &schedule, at(13, 9, 0)).unwrap(), None, "Sunday");
    }

    #[test]
    fn the_schedule_sets_the_hour_and_the_days() {
        let mut store = Store::in_memory().unwrap();
        let schedule = Schedule { days: vec![6], start_hour: 10, end_hour: 18, ..Schedule::default() };
        assert_eq!(due(&mut store, &schedule, at(7, 10, 0)).unwrap(), None, "Monday is not a watch day");
        assert_eq!(due(&mut store, &schedule, at(12, 9, 59)).unwrap(), None);
        assert!(due(&mut store, &schedule, at(12, 10, 0)).unwrap().unwrap().contains("(10:00)"));
    }

    #[test]
    fn what_is_claimed_survives_a_new_connection_to_the_same_database() {
        let dir = std::env::temp_dir().join(format!("bantou-wake-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bantou.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut store = Store::open(&path).unwrap();
            post(&store, &instant(at(7, 9, 30)));
            assert!(due(&mut store, &Schedule::default(), at(7, 9, 30)).unwrap().is_some());
        }
        let mut again = Store::open(&path).unwrap();
        assert_eq!(due(&mut again, &Schedule::default(), at(7, 9, 45)).unwrap(), None, "neither the post nor the day wakes twice");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_send_time_needs_an_offset_and_an_approve_post() {
        let store = Store::in_memory().unwrap();
        let mut item = NewItem { kind: "approve_post".into(), title: "t".into(), send_at: "tomorrow 09:00".into(), ..Default::default() };
        assert!(store.add_item(&item, "t").is_err());
        item.send_at = "2030-01-07T09:30:00".into();
        assert!(store.add_item(&item, "t").is_err(), "no offset");
        item.send_at = "2030-01-07T09:30:00+09:00".into();
        let id = store.add_item(&item, "t").unwrap();
        assert_eq!(store.item(id).unwrap().unwrap().send_at, "2030-01-07T00:30:00Z");
        item.kind = "fyi".into();
        assert!(store.add_item(&item, "t").is_err());
    }
}
