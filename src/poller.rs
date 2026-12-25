//! Reads the watched pull requests on a schedule and stores what changed. Uses no model.

use std::time::Duration;

use anyhow::Result;
use chrono::{Local, SecondsFormat, Utc};

use crate::config::Config;
use crate::diff::diff;
use crate::github;
use crate::model::{PrRef, PrSnapshot};
use crate::store::Store;

/// Rounds between two searches for new pull requests.
const DISCOVER_EVERY: u64 = 5;

/// What one round did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    pub polled: usize,
    pub new_events: usize,
    pub errors: Vec<String>,
}

pub fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Stores `snapshots` against the rows already in the store; returns the number of new events.
pub fn apply(store: &mut Store, snapshots: &[PrSnapshot], me: &str, now: &str) -> Result<usize> {
    let mut new_events = 0;
    for snapshot in snapshots {
        let old = store.get_pr(&snapshot.pr)?;
        let old_checks = match &old {
            Some(row) => store.checks(row.id)?,
            None => Vec::new(),
        };
        let first_poll = old.as_ref().is_none_or(|row| row.polled_at.is_empty());
        let outcome = diff(old.as_ref(), &old_checks, snapshot, me, now);
        let recorded =
            store.record_poll(snapshot, &outcome.mergeable, outcome.mergeable_pending.as_deref(), &outcome.events, first_poll, now)?;
        new_events += recorded;
        // A work task whose reply named this commit is done once the commit is the head.
        store.close_pushed_tasks(&snapshot.pr, &snapshot.head_sha, now)?;
        // The first poll only records the state; a repeated poll records nothing new.
        if first_poll || recorded == 0 {
            continue;
        }
        for event in &outcome.events {
            let (what, built_on_only) = match event.kind.as_str() {
                "merged" => ("merged", false),
                "closed" => ("was closed without merging", false),
                "reopened" => ("was reopened", false),
                "new_head" => ("got new commits", true),
                _ => continue,
            };
            store.notify_dependents(&snapshot.pr, what, built_on_only, now)?;
            if matches!(event.kind.as_str(), "merged" | "closed") {
                store.unpark_waiting_on(&snapshot.pr, if event.kind == "merged" { "merged" } else { "was closed" }, now)?;
                store.close_tasks_of(&snapshot.pr, if event.kind == "merged" { "merged" } else { "closed" }, now)?;
                store.end_reviewer(&snapshot.pr.to_string(), if event.kind == "merged" { "merged" } else { "closed" }, now)?;
            }
        }
    }
    store.unpark_due(now)?;
    Ok(new_events)
}

/// The user's login, read from GitHub once and kept in the store.
pub fn login(store: &Store, gh: &str) -> Result<String> {
    if let Some(login) = store.meta("login")? {
        return Ok(login);
    }
    let login = github::current_login(gh)?;
    store.set_meta("login", &login)?;
    Ok(login)
}

/// Reads `prs` from GitHub now, outside the poll rounds; returns the number of new events.
pub fn read_now(store: &mut Store, config: &Config, prs: &[PrRef]) -> Result<usize> {
    let me = login(store, &config.gh)?;
    let snapshots: Vec<_> = github::fetch(&config.gh, prs)?.into_iter().collect::<Result<_, String>>().map_err(anyhow::Error::msg)?;
    apply(store, &snapshots, &me, &now())
}

/// Reads every watched pull request once.
pub fn poll_once(store: &mut Store, config: &Config) -> Result<Report> {
    let me = login(store, &config.gh)?;
    let watched = store.watched()?;
    let mut report = Report { polled: watched.len(), ..Report::default() };
    let mut snapshots = Vec::new();
    for result in github::fetch(&config.gh, &watched)? {
        match result {
            Ok(snapshot) => snapshots.push(snapshot),
            Err(error) => report.errors.push(error),
        }
    }
    let now = now();
    report.new_events = apply(store, &snapshots, &me, &now)?;
    crate::merge::after_poll(store, &config.merge, Utc::now(), Local::now())?;
    store.prune_monitors(&crate::sessions::process_alive, &now)?;
    store.flag_dead_sessions(&crate::sessions::process_alive, &now)?;
    store.set_meta("last_poll", &now)?;
    Ok(report)
}

/// Runs the configured searches and adds the pull requests found; returns how many were new.
pub fn discover(store: &Store, config: &Config) -> Result<usize> {
    let now = now();
    let mut added = 0;
    for search in &config.discover {
        for pr in github::search(&config.gh, &search.query)? {
            if store.is_forgotten(&pr)? {
                continue;
            }
            let known = store.pr_id(&pr)?.is_some();
            let id = store.add_pr(&pr, &now)?;
            if !known {
                added += 1;
                if !search.group.is_empty() {
                    store.add_to_group(store.ensure_group(&search.group, &search.kind)?, id)?;
                }
            }
        }
    }
    Ok(added)
}

/// Polls until stopped, inside the schedule; a failed round is logged and the next one runs.
pub fn run(store: &mut Store, config: &Config) -> Result<()> {
    let mut round: u64 = 0;
    loop {
        if config.schedule.is_open(Local::now()) {
            if round.is_multiple_of(DISCOVER_EVERY) {
                match discover(store, config) {
                    Ok(added) if added > 0 => eprintln!("{} found {added} new pull requests", now()),
                    Ok(_) => {}
                    Err(error) => eprintln!("{} discovery failed: {error:#}", now()),
                }
            }
            match poll_once(store, config) {
                Ok(report) => {
                    if report.new_events > 0 || !report.errors.is_empty() {
                        eprintln!("{} polled {}, {} new events", now(), report.polled, report.new_events);
                    }
                    for error in report.errors {
                        eprintln!("{} {error}", now());
                    }
                }
                Err(error) => eprintln!("{} poll failed: {error:#}", now()),
            }
            round += 1;
        }
        // A rest asked for in the working hours slows the poller down; events still go into the store.
        let resting = crate::rest::asked_until(store, chrono::Utc::now()).ok().flatten().is_some();
        let seconds = if resting { config.schedule.rest_interval_seconds } else { config.schedule.interval_seconds };
        // The rest of the round is slept in short steps: an answer to "resume it" is acted on within seconds.
        let until = std::time::Instant::now() + Duration::from_secs(seconds);
        loop {
            // The config is read again for each step: a setting added while the poller runs (a folder for the fresh session) counts at once.
            let current = Config::load().unwrap_or_else(|_| config.clone());
            let terminal = crate::resume::Tmux { session: current.resume.tmux_session.clone() };
            match crate::resume::handle_answered(store, &current, &terminal, &now(), crate::resume::patience(&current)) {
                Ok(_) => {}
                Err(error) => eprintln!("{} resume failed: {error:#}", now()),
            }
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_secs(3)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::tests::snapshot;

    #[test]
    fn changes_between_two_polls_are_reported_even_across_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bantou.db");
        {
            let mut store = Store::open(&path).unwrap();
            assert_eq!(apply(&mut store, &[snapshot("abc", "MERGEABLE", "SUCCESS")], "dev", "t1").unwrap(), 3);
        }
        // A new process finds the stored snapshot and reports what happened in between.
        let mut store = Store::open(&path).unwrap();
        let mut later = snapshot("def", "MERGEABLE", "FAILURE");
        later.review_decision = "CHANGES_REQUESTED".to_string();
        assert_eq!(apply(&mut store, &[later], "dev", "t2").unwrap(), 3);
        let kinds: Vec<_> = store.events(true, 10).unwrap().into_iter().map(|event| event.kind).collect();
        assert_eq!(kinds.len(), 3);
        for kind in ["new_head", "decision", "ci_failed"] {
            assert!(kinds.iter().any(|found| found == kind), "{kind} missing from {kinds:?}");
        }
    }
}
