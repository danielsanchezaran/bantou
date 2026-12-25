//! The desk's single SQLite file: the only place state lives.

use std::collections::HashSet;
use std::path::Path;

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::model::{Check, PrRef, PrSnapshot};

/// Schema changes in order; `PRAGMA user_version` records how many have run.
const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE pr (
  id INTEGER PRIMARY KEY,
  repo TEXT NOT NULL,
  number INTEGER NOT NULL,
  title TEXT NOT NULL DEFAULT '',
  url TEXT NOT NULL DEFAULT '',
  author TEXT NOT NULL DEFAULT '',
  state TEXT NOT NULL DEFAULT '',
  is_draft INTEGER NOT NULL DEFAULT 0,
  review_decision TEXT NOT NULL DEFAULT '',
  mergeable TEXT NOT NULL DEFAULT 'UNKNOWN',
  mergeable_pending TEXT,
  merge_state TEXT NOT NULL DEFAULT '',
  head_sha TEXT NOT NULL DEFAULT '',
  head_branch TEXT NOT NULL DEFAULT '',
  base_branch TEXT NOT NULL DEFAULT '',
  updated_at TEXT NOT NULL DEFAULT '',
  additions INTEGER NOT NULL DEFAULT 0,
  deletions INTEGER NOT NULL DEFAULT 0,
  changed_files INTEGER NOT NULL DEFAULT 0,
  ci_state TEXT NOT NULL DEFAULT '',
  unresolved_threads INTEGER NOT NULL DEFAULT 0,
  watch INTEGER NOT NULL DEFAULT 1,
  merge_mode TEXT NOT NULL DEFAULT 'ask',
  added_at TEXT NOT NULL,
  polled_at TEXT,
  UNIQUE (repo, number)
);
CREATE TABLE check_run (
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  name TEXT NOT NULL,
  conclusion TEXT NOT NULL,
  url TEXT NOT NULL,
  PRIMARY KEY (pr_id, name)
);
CREATE TABLE head (
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  sha TEXT NOT NULL,
  seen_at TEXT NOT NULL,
  additions INTEGER NOT NULL,
  deletions INTEGER NOT NULL,
  changed_files INTEGER NOT NULL,
  PRIMARY KEY (pr_id, sha)
);
CREATE TABLE pr_event (
  id INTEGER PRIMARY KEY,
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  actor TEXT NOT NULL,
  summary TEXT NOT NULL,
  url TEXT NOT NULL,
  external_id TEXT NOT NULL,
  at TEXT NOT NULL,
  own INTEGER NOT NULL DEFAULT 0,
  seen_by_user INTEGER NOT NULL DEFAULT 0,
  seen_by_monitor INTEGER NOT NULL DEFAULT 0,
  UNIQUE (pr_id, kind, external_id)
);
CREATE TABLE grp (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL DEFAULT 'mine',
  description TEXT NOT NULL DEFAULT '',
  position INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE grp_pr (
  grp_id INTEGER NOT NULL REFERENCES grp(id) ON DELETE CASCADE,
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  position INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (grp_id, pr_id)
);
CREATE TABLE edge (
  from_pr INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  to_pr INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  kind TEXT NOT NULL,
  detail TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (from_pr, to_pr, kind)
);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
"#,
    r#"
CREATE TABLE item (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  title TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  options TEXT NOT NULL DEFAULT '[]',
  refs TEXT NOT NULL DEFAULT '[]',
  action TEXT NOT NULL DEFAULT '',
  created_by TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'open',
  answer TEXT NOT NULL DEFAULT '',
  answer_source TEXT NOT NULL DEFAULT '',
  answered_at TEXT NOT NULL DEFAULT '',
  delivered INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE note (
  id INTEGER PRIMARY KEY,
  target TEXT NOT NULL,
  text TEXT NOT NULL,
  by TEXT NOT NULL DEFAULT '',
  at TEXT NOT NULL
);
"#,
    r#"
CREATE TABLE session (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL UNIQUE,
  role TEXT NOT NULL,
  cwd TEXT NOT NULL DEFAULT '',
  socket TEXT NOT NULL DEFAULT '',
  started_at TEXT NOT NULL,
  last_seen TEXT NOT NULL,
  ended_at TEXT NOT NULL DEFAULT ''
);
CREATE TABLE pr_owner (
  pr_id INTEGER PRIMARY KEY REFERENCES pr(id) ON DELETE CASCADE,
  session TEXT NOT NULL
);
CREATE TABLE follow (
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  session TEXT NOT NULL,
  PRIMARY KEY (pr_id, session)
);
CREATE TABLE task (
  id INTEGER PRIMARY KEY,
  kind TEXT NOT NULL,
  pr TEXT NOT NULL DEFAULT '',
  from_session TEXT NOT NULL,
  to_session TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'open',
  created_at TEXT NOT NULL,
  closed_at TEXT NOT NULL DEFAULT ''
);
CREATE TABLE task_msg (
  id INTEGER PRIMARY KEY,
  task_id INTEGER NOT NULL REFERENCES task(id) ON DELETE CASCADE,
  from_session TEXT NOT NULL,
  to_session TEXT NOT NULL,
  text TEXT NOT NULL,
  at TEXT NOT NULL,
  read_at TEXT NOT NULL DEFAULT ''
);
CREATE INDEX task_msg_unread ON task_msg (to_session, read_at);
"#,
    r#"
CREATE TABLE slack_channel (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL DEFAULT ''
);
CREATE TABLE slack_thread (
  id INTEGER PRIMARY KEY,
  channel TEXT NOT NULL,
  thread_ts TEXT NOT NULL,
  url TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL DEFAULT '',
  UNIQUE (channel, thread_ts)
);
CREATE TABLE slack_link (
  thread_id INTEGER NOT NULL REFERENCES slack_thread(id) ON DELETE CASCADE,
  target TEXT NOT NULL,
  PRIMARY KEY (thread_id, target)
);
CREATE TABLE slack_msg (
  id INTEGER PRIMARY KEY,
  thread_id INTEGER NOT NULL REFERENCES slack_thread(id) ON DELETE CASCADE,
  ts TEXT NOT NULL,
  user TEXT NOT NULL,
  text TEXT NOT NULL,
  url TEXT NOT NULL DEFAULT '',
  UNIQUE (thread_id, ts)
);
CREATE TABLE decision (
  id INTEGER PRIMARY KEY,
  text TEXT NOT NULL,
  by TEXT NOT NULL,
  source TEXT NOT NULL DEFAULT '',
  refs TEXT NOT NULL DEFAULT '[]',
  at TEXT NOT NULL
);
CREATE TABLE person (
  name TEXT PRIMARY KEY,
  github TEXT NOT NULL DEFAULT '',
  slack TEXT NOT NULL DEFAULT ''
);
CREATE TABLE ping (
  id INTEGER PRIMARY KEY,
  pr TEXT NOT NULL,
  person TEXT NOT NULL,
  place TEXT NOT NULL DEFAULT '',
  at TEXT NOT NULL
);
"#,
    r#"
CREATE TABLE pr_flag (
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  flag TEXT NOT NULL,
  value TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (pr_id, flag)
);
CREATE TABLE review_point (
  id INTEGER PRIMARY KEY,
  pr_id INTEGER NOT NULL REFERENCES pr(id) ON DELETE CASCADE,
  head TEXT NOT NULL,
  text TEXT NOT NULL,
  place TEXT NOT NULL DEFAULT '',
  by TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'open',
  checked_head TEXT NOT NULL DEFAULT '',
  at TEXT NOT NULL
);
"#,
    r#"
ALTER TABLE person ADD COLUMN note TEXT NOT NULL DEFAULT '';
UPDATE edge SET kind = 'base_of' WHERE kind = 'stacked_on';
UPDATE edge SET kind = 'pinned_by' WHERE kind = 'pins';
"#,
    r#"
ALTER TABLE decision ADD COLUMN done INTEGER NOT NULL DEFAULT 0;
"#,
    r#"
CREATE TABLE mark (
  target TEXT NOT NULL,
  name TEXT NOT NULL,
  text TEXT NOT NULL,
  colour TEXT NOT NULL DEFAULT '',
  holds_merge INTEGER NOT NULL DEFAULT 0,
  turn TEXT NOT NULL DEFAULT '',
  excuses_check TEXT NOT NULL DEFAULT '',
  head TEXT NOT NULL DEFAULT '',
  at TEXT NOT NULL,
  PRIMARY KEY (target, name)
);
INSERT INTO mark (target, name, text, colour, holds_merge, at)
  SELECT p.repo || '#' || p.number, 'hold', f.value, 'red', 1, COALESCE(p.polled_at, '') FROM pr_flag f JOIN pr p ON p.id = f.pr_id WHERE f.flag = 'hold';
INSERT INTO mark (target, name, text, colour, turn, at)
  SELECT p.repo || '#' || p.number, 'waiting', substr(f.value, instr(f.value, char(9)) + 1), 'yellow', 'theirs', substr(f.value, 1, instr(f.value, char(9)) - 1)
  FROM pr_flag f JOIN pr p ON p.id = f.pr_id WHERE f.flag = 'waiting_on';
INSERT INTO mark (target, name, text, colour, excuses_check, at)
  SELECT p.repo || '#' || p.number, 'check excused', f.value, 'grey', f.value, COALESCE(p.polled_at, '') FROM pr_flag f JOIN pr p ON p.id = f.pr_id WHERE f.flag = 'excused_checks';
DELETE FROM pr_flag WHERE flag IN ('hold', 'waiting_on', 'excused_checks');
"#,
    r#"
ALTER TABLE mark ADD COLUMN by TEXT NOT NULL DEFAULT '';
DELETE FROM pr_flag WHERE flag = 'threads_unanswered';
"#,
    r#"
CREATE TABLE forgotten (repo TEXT NOT NULL, number INTEGER NOT NULL, PRIMARY KEY (repo, number));
"#,
    r#"
CREATE TABLE desk_msg (
  id INTEGER PRIMARY KEY,
  target TEXT NOT NULL,
  text TEXT NOT NULL,
  at TEXT NOT NULL,
  delivered INTEGER NOT NULL DEFAULT 0
);
"#,
    r#"
ALTER TABLE desk_msg ADD COLUMN by TEXT NOT NULL DEFAULT 'user';
"#,
    r#"
ALTER TABLE item ADD COLUMN closed_at TEXT NOT NULL DEFAULT '';
"#,
    r#"
ALTER TABLE task ADD COLUMN closed_reason TEXT NOT NULL DEFAULT '';
ALTER TABLE task ADD COLUMN commit_sha TEXT NOT NULL DEFAULT '';
"#,
    r#"
ALTER TABLE task ADD COLUMN wait_pr TEXT NOT NULL DEFAULT '';
ALTER TABLE task ADD COLUMN wait_until TEXT NOT NULL DEFAULT '';
"#,
    r#"
CREATE TABLE reviewer (
  id TEXT PRIMARY KEY,
  pr TEXT NOT NULL,
  model TEXT NOT NULL,
  started_at TEXT NOT NULL,
  last_used TEXT NOT NULL DEFAULT '',
  ended_at TEXT NOT NULL DEFAULT '',
  ended_reason TEXT NOT NULL DEFAULT '',
  head TEXT NOT NULL DEFAULT '',
  turns INTEGER NOT NULL DEFAULT 0,
  cost_usd REAL NOT NULL DEFAULT 0,
  runner_pid INTEGER NOT NULL DEFAULT 0
);
ALTER TABLE reviewer ADD COLUMN exec_seconds INTEGER NOT NULL DEFAULT 0;
CREATE TABLE reviewer_job (
  reviewer_id TEXT NOT NULL REFERENCES reviewer(id) ON DELETE CASCADE,
  job TEXT NOT NULL,
  submitted_at TEXT NOT NULL,
  script TEXT NOT NULL,
  PRIMARY KEY (reviewer_id, job)
);
CREATE TABLE reviewer_msg (
  id INTEGER PRIMARY KEY,
  reviewer_id TEXT NOT NULL REFERENCES reviewer(id) ON DELETE CASCADE,
  asked_at TEXT NOT NULL,
  question TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending',
  answered_at TEXT NOT NULL DEFAULT '',
  answer TEXT NOT NULL DEFAULT ''
);
"#,
    r#"
ALTER TABLE item ADD COLUMN checked_at TEXT NOT NULL DEFAULT '';
"#,
    r#"
CREATE TABLE work (
  session_id TEXT PRIMARY KEY,
  title TEXT NOT NULL,
  branch TEXT NOT NULL DEFAULT '',
  grp TEXT NOT NULL DEFAULT '',
  pr TEXT NOT NULL DEFAULT '',
  jobs TEXT NOT NULL DEFAULT '[]',
  updated_at TEXT NOT NULL
);
"#,
    r#"
ALTER TABLE item ADD COLUMN send_at TEXT NOT NULL DEFAULT '';
ALTER TABLE item ADD COLUMN woken_at TEXT NOT NULL DEFAULT '';
"#,
];

/// Flag: a comment after the last push counts as the approval, as the merge policy allows.
pub const FLAG_APPROVED_BY_COMMENT: &str = "approved_by_comment";
/// Flag: the monitor is merging the pull request; the value is the head it merges.
pub const FLAG_MERGING: &str = "merging";
/// Flag: the head at which the pull request was first seen ready; the value is `head time`.
pub const FLAG_READY: &str = "ready";
/// Flag: who is asked for a review and has not given one; the value is the names, comma-separated.
pub const FLAG_REVIEW_REQUESTED: &str = "review_requested";

/// Inbox item kinds: a decision, a post to approve, a merge go, a question across pull requests,
/// something to know, and something that stops the monitor.
pub const ITEM_KINDS: &[&str] = &["decide", "approve_post", "merge_go", "meta", "fyi", "blocked"];

/// One line of the conversation about a pull request or group, by `user` or `agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeskMsg {
    pub by: String,
    pub text: String,
    pub at: String,
    /// For a line of the user's: the monitor has had it.
    pub delivered: bool,
}

/// One inbox item.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ItemRow {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub body: String,
    /// Answers offered to the user; empty means free text.
    pub options: Vec<String>,
    /// What the item is about: `owner/name#number` or `group:<name>`.
    pub refs: Vec<String>,
    /// JSON the desk applies when the user accepts, or empty.
    pub action: String,
    pub created_by: String,
    pub created_at: String,
    /// `open`, `answered`, `done` or `dropped`.
    pub status: String,
    /// The user's words, verbatim.
    pub answer: String,
    /// `inbox` or `chat`.
    pub answer_source: String,
    pub answered_at: String,
    /// For a post to send at an exact time: that time as RFC 3339 in UTC; empty when there is none.
    pub send_at: String,
}

/// An inbox item to create.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewItem {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub options: Vec<String>,
    pub refs: Vec<String>,
    pub action: String,
    pub created_by: String,
    /// For an `approve_post`: the exact time to send it, RFC 3339 with an offset; empty for none.
    pub send_at: String,
}

/// The answers the desk offers when an item brings none.
pub fn default_options(kind: &str) -> Vec<String> {
    let options: &[&str] = match kind {
        "approve_post" => &["post", "drop"],
        "merge_go" => &["go", "hold"],
        "fyi" => &["ok"],
        _ => &[],
    };
    options.iter().map(|option| option.to_string()).collect()
}

fn item_from_row(row: &Row<'_>) -> rusqlite::Result<ItemRow> {
    let list = |text: String| serde_json::from_str::<Vec<String>>(&text).unwrap_or_default();
    Ok(ItemRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        title: row.get(2)?,
        body: row.get(3)?,
        options: list(row.get(4)?),
        refs: list(row.get(5)?),
        action: row.get(6)?,
        created_by: row.get(7)?,
        created_at: row.get(8)?,
        status: row.get(9)?,
        answer: row.get(10)?,
        answer_source: row.get(11)?,
        answered_at: row.get(12)?,
        send_at: row.get(13)?,
    })
}

const ITEM_COLUMNS: &str =
    "id, kind, title, body, options, refs, action, created_by, created_at, status, answer, answer_source, answered_at, send_at";

/// Group kinds: the user's own work, pull requests to review, and others' work a chain depends on.
pub const GROUP_KINDS: &[&str] = &["mine", "review", "depends"];
/// Edge kinds, each read as "`from` <kind> `to`" with `from` the one that comes first: `from` must merge
/// before `to`, `from` is the base `to` is stacked on, or a commit of `from` is pinned by `to`.
pub const EDGE_KINDS: &[&str] = &["merge_before", "base_of", "pinned_by"];

/// What happens when a pull request becomes ready: the user merges, the monitor asks, or the monitor merges.
pub const MERGE_MODES: &[&str] = &["manual", "ask", "auto"];

/// Times of the last activity on a pull request, by side.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    /// Last comment or review by the user.
    pub own: Option<String>,
    /// Last comment or review by anyone else.
    pub others: Option<String>,
    /// Last new head commit.
    pub head: Option<String>,
}

/// One row of `pr`: the last stored state of a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRow {
    pub id: i64,
    pub pr: PrRef,
    pub title: String,
    pub url: String,
    pub author: String,
    pub state: String,
    pub is_draft: bool,
    pub review_decision: String,
    /// The last mergeable value seen in two polls in a row.
    pub mergeable: String,
    /// A different value seen once, waiting for a second poll to confirm it.
    pub mergeable_pending: Option<String>,
    pub merge_state: String,
    pub head_sha: String,
    pub head_branch: String,
    pub base_branch: String,
    pub updated_at: String,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    pub ci_state: String,
    pub unresolved_threads: i64,
    pub watch: bool,
    pub merge_mode: String,
    /// Empty until the first poll.
    pub polled_at: String,
}

/// An event to store; `own` marks one caused by the user's own account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    pub kind: String,
    pub actor: String,
    pub summary: String,
    pub url: String,
    pub external_id: String,
    pub at: String,
    pub own: bool,
}

/// A stored event with its pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRow {
    pub id: i64,
    pub pr: PrRef,
    pub kind: String,
    pub actor: String,
    pub summary: String,
    pub url: String,
    pub at: String,
    pub own: bool,
    pub seen_by_user: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRow {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeRow {
    pub from: PrRef,
    pub to: PrRef,
    pub kind: String,
    pub detail: String,
}

pub struct Store {
    pub(crate) conn: Connection,
}

const PR_COLUMNS: &str = "id, repo, number, title, url, author, state, is_draft, review_decision, mergeable, \
    mergeable_pending, merge_state, head_sha, head_branch, base_branch, updated_at, additions, deletions, \
    changed_files, ci_state, unresolved_threads, watch, merge_mode, polled_at";

fn pr_from_row(row: &Row<'_>) -> rusqlite::Result<PrRow> {
    Ok(PrRow {
        id: row.get(0)?,
        pr: PrRef { repo: row.get(1)?, number: row.get(2)? },
        title: row.get(3)?,
        url: row.get(4)?,
        author: row.get(5)?,
        state: row.get(6)?,
        is_draft: row.get(7)?,
        review_decision: row.get(8)?,
        mergeable: row.get(9)?,
        mergeable_pending: row.get(10)?,
        merge_state: row.get(11)?,
        head_sha: row.get(12)?,
        head_branch: row.get(13)?,
        base_branch: row.get(14)?,
        updated_at: row.get(15)?,
        additions: row.get(16)?,
        deletions: row.get(17)?,
        changed_files: row.get(18)?,
        ci_state: row.get(19)?,
        unresolved_threads: row.get(20)?,
        watch: row.get(21)?,
        merge_mode: row.get(22)?,
        polled_at: row.get::<_, Option<String>>(23)?.unwrap_or_default(),
    })
}

fn event_from_row(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok(EventRow {
        id: row.get(0)?,
        pr: PrRef { repo: row.get(1)?, number: row.get(2)? },
        kind: row.get(3)?,
        actor: row.get(4)?,
        summary: row.get(5)?,
        url: row.get(6)?,
        at: row.get(7)?,
        own: row.get(8)?,
        seen_by_user: row.get(9)?,
    })
}

/// A store made while the reviewer tables were new has them without what came into the same schema
/// change later (`exec_seconds`, `reviewer_job`): the change was already counted as done. This adds
/// what is missing, whatever state the file is in.
fn repair_reviewer_tables(conn: &Connection) -> Result<()> {
    let has_column: bool = conn.prepare("SELECT 1 FROM pragma_table_info('reviewer') WHERE name = 'exec_seconds'")?.exists([])?;
    let has_table: bool = conn.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'reviewer'")?.exists([])?;
    if has_table && !has_column {
        conn.execute_batch("ALTER TABLE reviewer ADD COLUMN exec_seconds INTEGER NOT NULL DEFAULT 0;")?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS reviewer_job (
           reviewer_id TEXT NOT NULL REFERENCES reviewer(id) ON DELETE CASCADE,
           job TEXT NOT NULL,
           submitted_at TEXT NOT NULL,
           script TEXT NOT NULL,
           PRIMARY KEY (reviewer_id, job)
         );",
    )?;
    Ok(())
}

impl Store {
    /// Opens the store at `path`, creating the file and running any schema changes not yet applied.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
        }
        let conn = Connection::open(path).with_context(|| format!("could not open {}", path.display()))?;
        Self::prepare(conn)
    }

    #[cfg(test)]
    pub fn in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(conn: Connection) -> Result<Self> {
        // The poller, the desk and the tool server open the same file at once.
        // The timeout first: switching the journal mode itself needs the lock.
        conn.busy_timeout(std::time::Duration::from_secs(10))?;
        // SQLite answers "locked" at once, without waiting, when two connections both try to switch
        // the journal mode or to upgrade a read into a write: the whole step is tried again.
        let started = std::time::Instant::now();
        loop {
            match Self::set_up(&conn) {
                Err(error) if is_busy(&error) && started.elapsed() < std::time::Duration::from_secs(10) => {
                    let _ = conn.execute_batch("ROLLBACK");
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                done => break done?,
            }
        }
        repair_reviewer_tables(&conn)?;
        let store = Self { conn };
        // Once, when the closing rules arrived: tasks left open by the old way are closed by them.
        if store.meta("zombie_tasks_closed")?.is_none() {
            store.close_zombie_tasks(&chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))?;
            store.set_meta("zombie_tasks_closed", "1")?;
        }
        Ok(store)
    }

    /// The journal mode, foreign keys and the schema changes not yet made.
    fn set_up(conn: &Connection) -> Result<()> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        // Another process may be running the same schema changes: each one takes the write lock first
        // and reads `user_version` under it, so a change already made by the other is skipped.
        for (index, migration) in MIGRATIONS.iter().enumerate() {
            conn.execute_batch("BEGIN IMMEDIATE")?;
            let done: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
            if done as usize > index {
                conn.execute_batch("ROLLBACK")?;
                continue;
            }
            conn.execute_batch(&format!("{migration}\nPRAGMA user_version = {};\nCOMMIT;", index + 1))
                .with_context(|| format!("schema change {} failed", index + 1))?;
        }
        Ok(())
    }

    /// Starts watching `pr`, also one forgotten before; returns its row id. Adding a watched pull request again changes nothing.
    pub fn add_pr(&self, pr: &PrRef, now: &str) -> Result<i64> {
        self.conn.execute("DELETE FROM forgotten WHERE repo = ?1 AND number = ?2", params![pr.repo, pr.number])?;
        self.conn.execute(
            "INSERT INTO pr (repo, number, added_at) VALUES (?1, ?2, ?3) ON CONFLICT (repo, number) DO NOTHING",
            params![pr.repo, pr.number, now],
        )?;
        self.pr_id(pr)?.context("pull request row missing right after insert")
    }

    pub fn pr_id(&self, pr: &PrRef) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row("SELECT id FROM pr WHERE repo = ?1 AND number = ?2", params![pr.repo, pr.number], |row| row.get(0))
            .optional()?)
    }

    /// Row id of a pull request that must already be in the store.
    pub fn require_pr_id(&self, pr: &PrRef) -> Result<i64> {
        self.pr_id(pr)?.with_context(|| format!("{pr} is not in the store; add it first"))
    }

    pub fn get_pr(&self, pr: &PrRef) -> Result<Option<PrRow>> {
        Ok(self
            .conn
            .query_row(&format!("SELECT {PR_COLUMNS} FROM pr WHERE repo = ?1 AND number = ?2"), params![pr.repo, pr.number], pr_from_row)
            .optional()?)
    }

    /// Every pull request in the store, by repository and number.
    pub fn list_prs(&self) -> Result<Vec<PrRow>> {
        let mut statement = self.conn.prepare(&format!("SELECT {PR_COLUMNS} FROM pr ORDER BY repo, number"))?;
        let rows = statement.query_map([], pr_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The pull requests the poller still reads: open ones, and ones never polled.
    pub fn watched(&self) -> Result<Vec<PrRef>> {
        Ok(self.list_prs()?.into_iter().filter(|row| row.watch && row.pr.repo != crate::tour::DEMO_REPO).map(|row| row.pr).collect())
    }

    /// Deletes a pull request's row and what hangs on it, without the memory of having forgotten it
    /// (the tour's demo pull requests).
    pub fn delete_pr_row(&self, pr: &PrRef) -> Result<()> {
        self.conn.execute("DELETE FROM pr WHERE repo = ?1 AND number = ?2", params![pr.repo, pr.number])?;
        Ok(())
    }

    /// Forgets `pr`: discovery no longer adds it back; only adding it by hand does.
    pub fn remove_pr(&self, pr: &PrRef) -> Result<bool> {
        self.conn.execute("INSERT OR IGNORE INTO forgotten (repo, number) VALUES (?1, ?2)", params![pr.repo, pr.number])?;
        Ok(self.conn.execute("DELETE FROM pr WHERE repo = ?1 AND number = ?2", params![pr.repo, pr.number])? > 0)
    }

    pub fn is_forgotten(&self, pr: &PrRef) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM forgotten WHERE repo = ?1 AND number = ?2)",
            params![pr.repo, pr.number],
            |row| row.get(0),
        )?)
    }

    /// Writes one poll of a pull request: its fields, checks, head and events, in one transaction.
    ///
    /// `mergeable` and `mergeable_pending` are the debounced values, not the raw one of `snapshot`.
    /// Events already stored are skipped; returns how many were new. With `as_seen` the events are
    /// stored as already seen, for the first poll of a pull request, whose history is not news.
    pub fn record_poll(
        &mut self,
        snapshot: &PrSnapshot,
        mergeable: &str,
        mergeable_pending: Option<&str>,
        events: &[NewEvent],
        as_seen: bool,
        now: &str,
    ) -> Result<usize> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO pr (repo, number, added_at) VALUES (?1, ?2, ?3) ON CONFLICT (repo, number) DO NOTHING",
            params![snapshot.pr.repo, snapshot.pr.number, now],
        )?;
        let id: i64 =
            tx.query_row("SELECT id FROM pr WHERE repo = ?1 AND number = ?2", params![snapshot.pr.repo, snapshot.pr.number], |row| {
                row.get(0)
            })?;
        tx.execute(
            "UPDATE pr SET title = ?2, url = ?3, author = ?4, state = ?5, is_draft = ?6, review_decision = ?7, \
             mergeable = ?8, mergeable_pending = ?9, merge_state = ?10, head_sha = ?11, head_branch = ?12, \
             base_branch = ?13, updated_at = ?14, additions = ?15, deletions = ?16, changed_files = ?17, \
             ci_state = ?18, unresolved_threads = ?19, watch = ?20, polled_at = ?21 WHERE id = ?1",
            params![
                id,
                snapshot.title,
                snapshot.url,
                snapshot.author,
                snapshot.state,
                snapshot.is_draft,
                snapshot.review_decision,
                mergeable,
                mergeable_pending,
                snapshot.merge_state,
                snapshot.head_sha,
                snapshot.head_branch,
                snapshot.base_branch,
                snapshot.updated_at,
                snapshot.additions,
                snapshot.deletions,
                snapshot.changed_files,
                snapshot.ci_state,
                snapshot.unresolved_threads,
                snapshot.state == "OPEN",
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO pr_flag (pr_id, flag, value) VALUES (?1, ?2, ?3) ON CONFLICT (pr_id, flag) DO UPDATE SET value = ?3",
            params![id, FLAG_REVIEW_REQUESTED, snapshot.requested_reviewers.join(", ")],
        )?;
        tx.execute("DELETE FROM check_run WHERE pr_id = ?1", params![id])?;
        for check in &snapshot.checks {
            // Two runs can share a name after a re-run; the last one listed is the current one.
            tx.execute(
                "INSERT OR REPLACE INTO check_run (pr_id, name, conclusion, url) VALUES (?1, ?2, ?3, ?4)",
                params![id, check.name, check.conclusion, check.url],
            )?;
        }
        tx.execute(
            "INSERT INTO head (pr_id, sha, seen_at, additions, deletions, changed_files) VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT (pr_id, sha) DO UPDATE SET additions = ?4, deletions = ?5, changed_files = ?6",
            params![id, snapshot.head_sha, now, snapshot.additions, snapshot.deletions, snapshot.changed_files],
        )?;
        let mut inserted = 0;
        for event in events {
            inserted += tx.execute(
                "INSERT OR IGNORE INTO pr_event (pr_id, kind, actor, summary, url, external_id, at, own, seen_by_user, seen_by_monitor) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![id, event.kind, event.actor, event.summary, event.url, event.external_id, event.at, event.own, as_seen],
            )?;
        }
        tx.commit()?;
        Ok(inserted)
    }

    pub fn checks(&self, pr_id: i64) -> Result<Vec<Check>> {
        let mut statement = self.conn.prepare("SELECT name, conclusion, url FROM check_run WHERE pr_id = ?1 ORDER BY name")?;
        let rows = statement
            .query_map(params![pr_id], |row| Ok(Check { name: row.get(0)?, conclusion: row.get(1)?, url: row.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Events newest first, at most `limit`; with `unseen_only`, only those the user has not seen.
    pub fn events(&self, unseen_only: bool, limit: usize) -> Result<Vec<EventRow>> {
        let mut statement = self.conn.prepare(
            "SELECT e.id, p.repo, p.number, e.kind, e.actor, e.summary, e.url, e.at, e.own, e.seen_by_user \
             FROM pr_event e JOIN pr p ON p.id = e.pr_id WHERE (?1 = 0 OR e.seen_by_user = 0) \
             ORDER BY e.at DESC, e.id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![unseen_only, limit as i64], event_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// How many events of each pull request the user has not seen, own actions left out.
    pub fn unseen_counts(&self) -> Result<std::collections::HashMap<i64, i64>> {
        let mut statement = self.conn.prepare("SELECT pr_id, COUNT(*) FROM pr_event WHERE seen_by_user = 0 AND own = 0 GROUP BY pr_id")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// For each pull request, when its last comment or review by the user, by others, and its last new head were.
    ///
    /// What a bot writes is nobody's answer, so it does not count for either side.
    pub fn activity(&self) -> Result<std::collections::HashMap<i64, Activity>> {
        let mut statement = self.conn.prepare(
            "SELECT pr_id, \
             MAX(CASE WHEN own = 1 AND kind IN ('review', 'comment', 'review_comment') THEN at END), \
             MAX(CASE WHEN own = 0 AND actor NOT LIKE '%[bot]' AND kind IN ('review', 'comment', 'review_comment') THEN at END), \
             MAX(CASE WHEN kind = 'new_head' THEN at END) FROM pr_event GROUP BY pr_id",
        )?;
        let rows = statement
            .query_map([], |row| Ok((row.get(0)?, Activity { own: row.get(1)?, others: row.get(2)?, head: row.get(3)? })))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Events of one pull request, newest first.
    pub fn pr_events(&self, pr_id: i64, limit: usize) -> Result<Vec<EventRow>> {
        let mut statement = self.conn.prepare(
            "SELECT e.id, p.repo, p.number, e.kind, e.actor, e.summary, e.url, e.at, e.own, e.seen_by_user \
             FROM pr_event e JOIN pr p ON p.id = e.pr_id WHERE e.pr_id = ?1 ORDER BY e.at DESC, e.id DESC LIMIT ?2",
        )?;
        let rows = statement.query_map(params![pr_id, limit as i64], event_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Sets how a ready pull request is merged: `manual`, `ask` or `auto`.
    pub fn set_merge_mode(&self, pr_id: i64, mode: &str) -> Result<()> {
        anyhow::ensure!(MERGE_MODES.contains(&mode), "unknown merge mode `{mode}`; use one of {MERGE_MODES:?}");
        self.conn.execute("UPDATE pr SET merge_mode = ?2 WHERE id = ?1", params![pr_id, mode])?;
        Ok(())
    }

    /// Marks every event of `pr_id` as seen by the user.
    pub fn mark_seen(&self, pr_id: i64) -> Result<()> {
        self.conn.execute("UPDATE pr_event SET seen_by_user = 1 WHERE pr_id = ?1", params![pr_id])?;
        Ok(())
    }

    /// Creates the group if it does not exist; returns its id.
    pub fn ensure_group(&self, name: &str, kind: &str) -> Result<i64> {
        anyhow::ensure!(GROUP_KINDS.contains(&kind), "unknown group kind `{kind}`; use one of {GROUP_KINDS:?}");
        self.conn.execute(
            "INSERT INTO grp (name, kind, position) VALUES (?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM grp)) \
             ON CONFLICT (name) DO NOTHING",
            params![name, kind],
        )?;
        Ok(self.conn.query_row("SELECT id FROM grp WHERE name = ?1", params![name], |row| row.get(0))?)
    }

    /// Removes the group `name`, or every group; the pull requests stay watched.
    pub fn delete_groups(&self, name: Option<&str>) -> Result<()> {
        match name {
            Some(name) => self.conn.execute("DELETE FROM grp WHERE name = ?1", params![name])?,
            None => self.conn.execute("DELETE FROM grp", [])?,
        };
        Ok(())
    }

    pub fn groups(&self) -> Result<Vec<GroupRow>> {
        let mut statement = self.conn.prepare("SELECT id, name, kind, description FROM grp ORDER BY position, id")?;
        let rows = statement
            .query_map([], |row| Ok(GroupRow { id: row.get(0)?, name: row.get(1)?, kind: row.get(2)?, description: row.get(3)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Puts `pr_id` at the end of the group, unless it is already a member.
    pub fn add_to_group(&self, group_id: i64, pr_id: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO grp_pr (grp_id, pr_id, position) \
             VALUES (?1, ?2, (SELECT COALESCE(MAX(position), 0) + 1 FROM grp_pr WHERE grp_id = ?1)) \
             ON CONFLICT (grp_id, pr_id) DO NOTHING",
            params![group_id, pr_id],
        )?;
        Ok(())
    }

    /// Row ids of a group's members in display order.
    pub fn group_members(&self, group_id: i64) -> Result<Vec<i64>> {
        let mut statement = self.conn.prepare("SELECT pr_id FROM grp_pr WHERE grp_id = ?1 ORDER BY position, pr_id")?;
        let rows = statement.query_map(params![group_id], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Row ids of pull requests that belong to no group.
    pub fn ungrouped(&self) -> Result<Vec<i64>> {
        let mut statement = self.conn.prepare("SELECT id FROM pr WHERE id NOT IN (SELECT pr_id FROM grp_pr) ORDER BY repo, number")?;
        let rows = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn add_edge(&self, from: i64, to: i64, kind: &str, detail: &str) -> Result<()> {
        anyhow::ensure!(EDGE_KINDS.contains(&kind), "unknown edge kind `{kind}`; use one of {EDGE_KINDS:?}");
        anyhow::ensure!(from != to, "an edge needs two different pull requests");
        self.conn.execute(
            "INSERT INTO edge (from_pr, to_pr, kind, detail) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT (from_pr, to_pr, kind) DO UPDATE SET detail = ?4",
            params![from, to, kind, detail],
        )?;
        Ok(())
    }

    pub fn edges(&self) -> Result<Vec<EdgeRow>> {
        let mut statement = self.conn.prepare(
            "SELECT f.repo, f.number, t.repo, t.number, e.kind, e.detail FROM edge e \
             JOIN pr f ON f.id = e.from_pr JOIN pr t ON t.id = e.to_pr ORDER BY f.repo, f.number, t.repo, t.number",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok(EdgeRow {
                    from: PrRef { repo: row.get(0)?, number: row.get(1)? },
                    to: PrRef { repo: row.get(2)?, number: row.get(3)? },
                    kind: row.get(4)?,
                    detail: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Adds an inbox item; an item without options gets the defaults of its kind.
    pub fn add_item(&self, item: &NewItem, now: &str) -> Result<i64> {
        anyhow::ensure!(ITEM_KINDS.contains(&item.kind.as_str()), "unknown item kind `{}`; use one of {ITEM_KINDS:?}", item.kind);
        anyhow::ensure!(!item.title.trim().is_empty(), "an item needs a title");
        let send_at = if item.send_at.trim().is_empty() {
            String::new()
        } else {
            anyhow::ensure!(item.kind == "approve_post", "`send_at` belongs to an approve_post item only");
            chrono::DateTime::parse_from_rfc3339(item.send_at.trim())
                .with_context(|| {
                    format!(
                        "`send_at` must be an exact date and time with its offset, such as 2030-01-07T09:30:00+09:00, not `{}`",
                        item.send_at
                    )
                })?
                .with_timezone(&chrono::Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        };
        let options = if item.options.is_empty() { default_options(&item.kind) } else { item.options.clone() };
        self.conn.execute(
            "INSERT INTO item (kind, title, body, options, refs, action, created_by, created_at, send_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                item.kind,
                item.title,
                item.body,
                serde_json::to_string(&options)?,
                serde_json::to_string(&item.refs)?,
                item.action,
                item.created_by,
                now,
                send_at
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Inbox items, oldest first; with a status, only those in it.
    pub fn items(&self, status: Option<&str>) -> Result<Vec<ItemRow>> {
        let mut statement =
            self.conn.prepare(&format!("SELECT {ITEM_COLUMNS} FROM item WHERE (?1 IS NULL OR status = ?1) ORDER BY created_at, id"))?;
        let rows = statement.query_map(params![status], item_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Open items about a target on which the user wrote on the desk after the item was made, or last
    /// kept: their answer may have been given there, as (id, target, title).
    pub fn items_overtaken_by_desk_lines(&self) -> Result<Vec<(i64, String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT i.id, j.value, i.title FROM item i, json_each(i.refs) j WHERE i.status = 'open' AND EXISTS ( \
               SELECT 1 FROM desk_msg d WHERE d.target = j.value AND d.by = 'user' AND d.at > MAX(i.created_at, i.checked_at)) \
             ORDER BY i.id",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Records that an open item was looked at after the user's last desk line and still stands.
    pub fn keep_item(&self, id: i64, now: &str) -> Result<()> {
        let changed = self.conn.execute("UPDATE item SET checked_at = ?2 WHERE id = ?1 AND status = 'open'", params![id, now])?;
        anyhow::ensure!(changed > 0, "item {id} is not open");
        Ok(())
    }

    /// The open items that name `target`, as (id, title).
    pub fn open_items_about(&self, target: &str) -> Result<Vec<(i64, String)>> {
        let mut statement = self
            .conn
            .prepare("SELECT i.id, i.title FROM item i, json_each(i.refs) j WHERE i.status = 'open' AND j.value = ?1 ORDER BY i.id")?;
        let rows = statement.query_map(params![target], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    #[cfg(test)]
    pub fn item(&self, id: i64) -> Result<Option<ItemRow>> {
        Ok(self.conn.query_row(&format!("SELECT {ITEM_COLUMNS} FROM item WHERE id = ?1"), params![id], item_from_row).optional()?)
    }

    /// Records the user's answer to an open item, word for word. `source` is `inbox` or `chat`.
    pub fn answer_item(&self, id: i64, answer: &str, source: &str, now: &str) -> Result<()> {
        anyhow::ensure!(matches!(source, "inbox" | "chat"), "an answer comes from `inbox` or `chat`, not `{source}`");
        // An answer the monitor recorded from the chat is already known to it.
        let changed = self.conn.execute(
            "UPDATE item SET status = 'answered', answer = ?2, answer_source = ?3, answered_at = ?4, delivered = ?5 \
             WHERE id = ?1 AND status = 'open'",
            params![id, answer, source, now, source == "chat"],
        )?;
        anyhow::ensure!(changed == 1, "item {id} is not open");
        Ok(())
    }

    /// Closes an item as `done` (the monitor acted on the answer) or `dropped` (no longer needed).
    pub fn close_item(&self, id: i64, status: &str, now: &str) -> Result<()> {
        anyhow::ensure!(matches!(status, "done" | "dropped"), "an item closes as `done` or `dropped`, not `{status}`");
        let changed = self.conn.execute(
            "UPDATE item SET status = ?2, delivered = 1, closed_at = ?3 WHERE id = ?1 AND status IN ('open', 'answered')",
            params![id, status, now],
        )?;
        anyhow::ensure!(changed == 1, "item {id} is already closed or does not exist");
        Ok(())
    }

    /// Closes an answered item as `done` with a new body (what the desk did about the answer); the
    /// monitor is not told, the desk handled it.
    pub fn finish_item(&self, id: i64, body: &str, now: &str) -> Result<()> {
        self.conn.execute("UPDATE item SET body = ?2 WHERE id = ?1", params![id, body])?;
        self.close_item(id, "done", now)
    }

    /// Puts an answered item back to open with a new body, its answer cleared: the desk could not act
    /// on the answer, and the user can answer again. The monitor is not told.
    pub fn reopen_item(&self, id: i64, body: &str) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE item SET status = 'open', body = ?2, answer = '', answer_source = '', answered_at = '', delivered = 1 WHERE id = ?1 AND status = 'answered'",
            params![id, body],
        )?;
        anyhow::ensure!(changed == 1, "item {id} is not answered");
        Ok(())
    }

    /// Posts whose send time has come and that were not announced yet, without announcing them.
    pub fn due_posts(&self, now: &str) -> Result<Vec<ItemRow>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {ITEM_COLUMNS} FROM item WHERE kind = 'approve_post' AND send_at <> '' AND send_at <= ?1 \
             AND woken_at = '' AND status IN ('open', 'answered') ORDER BY send_at, id"
        ))?;
        let rows = statement.query_map(params![now], item_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Whether `claim_day` was already made for `key` on `day`.
    pub fn day_claimed(&self, key: &str, day: &str) -> Result<bool> {
        Ok(self.meta(key)?.as_deref() == Some(day))
    }

    /// Posts whose exact send time has come (`approve_post` items not yet done or dropped), each handed out
    /// once: they count as announced from now on, also across restarts.
    pub fn take_due_posts(&mut self, now: &str) -> Result<Vec<ItemRow>> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = {
            let mut statement = tx.prepare(&format!(
                "SELECT {ITEM_COLUMNS} FROM item WHERE kind = 'approve_post' AND send_at <> '' AND send_at <= ?1 \
                 AND woken_at = '' AND status IN ('open', 'answered') ORDER BY send_at, id"
            ))?;
            let rows = statement.query_map(params![now], item_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for row in &rows {
            tx.execute("UPDATE item SET woken_at = ?2 WHERE id = ?1", params![row.id, now])?;
        }
        tx.commit()?;
        Ok(rows)
    }

    /// Records that `key` happened on `day`; true only for the first caller of that day.
    pub fn claim_day(&mut self, key: &str, day: &str) -> Result<bool> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let seen: Option<String> = tx.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| row.get(0)).optional()?;
        if seen.as_deref() == Some(day) {
            return Ok(false);
        }
        tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2", params![key, day])?;
        tx.commit()?;
        Ok(true)
    }

    /// Answers the monitor has not received yet; they count as received from now on.
    pub fn take_answers(&mut self) -> Result<Vec<ItemRow>> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = {
            let mut statement = tx.prepare(&format!(
                "SELECT {ITEM_COLUMNS} FROM item WHERE status = 'answered' AND delivered = 0 ORDER BY answered_at, id"
            ))?;
            let rows = statement.query_map([], item_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        tx.execute("UPDATE item SET delivered = 1 WHERE status = 'answered' AND delivered = 0", [])?;
        tx.commit()?;
        Ok(rows)
    }

    /// Events the monitor has not received yet, oldest first, own actions left out; they count as received from now on.
    pub fn take_events(&mut self) -> Result<Vec<EventRow>> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = {
            let mut statement = tx.prepare(
                "SELECT e.id, p.repo, p.number, e.kind, e.actor, e.summary, e.url, e.at, e.own, e.seen_by_user \
                 FROM pr_event e JOIN pr p ON p.id = e.pr_id WHERE e.seen_by_monitor = 0 AND e.own = 0 ORDER BY e.at, e.id",
            )?;
            let rows = statement.query_map([], event_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        tx.execute("UPDATE pr_event SET seen_by_monitor = 1 WHERE seen_by_monitor = 0", [])?;
        tx.commit()?;
        Ok(rows)
    }

    /// Sets a flag on a pull request, or clears it with `None`.
    pub fn set_flag(&self, pr_id: i64, flag: &str, value: Option<&str>) -> Result<()> {
        match value {
            Some(value) => self.conn.execute(
                "INSERT INTO pr_flag (pr_id, flag, value) VALUES (?1, ?2, ?3) ON CONFLICT (pr_id, flag) DO UPDATE SET value = ?3",
                params![pr_id, flag, value],
            )?,
            None => self.conn.execute("DELETE FROM pr_flag WHERE pr_id = ?1 AND flag = ?2", params![pr_id, flag])?,
        };
        Ok(())
    }

    /// Makes `ids` the exact set of pull requests that carry a flag without a value.
    pub fn replace_flags(&self, flag: &str, ids: &HashSet<i64>) -> Result<()> {
        self.conn.execute("DELETE FROM pr_flag WHERE flag = ?1", params![flag])?;
        for id in ids {
            self.set_flag(*id, flag, Some(""))?;
        }
        Ok(())
    }

    /// Whether an item with this stored action exists, in any status.
    pub fn has_item_with_action(&self, action: &str) -> Result<bool> {
        Ok(self.conn.query_row("SELECT EXISTS (SELECT 1 FROM item WHERE action = ?1)", params![action], |row| row.get(0))?)
    }

    /// Withdraws the desk's open merge questions about a pull request, except the one with the action `keep`.
    pub fn drop_merge_questions(&self, pr: &str, keep: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE item SET status = 'dropped', delivered = 1 WHERE status = 'open' AND kind = 'merge_go' AND created_by = 'desk' \
             AND refs = ?1 AND action != COALESCE(?2, '')",
            params![serde_json::to_string(&[pr])?, keep],
        )?;
        Ok(())
    }

    /// The value of a flag for every pull request that has it.
    pub fn flags(&self, flag: &str) -> Result<std::collections::HashMap<i64, String>> {
        let mut statement = self.conn.prepare("SELECT pr_id, value FROM pr_flag WHERE flag = ?1")?;
        let rows = statement.query_map(params![flag], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// The pull requests where somebody else wrote "LGTM" or "looks good" after the last push.
    pub fn lgtm_after_head(&self) -> Result<HashSet<i64>> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT e.pr_id FROM pr_event e WHERE e.own = 0 AND e.kind IN ('review', 'comment') \
             AND (lower(e.summary) LIKE '%lgtm%' OR lower(e.summary) LIKE '%looks good%') \
             AND e.at > COALESCE((SELECT MAX(h.at) FROM pr_event h WHERE h.pr_id = e.pr_id AND h.kind = 'new_head'), '')",
        )?;
        let rows = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Records something the desk itself noticed about a pull request; returns whether it was new.
    /// With `for_monitor` the monitor receives it as a change.
    pub fn add_desk_event(&self, pr_id: i64, kind: &str, summary: &str, external_id: &str, now: &str, for_monitor: bool) -> Result<bool> {
        let inserted = self.conn.execute(
            "INSERT OR IGNORE INTO pr_event (pr_id, kind, actor, summary, url, external_id, at, own, seen_by_user, seen_by_monitor) \
             VALUES (?1, ?2, 'desk', ?3, '', ?4, ?5, 0, 0, ?6)",
            params![pr_id, kind, summary, external_id, now, !for_monitor],
        )?;
        Ok(inserted == 1)
    }

    /// Whether anything waits for the monitor: an event by others, an answer of the user or a message of a session.
    pub fn monitor_has_news(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pr_event WHERE seen_by_monitor = 0 AND own = 0) \
             OR EXISTS (SELECT 1 FROM item WHERE status = 'answered' AND delivered = 0) \
             OR EXISTS (SELECT 1 FROM task_msg WHERE to_session = 'monitor' AND read_at = '') \
             OR EXISTS (SELECT 1 FROM desk_msg WHERE delivered = 0)",
            [],
            |row| row.get(0),
        )?)
    }

    /// Adds a line to the conversation about `target` (a pull request or `group:<name>`); `by` is `user`
    /// or `agent`. A line of the user's waits for the monitor; one of the agent's is delivered as written.
    pub fn add_desk_msg(&self, target: &str, by: &str, text: &str, now: &str) -> Result<()> {
        if by != "user" {
            // An answer means the user's lines before it were read.
            self.conn.execute("UPDATE desk_msg SET delivered = 1 WHERE target = ?1 AND delivered = 0", params![target])?;
        }
        self.conn.execute(
            "INSERT INTO desk_msg (target, by, text, at, delivered) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![target, by, text, now, by != "user"],
        )?;
        Ok(())
    }

    /// The user's lines the monitor has not had yet, as (target, text); each is returned once.
    pub fn take_desk_msgs(&self) -> Result<Vec<(String, String)>> {
        let mut statement = self.conn.prepare("SELECT target, text FROM desk_msg WHERE delivered = 0 ORDER BY id")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        self.conn.execute("UPDATE desk_msg SET delivered = 1 WHERE delivered = 0", [])?;
        Ok(rows)
    }

    /// Everything that happened to a pull request that its summary should show, as (target, time, what):
    /// events of any kind, task messages of other sessions (the monitor's own change nothing), answered or closed inbox items and desk conversation lines.
    pub fn summary_causes(&self) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT p.repo || '#' || p.number, e.at, e.kind || ' by ' || e.actor FROM pr_event e JOIN pr p ON p.id = e.pr_id \
             UNION ALL SELECT t.pr, m.at, 'task message from ' || m.from_session FROM task_msg m JOIN task t ON t.id = m.task_id WHERE t.pr <> '' AND m.from_session <> 'monitor' \
             UNION ALL SELECT j.value, i.answered_at, 'inbox item answered: ' || i.title FROM item i, json_each(i.refs) j WHERE i.answered_at <> '' \
             UNION ALL SELECT j.value, i.closed_at, 'inbox item ' || i.status || ': ' || i.title FROM item i, json_each(i.refs) j WHERE i.closed_at <> '' \
             UNION ALL SELECT target, at, 'desk line by ' || by FROM desk_msg",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Targets whose conversation ends on a line of the user's that the monitor has had and not answered.
    pub fn unanswered_desk_targets(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT target FROM desk_msg m WHERE id = (SELECT MAX(id) FROM desk_msg WHERE target = m.target) \
             AND by = 'user' AND delivered = 1 ORDER BY target",
        )?;
        let rows = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The last lines of the conversation about `target`, oldest first.
    pub fn desk_msgs(&self, target: &str, limit: i64) -> Result<Vec<DeskMsg>> {
        let mut statement =
            self.conn.prepare("SELECT by, text, at, delivered FROM desk_msg WHERE target = ?1 ORDER BY id DESC LIMIT ?2")?;
        let mut rows = statement
            .query_map(params![target, limit], |row| {
                Ok(DeskMsg { by: row.get(0)?, text: row.get(1)?, at: row.get(2)?, delivered: row.get(3)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Whether another person commented on or reviewed a pull request that has a linked Slack thread;
    /// pushes and checks say nothing about the thread.
    pub fn news_on_linked_pr(&self) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM pr_event e JOIN pr p ON p.id = e.pr_id \
             JOIN slack_link l ON l.target = p.repo || '#' || p.number WHERE e.seen_by_monitor = 0 AND e.own = 0 \
             AND e.kind IN ('comment', 'review', 'review_comment'))",
            [],
            |row| row.get(0),
        )?)
    }

    /// Keeps a short fact about a pull request (`owner/name#number`) or a group (`group:<name>`).
    pub fn add_note(&self, target: &str, text: &str, by: &str, now: &str) -> Result<()> {
        self.conn.execute("INSERT INTO note (target, text, by, at) VALUES (?1, ?2, ?3, ?4)", params![target, text, by, now])?;
        Ok(())
    }

    /// Notes about `target`, oldest first, as (time, author, text).
    pub fn notes(&self, target: &str) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.conn.prepare("SELECT at, by, text FROM note WHERE target = ?1 ORDER BY at, id")?;
        let rows = statement
            .query_map(params![target], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn group_by_name(&self, name: &str) -> Result<Option<GroupRow>> {
        Ok(self
            .conn
            .query_row("SELECT id, name, kind, description FROM grp WHERE name = ?1", params![name], |row| {
                Ok(GroupRow { id: row.get(0)?, name: row.get(1)?, kind: row.get(2)?, description: row.get(3)? })
            })
            .optional()?)
    }

    /// Stores `key` with the time `at` unless it is there already; returns whether this call stored it.
    pub fn claim_once(&self, key: &str, at: &str) -> Result<bool> {
        Ok(self.conn.execute("INSERT OR IGNORE INTO meta (key, value) VALUES (?1, ?2)", params![key, at])? == 1)
    }

    /// Drops the hook claims made before `before`.
    pub fn forget_claims(&self, before: &str) -> Result<()> {
        self.conn.execute("DELETE FROM meta WHERE key LIKE 'hook:%' AND value < ?1", params![before])?;
        Ok(())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn
            .execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT (key) DO UPDATE SET value = ?2", params![key, value])?;
        Ok(())
    }

    pub fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM meta WHERE key = ?1", params![key], |row| row.get(0)).optional()?)
    }
}

fn is_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(cause.downcast_ref::<rusqlite::Error>(), Some(rusqlite::Error::SqliteFailure(failure, _)) if failure.code == rusqlite::ErrorCode::DatabaseBusy)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::tests::snapshot;

    #[test]
    fn two_processes_opening_an_empty_database_at_once_both_succeed() {
        // The desk and the poller start together on a new file: one runs the schema changes, the other waits and skips them.
        for round in 0..20 {
            let folder = tempfile::tempdir().unwrap();
            let path = folder.path().join(format!("race{round}.db"));
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
            let openers: Vec<_> = (0..4)
                .map(|_| {
                    let (path, barrier) = (path.clone(), barrier.clone());
                    std::thread::spawn(move || {
                        barrier.wait();
                        Store::open(&path).map(|_| ()).map_err(|error| format!("{error:#}"))
                    })
                })
                .collect();
            for opener in openers {
                opener.join().unwrap().unwrap();
            }
            let store = Store::open(&path).unwrap();
            let version: i64 = store.conn.query_row("PRAGMA user_version", [], |row| row.get(0)).unwrap();
            assert_eq!(version as usize, MIGRATIONS.len());
        }
    }

    fn event(kind: &str, id: &str) -> NewEvent {
        NewEvent {
            kind: kind.to_string(),
            actor: "reviewer".to_string(),
            summary: "text".to_string(),
            url: String::new(),
            external_id: id.to_string(),
            at: "2030-01-02T00:00:00Z".to_string(),
            own: false,
        }
    }

    #[test]
    fn a_store_made_before_the_exec_columns_is_repaired_when_opened() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("old.db");
        {
            let store = Store::open(&path).unwrap();
            // What the store looked like after the first reviewers commit.
            store.conn.execute_batch("DROP TABLE reviewer_job; ALTER TABLE reviewer DROP COLUMN exec_seconds;").unwrap();
            store
                .conn
                .execute("INSERT INTO reviewer (id, pr, model, started_at) VALUES ('r', 'acme/widgets#1', 'sonnet', 't')", [])
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        let seconds: i64 = store.conn.query_row("SELECT exec_seconds FROM reviewer WHERE id = 'r'", [], |row| row.get(0)).unwrap();
        assert_eq!(seconds, 0, "the column exists and the row kept its data");
        store.conn.execute("INSERT INTO reviewer_job (reviewer_id, job, submitted_at, script) VALUES ('r', '1', 't', 's')", []).unwrap();
        // Opening again changes nothing.
        drop(store);
        assert!(Store::open(&path).is_ok());
    }

    #[test]
    fn a_removed_pull_request_stays_forgotten_until_added_by_hand() {
        let store = Store::in_memory().unwrap();
        let pr = PrRef::parse("acme/widgets#1").unwrap();
        store.add_pr(&pr, "t").unwrap();
        assert!(store.remove_pr(&pr).unwrap());
        assert!(store.is_forgotten(&pr).unwrap());
        store.add_pr(&pr, "t").unwrap();
        assert!(!store.is_forgotten(&pr).unwrap());
    }

    #[test]
    fn a_poll_is_stored_and_read_back() {
        let mut store = Store::in_memory().unwrap();
        let snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
        let new = store.record_poll(&snapshot, "MERGEABLE", None, &[event("comment", "C1")], false, "t1").unwrap();
        assert_eq!(new, 1);
        let row = store.get_pr(&snapshot.pr).unwrap().unwrap();
        assert_eq!((row.head_sha.as_str(), row.ci_state.as_str(), row.watch), ("abc", "SUCCESS", true));
        assert_eq!(store.checks(row.id).unwrap().len(), 3);
        assert_eq!(store.unseen_counts().unwrap()[&row.id], 1);
    }

    #[test]
    fn the_same_event_is_stored_once() {
        let mut store = Store::in_memory().unwrap();
        let snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
        let events = [event("comment", "C1"), event("review", "C1")];
        assert_eq!(store.record_poll(&snapshot, "MERGEABLE", None, &events, false, "t1").unwrap(), 2);
        assert_eq!(store.record_poll(&snapshot, "MERGEABLE", None, &events, false, "t2").unwrap(), 0);
    }

    #[test]
    fn first_poll_history_is_not_news() {
        let mut store = Store::in_memory().unwrap();
        let snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
        store.record_poll(&snapshot, "MERGEABLE", None, &[event("comment", "C1")], true, "t1").unwrap();
        assert!(store.unseen_counts().unwrap().is_empty());
        assert!(store.events(true, 10).unwrap().is_empty());
        assert_eq!(store.events(false, 10).unwrap().len(), 1);
    }

    #[test]
    fn a_merged_pull_request_stops_being_watched() {
        let mut store = Store::in_memory().unwrap();
        let mut snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
        store.record_poll(&snapshot, "MERGEABLE", None, &[], true, "t1").unwrap();
        assert_eq!(store.watched().unwrap(), [snapshot.pr.clone()]);
        snapshot.state = "MERGED".to_string();
        store.record_poll(&snapshot, "MERGEABLE", None, &[], false, "t2").unwrap();
        assert!(store.watched().unwrap().is_empty());
    }

    #[test]
    fn groups_keep_member_order_and_edges_are_validated() {
        let store = Store::in_memory().unwrap();
        let a = store.add_pr(&PrRef::parse("acme/widgets#1").unwrap(), "t").unwrap();
        let b = store.add_pr(&PrRef::parse("acme/gears#2").unwrap(), "t").unwrap();
        let c = store.add_pr(&PrRef::parse("acme/gears#3").unwrap(), "t").unwrap();
        let group = store.ensure_group("chain", "mine").unwrap();
        store.add_to_group(group, b).unwrap();
        store.add_to_group(group, a).unwrap();
        store.add_to_group(group, b).unwrap();
        assert_eq!(store.group_members(group).unwrap(), [b, a]);
        assert_eq!(store.ungrouped().unwrap(), [c]);
        store.add_edge(b, a, "merge_before", "").unwrap();
        assert_eq!(store.edges().unwrap()[0].from.number, 2);
        assert!(store.add_edge(a, a, "merge_before", "").is_err());
        assert!(store.add_edge(a, b, "sideways", "").is_err());
        assert!(store.ensure_group("x", "theirs").is_err());
    }

    #[test]
    fn reopening_a_store_keeps_its_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/bantou.db");
        Store::open(&path).unwrap().set_meta("k", "v").unwrap();
        assert_eq!(Store::open(&path).unwrap().meta("k").unwrap().as_deref(), Some("v"));
    }
}
