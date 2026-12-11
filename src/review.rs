//! Reviews: which rules a pull request is reviewed by, and the points a review raised.
//!
//! A point lives until it is checked again: `open` when raised, `addressed` when the author says
//! it is fixed, `verified` when a reviewer confirmed the fix on a head, `wontfix` when it was
//! decided not to act. Open and addressed points show on the board as not fully addressed.

use std::collections::HashMap;

use anyhow::{Context, Result};
use rusqlite::params;
use serde_json::{json, Value};

use crate::config;
use crate::github;
use crate::model::PrRef;
use crate::store::Store;

/// The rules used when a repository has none.
pub const DEFAULT_RULES: &str = include_str!("../rules/default.md");

/// The states of a review point.
pub const POINT_STATES: &[&str] = &["open", "addressed", "verified", "wontfix", "invalid"];

/// One point a review raised.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Point {
    pub id: i64,
    /// The head the point was raised on.
    pub head: String,
    pub text: String,
    /// File and line, or a link.
    pub place: String,
    pub by: String,
    pub status: String,
    /// The head on which the status was last set.
    pub checked_head: String,
}

impl Store {
    /// Records a point raised on the current head of a pull request.
    pub fn add_point(&self, pr: &PrRef, text: &str, place: &str, by: &str, now: &str) -> Result<i64> {
        anyhow::ensure!(!text.trim().is_empty(), "a review point needs a text");
        let row = self.get_pr(pr)?.with_context(|| format!("{pr} is not watched"))?;
        self.conn.execute(
            "INSERT INTO review_point (pr_id, head, text, place, by, checked_head, at) VALUES (?1, ?2, ?3, ?4, ?5, ?2, ?6)",
            params![row.id, row.head_sha, text, place, by, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Sets the state of a point, as seen on the current head of its pull request.
    pub fn set_point(&self, id: i64, status: &str) -> Result<()> {
        anyhow::ensure!(POINT_STATES.contains(&status), "unknown state `{status}`; use one of {POINT_STATES:?}");
        let changed = self.conn.execute(
            "UPDATE review_point SET status = ?2, checked_head = (SELECT head_sha FROM pr WHERE pr.id = review_point.pr_id) WHERE id = ?1",
            params![id, status],
        )?;
        anyhow::ensure!(changed == 1, "there is no review point {id}");
        Ok(())
    }

    /// The points of a pull request, oldest first.
    pub fn points(&self, pr: &PrRef) -> Result<Vec<Point>> {
        let mut statement =
            self.conn.prepare("SELECT id, head, text, place, by, status, checked_head FROM review_point WHERE pr_id = ?1 ORDER BY id")?;
        let rows = statement
            .query_map(params![self.require_pr_id(pr)?], |row| {
                Ok(Point {
                    id: row.get(0)?,
                    head: row.get(1)?,
                    text: row.get(2)?,
                    place: row.get(3)?,
                    by: row.get(4)?,
                    status: row.get(5)?,
                    checked_head: row.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// How many points of each pull request are not settled: raised, or said to be fixed but not verified.
    pub fn open_point_counts(&self) -> Result<HashMap<i64, usize>> {
        let mut statement =
            self.conn.prepare("SELECT pr_id, COUNT(*) FROM review_point WHERE status IN ('open', 'addressed') GROUP BY pr_id")?;
        let rows =
            statement.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)? as usize)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }
}

/// The request that asks which of `files` exist at `base` of a repository.
fn rules_query(pr: &PrRef, base: &str, files: &[String]) -> String {
    let objects: String = files
        .iter()
        .enumerate()
        .map(|(index, file)| format!("f{index}: object(expression: {}) {{ ... on Blob {{ byteSize }} }} ", json!(format!("{base}:{file}"))))
        .collect();
    format!("query {{ repository(owner: {}, name: {}) {{ {objects}}} }}", json!(pr.owner()), json!(pr.name()))
}

/// The files of `files` that the response reports as existing, in order.
fn rules_found(response: &Value, files: &[String]) -> Vec<String> {
    let repository = &response["data"]["repository"];
    files
        .iter()
        .enumerate()
        .filter(|(index, _)| repository[format!("f{index}")]["byteSize"].is_number())
        .map(|(_, file)| file.clone())
        .collect()
}

/// The rules a review of `pr` follows: the repository's own files at the base branch, or the default rules.
pub fn rules(store: &Store, gh: &str, review: &config::Review, pr: &PrRef) -> Result<Value> {
    let row = store.get_pr(pr)?.with_context(|| format!("{pr} is not watched"))?;
    anyhow::ensure!(!row.base_branch.is_empty(), "{pr} has not been polled yet, so its base branch is not known");
    let response = github::run_graphql(gh, &rules_query(pr, &row.base_branch, &review.rules_files))?;
    let found = rules_found(&response, &review.rules_files);
    if !found.is_empty() {
        let read = format!("gh api repos/{}/contents/<file>?ref={} -H 'Accept: application/vnd.github.raw'", pr.repo, row.base_branch);
        return Ok(json!({
            "source": "repository", "base": row.base_branch, "files": found, "read_with": read,
            "note": "Read these at the base branch, not from the pull request's own branch: a pull request cannot relax its own rules.",
        }));
    }
    let text = if review.default_rules.is_empty() {
        DEFAULT_RULES.to_string()
    } else {
        std::fs::read_to_string(&review.default_rules)
            .with_context(|| format!("could not read the default rules `{}`", review.default_rules))?
    };
    Ok(json!({ "source": "default", "note": "The repository has no rules file at its base branch.", "rules": text }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    #[test]
    fn a_point_stays_unsettled_until_it_is_verified() {
        let store = sample_store();
        let pr = PrRef::parse("acme/widgets#3").unwrap();
        let id = store.pr_id(&pr).unwrap().unwrap();
        let first = store.add_point(&pr, "The cache is never invalidated.", "src/cache.rs:40", "reviewer", "t").unwrap();
        let second = store.add_point(&pr, "No test for the empty input.", "", "reviewer", "t").unwrap();
        assert_eq!(store.open_point_counts().unwrap()[&id], 2);
        store.set_point(first, "addressed").unwrap();
        // Said to be fixed is not yet settled.
        assert_eq!(store.open_point_counts().unwrap()[&id], 2);
        store.set_point(first, "verified").unwrap();
        store.set_point(second, "wontfix").unwrap();
        assert!(!store.open_point_counts().unwrap().contains_key(&id));
        let points = store.points(&pr).unwrap();
        assert_eq!((points[0].status.as_str(), points[0].head.as_str(), points[0].checked_head.as_str()), ("verified", "abc", "abc"));
        assert!(store.set_point(first, "done").is_err());
        assert!(store.set_point(999, "open").is_err());
    }

    #[test]
    fn the_rules_request_asks_for_each_file_at_the_base() {
        let pr = PrRef::parse("acme/widgets#3").unwrap();
        let files = vec!["AGENTS.md".to_string(), "docs/RULES.md".to_string()];
        let query = rules_query(&pr, "main", &files);
        assert!(query.contains(r#"repository(owner: "acme", name: "widgets")"#), "{query}");
        assert!(query.contains(r#"f1: object(expression: "main:docs/RULES.md")"#), "{query}");
        let response = json!({ "data": { "repository": { "f0": null, "f1": { "byteSize": 120 } } } });
        assert_eq!(rules_found(&response, &files), ["docs/RULES.md"]);
        assert!(DEFAULT_RULES.contains("What to check"));
    }
}
