//! Marks: what the agent that runs the desk wants shown on a pull request or a group.
//!
//! The agent chooses the name, the text and the colour; their meaning is the agent's. The desk
//! shows a mark and applies only the mechanical switches the agent set on it: keep the pull
//! request from being ready, say whose move it is, leave a failed check out of the judgment.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;
use serde::Serialize;

use crate::store::Store;

/// The target of a mark about the whole desk, not one pull request or group.
pub const DESK: &str = "desk";
/// The mark that is the agent's update on its target: shown as the details, not as a tag.
pub const SUMMARY: &str = "summary";
/// The colours a mark can have.
pub const COLOURS: &[&str] = &["red", "orange", "yellow", "green", "blue", "purple", "grey"];
/// The sides a mark can say the pull request waits on.
pub const TURNS: &[&str] = &["ours", "theirs"];

/// One mark on a pull request (`owner/name#number`), a group (`group:<name>`) or the desk (`desk`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Mark {
    pub name: String,
    pub text: String,
    pub colour: String,
    /// The pull request is not ready to merge while the mark stands.
    pub holds_merge: bool,
    /// `ours` or `theirs`: whose move it is, until somebody else writes on the pull request.
    pub turn: String,
    /// The name of a failed check that does not count against the pull request.
    pub excuses_check: String,
    /// The commit the mark was made for; empty when it is about no commit in particular.
    pub head: String,
    pub at: String,
    /// The session that set it.
    pub by: String,
}

impl Mark {
    /// Whether the mark was made for a commit that is no longer the head.
    pub fn outdated(&self, head: &str) -> bool {
        !self.head.is_empty() && self.head != head
    }
}

impl Store {
    /// Puts `mark` on `target`, replacing the mark of the same name; an empty text takes it off.
    pub fn set_mark(&self, target: &str, mark: &Mark) -> Result<()> {
        anyhow::ensure!(!mark.name.trim().is_empty(), "a mark needs a name");
        anyhow::ensure!(
            mark.colour.is_empty() || COLOURS.contains(&mark.colour.as_str()),
            "unknown colour `{}`; use one of {COLOURS:?}",
            mark.colour
        );
        anyhow::ensure!(mark.turn.is_empty() || TURNS.contains(&mark.turn.as_str()), "`turn` is one of {TURNS:?}");
        if mark.text.trim().is_empty() {
            self.conn.execute("DELETE FROM mark WHERE target = ?1 AND name = ?2", params![target, mark.name])?;
            return Ok(());
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO mark (target, name, text, colour, holds_merge, turn, excuses_check, head, at, by) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                target,
                mark.name,
                mark.text,
                mark.colour,
                mark.holds_merge,
                mark.turn,
                mark.excuses_check,
                mark.head,
                mark.at,
                mark.by
            ],
        )?;
        Ok(())
    }

    /// Every mark, by target, oldest first.
    pub fn marks(&self) -> Result<HashMap<String, Vec<Mark>>> {
        let mut statement = self
            .conn
            .prepare("SELECT target, name, text, colour, holds_merge, turn, excuses_check, head, at, by FROM mark ORDER BY at, name")?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    Mark {
                        name: row.get(1)?,
                        text: row.get(2)?,
                        colour: row.get(3)?,
                        holds_merge: row.get(4)?,
                        turn: row.get(5)?,
                        excuses_check: row.get(6)?,
                        head: row.get(7)?,
                        at: row.get(8)?,
                        by: row.get(9)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut marks: HashMap<String, Vec<Mark>> = HashMap::new();
        for (target, mark) in rows {
            marks.entry(target).or_default().push(mark);
        }
        Ok(marks)
    }
}
