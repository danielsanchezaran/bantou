//! Work without a pull request: what each developer session is working on, so the board shows it
//! before there is anything on GitHub to show.
//!
//! A session sets it (`bantou work set "<title>" --branch B --group G --job 51405:running`), the monitor
//! can set it for a session (`set_work`). It shows on the board under its group, or in "At work" when it
//! has none; it becomes the pull request's row when a pull request with the same branch exists, and goes
//! away when the session ends, says it is done, or has not updated it for a day.

use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{json, Value};

use crate::store::Store;

/// Hours without an update after which work is no longer shown.
pub const STALE_HOURS: i64 = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkRow {
    pub session: String,
    /// The session's readable name.
    pub name: String,
    pub title: String,
    pub branch: String,
    pub group: String,
    pub pr: String,
    pub jobs: Vec<Job>,
    pub updated_at: String,
}

/// `51405` or `51405:running`.
pub fn parse_job(text: &str) -> Result<Job> {
    let (id, state) = text.split_once(':').unwrap_or((text, ""));
    anyhow::ensure!(!id.trim().is_empty() && !id.contains(char::is_whitespace), "a job is `<id>` or `<id>:<state>`, not `{text}`");
    Ok(Job { id: id.trim().to_string(), state: state.trim().to_string() })
}

fn jobs_json(jobs: &[Job]) -> String {
    json!(jobs.iter().map(|job| json!({ "id": job.id, "state": job.state })).collect::<Vec<_>>()).to_string()
}

fn jobs_from(text: &str) -> Vec<Job> {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|job| Job {
            id: job["id"].as_str().unwrap_or_default().to_string(),
            state: job["state"].as_str().unwrap_or_default().to_string(),
        })
        .collect()
}

/// What a `set` changes: what is left out stays as it was.
#[derive(Debug, Default, Clone)]
pub struct Change {
    pub title: Option<String>,
    pub branch: Option<String>,
    pub group: Option<String>,
    pub pr: Option<String>,
    /// Jobs to add or update by id.
    pub jobs: Vec<Job>,
    /// Job ids to drop.
    pub drop_jobs: Vec<String>,
}

impl Store {
    /// Sets or changes the work of a session. A first call needs a title.
    pub fn set_work(&self, session: &str, change: &Change, now: &str) -> Result<()> {
        let existing = self.work_of(session)?;
        let title =
            change.title.clone().or_else(|| existing.as_ref().map(|row| row.title.clone())).filter(|title| !title.trim().is_empty());
        let title = title.context("give a title: what is the session working on?")?;
        let mut jobs = existing.as_ref().map(|row| row.jobs.clone()).unwrap_or_default();
        jobs.retain(|job| !change.drop_jobs.contains(&job.id));
        for new in &change.jobs {
            match jobs.iter_mut().find(|job| job.id == new.id) {
                Some(job) if !new.state.is_empty() => job.state = new.state.clone(),
                Some(_) => {}
                None => jobs.push(new.clone()),
            }
        }
        let pick = |new: &Option<String>, old: &dyn Fn(&WorkRow) -> String| {
            new.clone().unwrap_or_else(|| existing.as_ref().map(old).unwrap_or_default())
        };
        self.conn.execute(
            "INSERT INTO work (session_id, title, branch, grp, pr, jobs, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
             ON CONFLICT (session_id) DO UPDATE SET title = ?2, branch = ?3, grp = ?4, pr = ?5, jobs = ?6, updated_at = ?7",
            params![
                session,
                title.trim(),
                pick(&change.branch, &|row| row.branch.clone()),
                pick(&change.group, &|row| row.group.clone()),
                pick(&change.pr, &|row| row.pr.clone()),
                jobs_json(&jobs),
                now
            ],
        )?;
        Ok(())
    }

    /// Takes the work of a session off the board.
    pub fn clear_work(&self, session: &str) -> Result<bool> {
        Ok(self.conn.execute("DELETE FROM work WHERE session_id = ?1", params![session])? > 0)
    }

    pub fn work_of(&self, session: &str) -> Result<Option<WorkRow>> {
        Ok(self.all_work()?.into_iter().find(|row| row.session == session))
    }

    fn all_work(&self) -> Result<Vec<WorkRow>> {
        let mut statement = self.conn.prepare(
            "SELECT w.session_id, COALESCE(s.name, w.session_id), w.title, w.branch, w.grp, w.pr, w.jobs, w.updated_at \
             FROM work w LEFT JOIN session s ON s.id = w.session_id ORDER BY w.updated_at DESC, w.session_id",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok(WorkRow {
                    session: row.get(0)?,
                    name: row.get(1)?,
                    title: row.get(2)?,
                    branch: row.get(3)?,
                    group: row.get(4)?,
                    pr: row.get(5)?,
                    jobs: jobs_from(&row.get::<_, String>(6)?),
                    updated_at: row.get(7)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The work to show at `now`: not a day old, its session not ended, and not already a pull request
    /// on the board (a watched pull request of that number, or one with that branch).
    pub fn work_rows(&self, now: chrono::DateTime<chrono::Utc>) -> Result<Vec<WorkRow>> {
        let prs = self.list_prs()?;
        let mut shown = Vec::new();
        for row in self.all_work()? {
            let fresh = chrono::DateTime::parse_from_rfc3339(&row.updated_at)
                .is_ok_and(|at| (now - at.with_timezone(&chrono::Utc)).num_hours() < STALE_HOURS);
            let ended = self.session(&row.session)?.is_some_and(|session| !session.ended_at.is_empty());
            let is_pr = prs.iter().any(|pr| {
                pr.state != "CLOSED"
                    && ((!row.pr.is_empty() && pr.pr.to_string() == row.pr) || (!row.branch.is_empty() && pr.head_branch == row.branch))
            });
            if fresh && !ended && !is_pr {
                shown.push(row);
            }
        }
        Ok(shown)
    }
}

/// The age of an update as a short word: `5m`, `3h`, `2d`.
pub fn age(updated_at: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(updated_at) else { return String::new() };
    let minutes = (now - at.with_timezone(&chrono::Utc)).num_minutes().max(0);
    match minutes {
        0..=59 => format!("{minutes}m"),
        60..=1439 => format!("{}h", minutes / 60),
        _ => format!("{}d", minutes / 1440),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn at(text: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(text).unwrap().to_utc()
    }

    #[test]
    fn jobs_are_an_id_with_an_optional_state() {
        assert_eq!(parse_job("51405:running").unwrap(), Job { id: "51405".into(), state: "running".into() });
        assert_eq!(parse_job("7").unwrap().state, "");
        assert!(parse_job(":x").is_err() && parse_job("a b").is_err());
        assert_eq!(age("2030-01-01T00:00:00Z", at("2030-01-01T00:05:00Z")), "5m");
        assert_eq!(age("2030-01-01T00:00:00Z", at("2030-01-01T03:00:00Z")), "3h");
        assert_eq!(age("2030-01-01T00:00:00Z", at("2030-01-03T03:00:00Z")), "2d");
    }

    #[test]
    fn a_session_sets_changes_and_clears_its_work_and_what_is_left_out_stays() {
        let store = sample_store();
        let change = Change {
            title: Some("Move the controllers".into()),
            branch: Some("feat/controllers".into()),
            group: Some("chain".into()),
            jobs: vec![parse_job("51405:queued").unwrap()],
            ..Default::default()
        };
        assert!(store.set_work("s1", &Change::default(), "2030-01-01T00:00:00Z").is_err(), "a first call needs a title");
        store.set_work("s1", &change, "2030-01-01T00:00:00Z").unwrap();
        store
            .set_work(
                "s1",
                &Change { jobs: vec![parse_job("51405:running").unwrap(), parse_job("51406").unwrap()], ..Default::default() },
                "2030-01-01T01:00:00Z",
            )
            .unwrap();
        let row = store.work_of("s1").unwrap().unwrap();
        assert_eq!((row.title.as_str(), row.branch.as_str(), row.group.as_str()), ("Move the controllers", "feat/controllers", "chain"));
        assert_eq!(row.jobs, vec![parse_job("51405:running").unwrap(), parse_job("51406").unwrap()]);
        store.set_work("s1", &Change { drop_jobs: vec!["51405".into()], ..Default::default() }, "2030-01-01T02:00:00Z").unwrap();
        assert_eq!(store.work_of("s1").unwrap().unwrap().jobs.len(), 1);
        assert!(store.clear_work("s1").unwrap() && !store.clear_work("s1").unwrap());
    }

    #[test]
    fn work_shows_until_it_is_a_pull_request_the_session_ends_or_a_day_passes() {
        let store = sample_store();
        let now = at("2030-01-01T12:00:00Z");
        let set = |session: &str, branch: &str, pr: &str, when: &str| {
            let change = Change {
                title: Some(format!("work of {session}")),
                branch: Some(branch.into()),
                pr: Some(pr.into()),
                ..Default::default()
            };
            store.set_work(session, &change, when).unwrap();
        };
        set("s1", "feat/new", "", "2030-01-01T11:00:00Z");
        assert_eq!(store.work_rows(now).unwrap().len(), 1);
        // A watched pull request with that number or that branch replaces it.
        set("s2", "", "acme/widgets#1", "2030-01-01T11:00:00Z");
        let branch = store.list_prs().unwrap()[0].head_branch.clone();
        set("s3", &branch, "", "2030-01-01T11:00:00Z");
        assert_eq!(store.work_rows(now).unwrap().iter().map(|row| row.session.as_str()).collect::<Vec<_>>(), ["s1"]);
        // A day without an update, and a session that ended.
        set("s4", "feat/old", "", "2029-12-30T00:00:00Z");
        assert_eq!(store.work_rows(now).unwrap().len(), 1);
        store.register_session("s1", "developer", "/w", "", "2030-01-01T10:00:00Z").unwrap();
        store.end_session("s1", "2030-01-01T11:30:00Z").unwrap();
        assert!(store.work_rows(now).unwrap().is_empty());
    }
}
