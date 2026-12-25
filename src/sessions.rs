//! Who does what: the Claude sessions the desk knows, the pull requests they own or follow, and
//! the task threads between them.
//!
//! A task is a thread between two addresses. An address is a session id, `monitor` (whichever
//! session is the monitor now) or `desk` (the tool itself, for automatic notices).

use anyhow::{Context, Result};
use rusqlite::{params, OptionalExtension, Row};

use crate::model::PrRef;
use crate::store::Store;

/// The address of the monitor, whichever session holds the role.
pub const MONITOR: &str = "monitor";
/// The sender of automatic notices.
pub const DESK: &str = "desk";

/// What a task asks for.
pub const TASK_KINDS: &[&str] = &["fix", "reply", "review", "question", "rebase", "notice", "other"];

/// One Claude Code session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SessionRow {
    pub id: String,
    /// A readable handle: the folder name and the first characters of the id.
    pub name: String,
    /// `monitor` or `developer`.
    pub role: String,
    pub cwd: String,
    pub socket: String,
    pub last_seen: String,
    /// Empty while the session runs.
    pub ended_at: String,
}

impl SessionRow {
    /// Where messages for this session go.
    pub fn address(&self) -> &str {
        if self.role == MONITOR {
            MONITOR
        } else {
            &self.id
        }
    }
}

/// One task thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskRow {
    pub id: i64,
    pub kind: String,
    /// `owner/name#number`, or empty for a task about no pull request.
    pub pr: String,
    pub from: String,
    pub to: String,
    /// `open`, `done` or `dropped`.
    pub status: String,
    pub created_at: String,
    /// Why the desk closed it by its own rule (`answered`, `delivered`, `pushed abc1234`, `PR merged`), or empty.
    pub closed_reason: String,
}

/// One message of a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MsgRow {
    pub task_id: i64,
    pub from: String,
    pub to: String,
    pub text: String,
    pub at: String,
    pub read: bool,
}

/// An open task nobody answered: `(task, session name, pull request, sent at, read)`.
pub type UnansweredTask = (i64, String, String, String, bool);

/// What the board shows for the open tasks of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskMark {
    /// Sent, and the receiving session has not read it yet.
    Sent,
    /// Read by the session that has to act.
    InWork,
    /// Parked on purpose: it waits for a pull request to merge or close, or for a time.
    Parked,
}

const SESSION_COLUMNS: &str = "id, name, role, cwd, socket, last_seen, ended_at";

fn session_from_row(row: &Row<'_>) -> rusqlite::Result<SessionRow> {
    Ok(SessionRow {
        id: row.get(0)?,
        name: row.get(1)?,
        role: row.get(2)?,
        cwd: row.get(3)?,
        socket: row.get(4)?,
        last_seen: row.get(5)?,
        ended_at: row.get(6)?,
    })
}

fn task_from_row(row: &Row<'_>) -> rusqlite::Result<TaskRow> {
    Ok(TaskRow {
        id: row.get(0)?,
        kind: row.get(1)?,
        pr: row.get(2)?,
        from: row.get(3)?,
        to: row.get(4)?,
        status: row.get(5)?,
        created_at: row.get(6)?,
        closed_reason: row.get(7)?,
    })
}

const TASK_COLUMNS: &str = "id, kind, pr, from_session, to_session, status, created_at, closed_reason";

impl Store {
    /// Records that a session started or is still alive, and returns it.
    pub fn register_session(&self, id: &str, role: &str, cwd: &str, socket: &str, now: &str) -> Result<SessionRow> {
        anyhow::ensure!(!id.is_empty(), "a session needs an id");
        let folder = std::path::Path::new(cwd).file_name().and_then(|name| name.to_str()).unwrap_or("session");
        let name = format!("{folder}-{}", id.chars().take(4).collect::<String>());
        self.conn.execute(
            "INSERT INTO session (id, name, role, cwd, socket, started_at, last_seen) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6) \
             ON CONFLICT (id) DO UPDATE SET role = CASE WHEN role = 'monitor' THEN role ELSE ?3 END, cwd = ?4, last_seen = ?6, ended_at = '', \
             socket = CASE WHEN ?5 = '' THEN socket ELSE ?5 END",
            params![id, name, role, cwd, socket, now],
        )?;
        self.session(id)?.context("the session was just stored")
    }

    /// Stores a session for an agent without hooks under the name it chose; joining again only refreshes it.
    pub fn join_session(&self, name: &str, cwd: &str, now: &str) -> Result<SessionRow> {
        anyhow::ensure!(!name.trim().is_empty() && name != crate::sessions::MONITOR, "choose a name other than `{name}`");
        self.conn.execute(
            "INSERT INTO session (id, name, role, cwd, socket, started_at, last_seen) VALUES (?1, ?1, 'developer', ?2, '', ?3, ?3) \
             ON CONFLICT (id) DO UPDATE SET cwd = ?2, last_seen = ?3, ended_at = ''",
            params![name, cwd, now],
        )?;
        self.session(name)?.context("the session was just stored")
    }

    /// Records that a session is at work, without changing anything else about it.
    pub fn touch_session(&self, id: &str, now: &str) -> Result<()> {
        self.conn.execute("UPDATE session SET last_seen = ?2 WHERE id = ?1", params![id, now])?;
        Ok(())
    }

    pub fn end_session(&self, id: &str, now: &str) -> Result<()> {
        self.conn.execute("UPDATE session SET ended_at = ?2 WHERE id = ?1", params![id, now])?;
        Ok(())
    }

    /// The session with this id, name or unique start of either.
    pub fn session(&self, key: &str) -> Result<Option<SessionRow>> {
        let exact = self
            .conn
            .query_row(&format!("SELECT {SESSION_COLUMNS} FROM session WHERE id = ?1 OR name = ?1"), params![key], session_from_row)
            .optional()?;
        if exact.is_some() || key.is_empty() {
            return Ok(exact);
        }
        let mut statement = self.conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM session WHERE substr(id, 1, length(?1)) = ?1 OR substr(name, 1, length(?1)) = ?1"
        ))?;
        let mut found = statement.query_map(params![key], session_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        anyhow::ensure!(found.len() <= 1, "`{key}` matches {} sessions; give more of the name", found.len());
        Ok(found.pop())
    }

    /// The sessions that matter now, the running ones first, then the most recently seen: an ended
    /// session is listed only while it owns a pull request or has unread messages.
    pub fn sessions(&self) -> Result<Vec<SessionRow>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM session s WHERE ended_at = '' \
             OR EXISTS (SELECT 1 FROM pr_owner o WHERE o.session = s.id) \
             OR EXISTS (SELECT 1 FROM task_msg m WHERE m.to_session = s.id AND m.read_at = '') \
             ORDER BY ended_at != '', last_seen DESC"
        ))?;
        let rows = statement.query_map([], session_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// A readable name for an address.
    pub fn address_name(&self, address: &str) -> Result<String> {
        if address == MONITOR || address == DESK {
            return Ok(address.to_string());
        }
        Ok(self.session(address)?.map_or_else(|| address.to_string(), |session| session.name))
    }

    /// Makes `session` the owner of a pull request; open threads with the previous owner move to it.
    pub fn set_owner(&self, pr: &PrRef, session: &str) -> Result<()> {
        let pr_id = self.require_pr_id(pr)?;
        let previous = self.owner(pr)?;
        self.conn.execute(
            "INSERT INTO pr_owner (pr_id, session) VALUES (?1, ?2) ON CONFLICT (pr_id) DO UPDATE SET session = ?2",
            params![pr_id, session],
        )?;
        if let Some(previous) = previous.filter(|previous| previous != session) {
            let reference = pr.to_string();
            self.conn.execute(
                "UPDATE task_msg SET to_session = ?2 WHERE to_session = ?1 AND read_at = '' \
                 AND task_id IN (SELECT id FROM task WHERE pr = ?3 AND status = 'open')",
                params![previous, session, reference],
            )?;
            self.conn.execute(
                "UPDATE task SET to_session = ?2 WHERE to_session = ?1 AND pr = ?3 AND status = 'open'",
                params![previous, session, reference],
            )?;
            self.conn.execute(
                "UPDATE task SET from_session = ?2 WHERE from_session = ?1 AND pr = ?3 AND status = 'open'",
                params![previous, session, reference],
            )?;
        }
        Ok(())
    }

    /// The id of the session that owns a pull request.
    pub fn owner(&self, pr: &PrRef) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT o.session FROM pr_owner o JOIN pr p ON p.id = o.pr_id WHERE p.repo = ?1 AND p.number = ?2",
                params![pr.repo, pr.number],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Makes `to` the owner of every pull request `from` owns; their open threads and unread tasks move
    /// with them. Returns how many pull requests moved.
    pub fn take_over(&self, from: &str, to: &str) -> Result<usize> {
        let owned = self.owned_by(from)?;
        for pr in &owned {
            self.set_owner(&pr.parse()?, to)?;
        }
        Ok(owned.len())
    }

    /// Pull requests a session owns, as `owner/name#number`.
    pub fn owned_by(&self, session: &str) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT p.repo, p.number FROM pr_owner o JOIN pr p ON p.id = o.pr_id WHERE o.session = ?1 ORDER BY p.repo, p.number",
        )?;
        let rows = statement
            .query_map(params![session], |row| Ok(format!("{}#{}", row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Has `session` told when the pull request merges, closes or gets new commits.
    pub fn follow(&self, pr: &PrRef, session: &str) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO follow (pr_id, session) VALUES (?1, ?2)", params![self.require_pr_id(pr)?, session])?;
        Ok(())
    }

    /// Starts a thread and returns its id.
    pub fn add_task(&self, kind: &str, pr: &str, from: &str, to: &str, text: &str, now: &str) -> Result<i64> {
        anyhow::ensure!(TASK_KINDS.contains(&kind), "unknown task kind `{kind}`; use one of {TASK_KINDS:?}");
        anyhow::ensure!(!text.trim().is_empty(), "a task needs a text");
        anyhow::ensure!(from != to, "a task goes to another session");
        self.conn.execute(
            "INSERT INTO task (kind, pr, from_session, to_session, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![kind, pr, from, to, now],
        )?;
        let id = self.conn.last_insert_rowid();
        self.conn.execute(
            "INSERT INTO task_msg (task_id, from_session, to_session, text, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, from, to, text, now],
        )?;
        Ok(id)
    }

    pub fn task(&self, id: i64) -> Result<Option<TaskRow>> {
        Ok(self.conn.query_row(&format!("SELECT {TASK_COLUMNS} FROM task WHERE id = ?1"), params![id], task_from_row).optional()?)
    }

    /// Adds a message to a thread; it goes to the other side. On a task that is closed for good the text is
    /// only recorded in the thread (already read, nothing is delivered, the task stays closed); the answer
    /// is false then, true when the task took the message as a live thread.
    pub fn reply_task(&self, id: i64, from: &str, text: &str, now: &str) -> Result<bool> {
        let task = self.task(id)?.with_context(|| format!("there is no task {id}"))?;
        // A task the desk closed because it was answered is opened again by a further word of either side.
        let reopen = task.status == "done" && task.closed_reason == "answered";
        anyhow::ensure!(from == task.from || from == task.to, "task {id} is between other sessions");
        let to = if from == task.from { &task.to } else { &task.from };
        if task.status != "open" && !reopen {
            self.conn.execute(
                "INSERT INTO task_msg (task_id, from_session, to_session, text, at, read_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![id, from, to, text, now],
            )?;
            return Ok(false);
        }
        self.conn.execute(
            "INSERT INTO task_msg (task_id, from_session, to_session, text, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, from, to, text, now],
        )?;
        if reopen {
            self.conn.execute("UPDATE task SET status = 'open', closed_at = '', closed_reason = '' WHERE id = ?1", params![id])?;
        }
        if from == task.to {
            self.close_by_rule_after_reply(&task, text, now)?;
        }
        Ok(true)
    }

    /// The rule that closes a task by its kind when the receiving side has answered: a question (or any
    /// other word that wants only an answer) with the first reply; work (fix, rebase, reply) when the
    /// reply names a commit that is, or becomes, the head of the pull request.
    fn close_by_rule_after_reply(&self, task: &TaskRow, text: &str, now: &str) -> Result<()> {
        // A task parked on purpose waits; its kind's rule does not close it.
        let parked: bool =
            self.conn.query_row("SELECT wait_pr != '' OR wait_until != '' FROM task WHERE id = ?1", params![task.id], |row| row.get(0))?;
        if parked {
            return Ok(());
        }
        match task.kind.as_str() {
            "question" | "other" | "review" => self.close_by_rule(task.id, "answered", now),
            "fix" | "rebase" | "reply" if task.to != MONITOR && task.to != DESK => {
                let Some(sha) = commit_in(text) else { return Ok(()) };
                self.conn.execute("UPDATE task SET commit_sha = ?2 WHERE id = ?1", params![task.id, sha])?;
                if let Some(row) = PrRef::parse(&task.pr).ok().map(|pr| self.get_pr(&pr)).transpose()?.flatten() {
                    self.close_pushed_tasks(&row.pr, &row.head_sha, now)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Parks an open task until `wait_for` (a pull request, `owner/name#number`) merges or closes, or until
    /// `wait_until` (an RFC 3339 time); `none` takes the parking off. A parked task is not named by the
    /// stop-hook checks, and the board shows a pause instead of a spinner.
    pub fn park_task(&self, id: i64, wait_for: &str, wait_until: &str, now: &str) -> Result<()> {
        let task = self.task(id)?.with_context(|| format!("there is no task {id}"))?;
        anyhow::ensure!(task.status == "open", "task {id} is closed");
        if wait_for == "none" || wait_until == "none" {
            self.conn.execute("UPDATE task SET wait_pr = '', wait_until = '' WHERE id = ?1", params![id])?;
            return Ok(());
        }
        let mut pr = String::new();
        if !wait_for.is_empty() {
            let waited = PrRef::parse(wait_for)?;
            match self.get_pr(&waited)? {
                Some(row) if row.state != "OPEN" => {
                    anyhow::bail!("{waited} is already {}; there is nothing to wait for", row.state.to_lowercase())
                }
                Some(_) => {}
                // Not watched yet: it must be, or its merge would never be seen.
                None => {
                    self.add_pr(&waited, now)?;
                }
            }
            pr = waited.to_string();
        }
        let mut until = String::new();
        if !wait_until.is_empty() {
            let time = chrono::DateTime::parse_from_rfc3339(wait_until)
                .with_context(|| format!("`{wait_until}` is not a time like 2030-01-02T15:00:00Z"))?;
            until = time.to_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        }
        anyhow::ensure!(!pr.is_empty() || !until.is_empty(), "give a pull request or a time to wait for");
        self.conn.execute("UPDATE task SET wait_pr = ?2, wait_until = ?3 WHERE id = ?1", params![id, pr, until])?;
        Ok(())
    }

    /// Unparks the tasks that wait for `pr` and tells their sessions that they can go on.
    pub fn unpark_waiting_on(&self, pr: &PrRef, what: &str, now: &str) -> Result<usize> {
        let ids = self.parked_where("wait_pr = ?1", &pr.to_string())?;
        for id in &ids {
            self.unpark(*id, &format!("{pr} {what}"), now)?;
        }
        Ok(ids.len())
    }

    /// Unparks the tasks whose time has come.
    pub fn unpark_due(&self, now: &str) -> Result<usize> {
        let ids = self.parked_where("wait_until != '' AND wait_until <= ?1", now)?;
        for id in &ids {
            self.unpark(*id, "the time you waited for has come", now)?;
        }
        Ok(ids.len())
    }

    fn parked_where(&self, condition: &str, value: &str) -> Result<Vec<i64>> {
        let mut statement = self.conn.prepare(&format!("SELECT id FROM task WHERE status = 'open' AND {condition}"))?;
        let ids = statement.query_map(params![value], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(ids)
    }

    fn unpark(&self, id: i64, why: &str, now: &str) -> Result<()> {
        self.conn.execute("UPDATE task SET wait_pr = '', wait_until = '' WHERE id = ?1", params![id])?;
        let Some(task) = self.task(id)? else { return Ok(()) };
        // The session that has the work is told; the monitor sees the board change.
        for session in [&task.to, &task.from] {
            if session != MONITOR && session != DESK {
                self.add_task("notice", &task.pr, DESK, session, &format!("{why}: task {id} can go on."), now)?;
                break;
            }
        }
        Ok(())
    }

    /// Closes an open task because a rule says so, and keeps the reason with it.
    pub fn close_by_rule(&self, id: i64, reason: &str, now: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE task SET status = 'done', closed_at = ?2, closed_reason = ?3 WHERE id = ?1 AND status = 'open'",
            params![id, now, reason],
        )?;
        Ok(())
    }

    /// Closes the open work tasks of `pr` whose reply named a commit that is now the head.
    pub fn close_pushed_tasks(&self, pr: &PrRef, head: &str, now: &str) -> Result<()> {
        let mut statement = self.conn.prepare("SELECT id, commit_sha FROM task WHERE pr = ?1 AND status = 'open' AND commit_sha != ''")?;
        let named = statement
            .query_map(params![pr.to_string()], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, sha) in named {
            if head.to_lowercase().starts_with(&sha) {
                self.close_by_rule(id, &format!("pushed {}", &sha[..7]), now)?;
            }
        }
        Ok(())
    }

    /// Once, on upgrade: closes the tasks the old way left open, by the same rules.
    pub fn close_zombie_tasks(&self, now: &str) -> Result<()> {
        for task in self.tasks(None, false)? {
            let messages = self.messages(task.id)?;
            let Some(last) = messages.last() else { continue };
            if task.kind == "notice" {
                if messages.iter().all(|message| message.read) {
                    self.close_by_rule(task.id, "delivered", now)?;
                }
                continue;
            }
            if let Some(row) = PrRef::parse(&task.pr).ok().map(|pr| self.get_pr(&pr)).transpose()?.flatten() {
                if row.state != "OPEN" {
                    self.close_by_rule(task.id, &format!("PR {}", if row.state == "MERGED" { "merged" } else { "closed" }), now)?;
                    continue;
                }
            }
            if last.from == task.to {
                self.close_by_rule_after_reply(&task, &last.text, now)?;
            }
        }
        Ok(())
    }

    /// Closes a thread as `done` or `dropped`.
    pub fn close_task(&self, id: i64, status: &str, now: &str) -> Result<()> {
        anyhow::ensure!(matches!(status, "done" | "dropped"), "a task closes as `done` or `dropped`, not `{status}`");
        let changed =
            self.conn.execute("UPDATE task SET status = ?2, closed_at = ?3 WHERE id = ?1 AND status = 'open'", params![id, status, now])?;
        anyhow::ensure!(changed == 1, "task {id} is already closed or does not exist");
        Ok(())
    }

    /// Tasks, newest first: of one pull request when given, and the open ones unless `all`.
    pub fn tasks(&self, pr: Option<&str>, all: bool) -> Result<Vec<TaskRow>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM task WHERE (?1 IS NULL OR pr = ?1) AND (?2 OR status = 'open') ORDER BY id DESC"
        ))?;
        let rows = statement.query_map(params![pr, all], task_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Open tasks an address takes part in, oldest first.
    pub fn tasks_of(&self, address: &str) -> Result<Vec<TaskRow>> {
        let mut statement = self.conn.prepare(&format!(
            "SELECT {TASK_COLUMNS} FROM task WHERE status = 'open' AND (to_session = ?1 OR from_session = ?1) ORDER BY id"
        ))?;
        let rows = statement.query_map(params![address], task_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The messages of a thread, oldest first.
    pub fn messages(&self, task: i64) -> Result<Vec<MsgRow>> {
        let mut statement = self
            .conn
            .prepare("SELECT task_id, from_session, to_session, text, at, read_at != '' FROM task_msg WHERE task_id = ?1 ORDER BY id")?;
        let rows = statement.query_map(params![task], msg_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn unread_count(&self, address: &str) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM task_msg WHERE to_session = ?1 AND read_at = ''", params![address], |row| row.get(0))?)
    }

    /// The messages an address has not read, oldest first; they count as read from now on.
    pub fn take_messages(&mut self, address: &str, now: &str) -> Result<Vec<MsgRow>> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let rows = {
            let mut statement = tx.prepare(
                "SELECT task_id, from_session, to_session, text, at, 0 FROM task_msg WHERE to_session = ?1 AND read_at = '' ORDER BY id",
            )?;
            let rows = statement.query_map(params![address], msg_from_row)?.collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        tx.execute("UPDATE task_msg SET read_at = ?2 WHERE to_session = ?1 AND read_at = ''", params![address, now])?;
        // A notice asks nothing: it is done once it has been read.
        tx.execute(
            "UPDATE task SET status = 'done', closed_at = ?2, closed_reason = 'delivered' WHERE kind = 'notice' AND status = 'open' \
             AND id IN (SELECT task_id FROM task_msg WHERE to_session = ?1 AND read_at = ?2) \
             AND NOT EXISTS (SELECT 1 FROM task_msg m WHERE m.task_id = task.id AND m.read_at = '')",
            params![address, now],
        )?;
        tx.commit()?;
        Ok(rows)
    }

    /// The task mark of every pull request that has an open task sent by the monitor or the desk.
    /// Open tasks whose last message is the monitor's and older than `before`: the session has not
    /// answered, read or not. Each is `(task, session name, pull request, sent at, read)`.
    /// Open tasks whose last message is the monitor's and older than `before`, and that are either unread
    /// or with a session that has done nothing since `before` (stopped, or gone).
    pub fn unanswered_tasks(&self, before: &str) -> Result<Vec<UnansweredTask>> {
        let mut statement = self.conn.prepare(
            "SELECT t.id, COALESCE(s.name, t.to_session), t.pr, m.at, m.read_at != '' FROM task t \
             JOIN task_msg m ON m.id = (SELECT MAX(id) FROM task_msg WHERE task_id = t.id) \
             LEFT JOIN session s ON s.id = t.to_session \
             WHERE t.status = 'open' AND t.kind != 'notice' AND t.wait_pr = '' AND t.wait_until = '' AND m.from_session = 'monitor' AND m.at < ?1 \
             AND NOT (m.read_at != '' AND s.ended_at = '' AND s.last_seen >= ?1) ORDER BY m.at",
        )?;
        let rows = statement
            .query_map(params![before], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn task_marks(&self) -> Result<std::collections::HashMap<String, TaskMark>> {
        let mut statement = self.conn.prepare(
            "SELECT t.pr, EXISTS (SELECT 1 FROM task_msg m WHERE m.task_id = t.id AND m.to_session = t.to_session AND m.read_at = ''), \
             t.wait_pr != '' OR t.wait_until != '' FROM task t WHERE t.status = 'open' AND t.pr != '' AND t.kind != 'notice'",
        )?;
        let mut marks = std::collections::HashMap::new();
        for row in statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?, row.get::<_, bool>(2)?)))? {
            let (pr, unread, parked) = row?;
            let mark = match (parked, unread) {
                (true, _) => TaskMark::Parked,
                (false, true) => TaskMark::Sent,
                (false, false) => TaskMark::InWork,
            };
            // What is moving shows over a parked task: an unread one first, then one in work.
            let rank = |mark: TaskMark| match mark {
                TaskMark::Sent => 0,
                TaskMark::InWork => 1,
                TaskMark::Parked => 2,
            };
            marks
                .entry(pr)
                .and_modify(|current: &mut TaskMark| {
                    if rank(mark) < rank(*current) {
                        *current = mark
                    }
                })
                .or_insert(mark);
        }
        Ok(marks)
    }

    /// Closes the open tasks about a pull request that has merged or closed, and tells each session that
    /// had one. Desk notices need no closing: they ask nothing.
    pub fn close_tasks_of(&self, pr: &PrRef, state: &str, now: &str) -> Result<usize> {
        let target = pr.to_string();
        let open: Vec<TaskRow> = self.tasks(Some(&target), false)?.into_iter().filter(|task| task.kind != "notice").collect();
        for task in &open {
            self.close_by_rule(task.id, &format!("PR {state}"), now)?;
            // The monitor and the desk are told by the board; a session is told by a notice.
            for session in [&task.to, &task.from] {
                if session != MONITOR && session != DESK {
                    self.add_task("notice", &target, DESK, session, &format!("{target} {state}; task {} closed.", task.id), now)?;
                }
            }
        }
        Ok(open.len())
    }

    /// Open tasks whose last message is the receiving session's own answer and is older than `before`:
    /// the work is probably finished and the task only needs closing. `(task, session name, pull request)`.
    pub fn answered_tasks(&self, before: &str) -> Result<Vec<(i64, String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT t.id, COALESCE(s.name, t.to_session), t.pr FROM task t \
             JOIN task_msg m ON m.id = (SELECT MAX(id) FROM task_msg WHERE task_id = t.id) \
             LEFT JOIN session s ON s.id = t.to_session \
             WHERE t.status = 'open' AND t.kind != 'notice' AND t.wait_pr = '' AND t.wait_until = '' AND m.from_session = t.to_session AND t.to_session NOT IN ('monitor', 'desk') \
             AND m.at < ?1 ORDER BY m.at",
        )?;
        let rows = statement
            .query_map(params![before], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Tells the sessions whose work depends on `pr` what happened to it, and returns how many were told.
    ///
    /// They are the owners of the pull requests it has an edge to, and its followers. With
    /// `built_on_only`, only the owners whose pull request is stacked on it or pins it are told: new
    /// commits do not concern a pull request that merely merges later.
    pub fn notify_dependents(&self, pr: &PrRef, what: &str, built_on_only: bool, now: &str) -> Result<usize> {
        let pr_id = self.require_pr_id(pr)?;
        let mut statement = self.conn.prepare(
            "SELECT o.session, p.repo || '#' || p.number, e.kind FROM edge e \
             JOIN pr_owner o ON o.pr_id = e.to_pr JOIN pr p ON p.id = e.to_pr \
             WHERE e.from_pr = ?1 AND (?2 = 0 OR e.kind IN ('base_of', 'pinned_by')) \
             UNION SELECT session, '', 'follows' FROM follow WHERE pr_id = ?1",
        )?;
        let targets = statement
            .query_map(params![pr_id, built_on_only], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let owner = self.owner(pr)?;
        let mut told = 0;
        for (session, dependent, kind) in targets {
            // The owner of the pull request itself already knows what it did.
            if owner.as_deref() == Some(session.as_str()) {
                continue;
            }
            let text = if dependent.is_empty() {
                format!("{pr} {what}. You follow it.")
            } else {
                format!("{pr} {what}. Your {dependent} depends on it ({kind}).")
            };
            self.add_task("notice", &dependent, DESK, &session, &text, now)?;
            told += 1;
        }
        Ok(told)
    }
}

/// The last commit id (7 to 40 hex characters, with a digit in it) a text names, in lower case.
pub fn commit_in(text: &str) -> Option<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .rfind(|word| {
            (7..=40).contains(&word.len()) && word.chars().all(|c| c.is_ascii_hexdigit()) && word.chars().any(|c| c.is_ascii_digit())
        })
        .map(str::to_lowercase)
}

fn msg_from_row(row: &Row<'_>) -> rusqlite::Result<MsgRow> {
    Ok(MsgRow { task_id: row.get(0)?, from: row.get(1)?, to: row.get(2)?, text: row.get(3)?, at: row.get(4)?, read: row.get(5)? })
}

/// Minutes without a sign of life after which a session that has no messaging socket counts as gone.
const SILENT_MINUTES: i64 = 30;

/// Says whether a session's process is alive. Injected so tests need no real process.
pub type Liveness<'a> = &'a dyn Fn(&SessionRow) -> bool;

/// The real check: a session with a messaging socket is alive while the socket accepts a
/// connection; one without a socket is alive while it was seen in the last half hour.
pub fn process_alive(session: &SessionRow) -> bool {
    if !session.socket.is_empty() {
        return std::os::unix::net::UnixStream::connect(&session.socket).is_ok();
    }
    chrono::DateTime::parse_from_rfc3339(&session.last_seen)
        .is_ok_and(|seen| chrono::Utc::now().signed_duration_since(seen).num_minutes() < SILENT_MINUTES)
}

impl SessionRow {
    /// Whether the session runs now: it has not ended and its process is alive.
    pub fn running(&self, alive: Liveness) -> bool {
        self.ended_at.is_empty() && alive(self)
    }
}

/// The marker that ties a `blocked` item to one session and one set of unread tasks.
pub const RESUME_PREFIX: &str = "resume:";

impl Store {
    /// Ends the monitor rows whose process is gone, so old monitors stop showing as running. A
    /// monitor that is alive is never ended (a hook would only reopen it), and the one seen last
    /// stays even when none is alive. Tasks are left alone. Returns how many rows it ended.
    pub fn prune_monitors(&self, alive: Liveness, now: &str) -> Result<usize> {
        let mut monitors: Vec<SessionRow> = self.sessions()?.into_iter().filter(|s| s.role == MONITOR && s.ended_at.is_empty()).collect();
        monitors.sort_by(|a, b| (alive(b), &b.last_seen).cmp(&(alive(a), &a.last_seen)));
        let mut ended = 0;
        for stale in monitors.iter().skip(1).filter(|s| !alive(s)) {
            self.end_session(&stale.id, now)?;
            ended += 1;
        }
        Ok(ended)
    }

    /// Open tasks about a pull request that a session has not read: their ids, and the pull requests.
    fn unread_pr_tasks(&self, session: &str) -> Result<Vec<(i64, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT t.id, t.pr FROM task t JOIN task_msg m ON m.task_id = t.id \
             WHERE t.status = 'open' AND t.pr != '' AND m.to_session = ?1 AND m.read_at = '' ORDER BY t.id",
        )?;
        let rows = statement.query_map(params![session], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// For each developer session that does not run and has unread tasks for a pull request, one
    /// `blocked` item (once per session and task set) that carries the transcript id so the monitor
    /// can offer to resume it. An item resolves, as dropped, when its session runs again or its
    /// tasks are read or change. Returns how many items it made.
    pub fn flag_dead_sessions(&self, alive: Liveness, now: &str) -> Result<usize> {
        let mut wanted = Vec::new();
        let mut made = 0;
        for session in self.sessions()?.into_iter().filter(|s| s.role != MONITOR) {
            if session.running(alive) {
                continue;
            }
            let tasks = self.unread_pr_tasks(&session.id)?;
            if tasks.is_empty() {
                continue;
            }
            let ids: Vec<String> = tasks.iter().map(|(id, _)| id.to_string()).collect();
            let action = format!("{RESUME_PREFIX}{}:{}", session.id, ids.join(","));
            wanted.push(action.clone());
            if self.has_item_with_action(&action)? {
                continue;
            }
            let mut refs: Vec<String> = tasks.into_iter().map(|(_, pr)| pr).collect();
            refs.dedup();
            let item = crate::store::NewItem {
                kind: "blocked".into(),
                title: format!("Session {} is gone with unread tasks for {}", session.name, refs.join(", ")),
                body: format!(
                    "The session is not running and has not read tasks {}.\nTranscript id: {}\nFolder: {}\nAnswer `resume it` and the desk starts `claude --resume {}` in a new tmux window, hands over the tasks and reports here; it never answers a trust or permission prompt for you.",
                    ids.join(", "),
                    session.id,
                    session.cwd,
                    session.id
                ),
                options: vec!["resume it".into(), "start a fresh session instead".into(), "leave it".into()],
                refs,
                action,
                created_by: DESK.into(),
                send_at: String::new(),
            };
            self.add_item(&item, now)?;
            made += 1;
        }
        for item in self.items(Some("open"))? {
            if item.created_by == DESK && item.action.starts_with(RESUME_PREFIX) && !wanted.contains(&item.action) {
                self.close_item(item.id, "dropped", now)?;
            }
        }
        Ok(made)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn pr(text: &str) -> PrRef {
        PrRef::parse(text).unwrap()
    }

    #[test]
    fn reading_tasks_while_another_process_writes_never_fails_on_a_lock() {
        // A deferred transaction that reads and then writes is refused at once, without waiting, when another
        // connection writes in between; taking messages starts with the write lock instead.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("busy.db");
        Store::open(&path).unwrap().register_session("dev", "developer", "/w", "", "t").unwrap();
        let writer = {
            let path = path.clone();
            std::thread::spawn(move || {
                let store = Store::open(&path).unwrap();
                for round in 0..300 {
                    store.add_task("question", "", MONITOR, "dev", &format!("question {round}"), "t1").unwrap();
                }
            })
        };
        let reader = std::thread::spawn(move || {
            let mut store = Store::open(&path).unwrap();
            for _ in 0..300 {
                store.take_messages("dev", "t2").unwrap();
            }
        });
        writer.join().unwrap();
        reader.join().unwrap();
    }

    fn with_dev() -> Store {
        let store = sample_store();
        store.register_session("dev", "developer", "/w", "", "t").unwrap();
        store
    }

    fn state(store: &Store, id: i64) -> (String, String) {
        let task = store.task(id).unwrap().unwrap();
        (task.status, task.closed_reason)
    }

    #[test]
    fn a_question_closes_with_the_first_reply_and_a_further_word_reopens_it() {
        let store = with_dev();
        let id = store.add_task("question", "acme/widgets#1", MONITOR, "dev", "Why?", "t1").unwrap();
        assert_eq!(state(&store, id).0, "open");
        store.reply_task(id, "dev", "Because.", "t2").unwrap();
        assert_eq!(state(&store, id), ("done".into(), "answered".into()));
        store.reply_task(id, MONITOR, "And then?", "t3").unwrap();
        assert_eq!(state(&store, id).0, "open");
        store.reply_task(id, "dev", "Then this.", "t4").unwrap();
        assert_eq!(state(&store, id).1, "answered");
        // Closed for another reason, a task stays closed.
        let other = store.add_task("other", "", MONITOR, "dev", "FYI the decision.", "t5").unwrap();
        store.close_task(other, "done", "t6").unwrap();
        assert!(!store.reply_task(other, "dev", "late", "t7").unwrap());
        assert_eq!(state(&store, other).0, "done");
    }

    #[test]
    fn a_notice_closes_when_it_is_read() {
        let mut store = with_dev();
        store.add_task("notice", "acme/widgets#1", DESK, "dev", "merged.", "t1").unwrap();
        let id = store.tasks(None, false).unwrap()[0].id;
        assert_eq!(state(&store, id).0, "open");
        store.take_messages("dev", "t2").unwrap();
        assert_eq!(state(&store, id), ("done".into(), "delivered".into()));
    }

    #[test]
    fn work_closes_when_its_reply_names_a_commit_that_is_the_head() {
        let store = with_dev();
        let head = store.get_pr(&pr("acme/widgets#1")).unwrap().unwrap().head_sha;
        assert!(head.len() >= 3, "the sample has a head");
        let id = store.add_task("fix", "acme/widgets#1", MONITOR, "dev", "Fix it.", "t1").unwrap();
        // No commit named: it stays open, for the 30 minute reminder.
        store.reply_task(id, "dev", "Working on it, see the failing check.", "t2").unwrap();
        assert_eq!(state(&store, id).0, "open");
        // A commit that is not the head yet: open until the poller sees it as the head.
        store.reply_task(id, "dev", "Pushed 1234abc to the branch.", "t3").unwrap();
        assert_eq!(state(&store, id).0, "open");
        store.close_pushed_tasks(&pr("acme/widgets#1"), "1234abcdeffedcba00112233445566778899aabb", "t4").unwrap();
        assert_eq!(state(&store, id), ("done".into(), "pushed 1234abc".into()));
        // A word that looks like a commit but has no digit is not one.
        assert_eq!(commit_in("a defaced facade"), None);
        assert_eq!(commit_in("fixed in ABC1234 and later 0123456789abcdef"), Some("0123456789abcdef".into()));
    }

    #[test]
    fn a_parked_task_waits_for_a_pull_request_or_a_time_and_its_session_is_told() {
        let mut store = with_dev();
        let id =
            store.add_task("question", "acme/widgets#1", MONITOR, "dev", "Move the pin once #2 merges.", "2030-01-02T00:00:00Z").unwrap();
        store.park_task(id, "acme/widgets#2", "", "t").unwrap();
        // The session's answer does not close a parked task, and the stop-hook checks leave it alone.
        store.reply_task(id, "dev", "Waiting for #2.", "2030-01-02T00:10:00Z").unwrap();
        assert_eq!(state(&store, id).0, "open");
        assert!(store.answered_tasks("2030-01-02T09:00:00Z").unwrap().is_empty());
        assert!(store.unanswered_tasks("2030-01-02T09:00:00Z").unwrap().is_empty());
        assert_eq!(store.task_marks().unwrap()["acme/widgets#1"], TaskMark::Parked);
        // Something else moving on the pull request shows over the pause.
        store.add_task("fix", "acme/widgets#1", MONITOR, "dev", "Also this.", "t").unwrap();
        assert_eq!(store.task_marks().unwrap()["acme/widgets#1"], TaskMark::Sent);
        // The waited-for pull request merges: unparked, and the session told.
        assert_eq!(store.unpark_waiting_on(&pr("acme/widgets#2"), "merged", "2030-01-02T01:00:00Z").unwrap(), 1);
        let told = store.take_messages("dev", "t").unwrap();
        assert!(
            told.iter().any(|message| message.from == "desk" && message.text == "acme/widgets#2 merged: task 1 can go on."),
            "{told:?}"
        );
        assert_eq!(store.answered_tasks("2030-01-02T09:00:00Z").unwrap().len(), 1, "checks apply again once it is unparked");
        // A time: not before it, then once.
        store.park_task(id, "", "2030-01-02T12:00:00+00:00", "t").unwrap();
        assert_eq!(store.unpark_due("2030-01-02T11:59:59Z").unwrap(), 0);
        assert_eq!(store.unpark_due("2030-01-02T12:00:00Z").unwrap(), 1);
        // Refused: a pull request already merged, a bad time, nothing to wait for, a closed task; none unparks.
        store.conn.execute("UPDATE pr SET state = 'MERGED' WHERE number = 3", []).unwrap();
        assert!(store.park_task(id, "acme/widgets#3", "", "t").is_err());
        assert!(store.park_task(id, "", "tomorrow", "t").is_err());
        assert!(store.park_task(id, "", "", "t").is_err());
        store.park_task(id, "acme/widgets#2", "", "t").unwrap();
        store.park_task(id, "none", "", "t").unwrap();
        assert_eq!(store.task_marks().unwrap().get("acme/widgets#1"), Some(&TaskMark::InWork), "the other task, read by now");
        // A pull request the desk does not know yet is added, so its merge will be seen.
        store.park_task(id, "acme/gears#9", "", "t").unwrap();
        assert!(store.get_pr(&pr("acme/gears#9")).unwrap().is_some());
        store.close_task(id, "done", "t").unwrap();
        assert!(store.park_task(id, "acme/widgets#2", "", "t").is_err());
    }

    #[test]
    fn a_closed_pull_request_closes_its_tasks_with_the_reason() {
        let store = with_dev();
        let id = store.add_task("fix", "acme/widgets#1", MONITOR, "dev", "Fix it.", "t1").unwrap();
        store.close_tasks_of(&pr("acme/widgets#1"), "merged", "t2").unwrap();
        assert_eq!(state(&store, id), ("done".into(), "PR merged".into()));
    }

    #[test]
    fn tasks_left_open_by_the_old_way_are_closed_once_by_the_rules() {
        let store = with_dev();
        let answered = store.add_task("question", "", MONITOR, "dev", "Why?", "t1").unwrap();
        store
            .conn
            .execute(
                "INSERT INTO task_msg (task_id, from_session, to_session, text, at) VALUES (?1, 'dev', 'monitor', 'Because.', 't2')",
                params![answered],
            )
            .unwrap();
        let waiting = store.add_task("question", "", MONITOR, "dev", "And?", "t1").unwrap();
        let notice = store.add_task("notice", "acme/widgets#1", DESK, "dev", "merged.", "t1").unwrap();
        store.conn.execute("UPDATE task_msg SET read_at = 't2' WHERE task_id = ?1", params![notice]).unwrap();
        let fix = store.add_task("fix", "acme/widgets#2", MONITOR, "dev", "Fix.", "t1").unwrap();
        store
            .conn
            .execute(
                "INSERT INTO task_msg (task_id, from_session, to_session, text, at) VALUES (?1, 'dev', 'monitor', 'No commit yet.', 't2')",
                params![fix],
            )
            .unwrap();
        store.close_zombie_tasks("t9").unwrap();
        assert_eq!(state(&store, answered).1, "answered");
        assert_eq!(state(&store, waiting).0, "open");
        assert_eq!(state(&store, notice).1, "delivered");
        assert_eq!(state(&store, fix).0, "open");
    }

    #[test]
    fn a_session_is_found_by_id_name_or_their_start() {
        let store = sample_store();
        let session = store.register_session("abcd1234-ef", "developer", "/work/widgets", "uds:/x.sock", "t1").unwrap();
        assert_eq!((session.name.as_str(), session.address()), ("widgets-abcd", "abcd1234-ef"));
        assert_eq!(store.session("widgets").unwrap().unwrap().id, "abcd1234-ef");
        assert_eq!(store.session("abcd").unwrap().unwrap().id, "abcd1234-ef");
        assert!(store.session("zzz").unwrap().is_none());
        store.register_session("abff0000", "monitor", "/work/widgets", "", "t2").unwrap();
        assert!(store.session("ab").is_err(), "two sessions start with `ab`");
        assert_eq!(store.session("abff").unwrap().unwrap().address(), MONITOR);
        // Starting again keeps the socket and clears the end.
        store.end_session("abcd1234-ef", "t3").unwrap();
        let again = store.register_session("abcd1234-ef", "developer", "/work/widgets", "", "t4").unwrap();
        assert_eq!((again.socket.as_str(), again.ended_at.as_str()), ("uds:/x.sock", ""));
    }

    #[test]
    fn a_thread_goes_back_and_forth_until_it_is_closed() {
        let mut store = sample_store();
        let id = store.add_task("review", "acme/widgets#1", MONITOR, "dev", "Why is the cache keyed by path?", "t1").unwrap();
        assert_eq!(store.task_marks().unwrap()["acme/widgets#1"], TaskMark::Sent);
        assert_eq!(store.unread_count("dev").unwrap(), 1);
        assert_eq!(store.take_messages("dev", "t2").unwrap()[0].text, "Why is the cache keyed by path?");
        assert_eq!(store.task_marks().unwrap()["acme/widgets#1"], TaskMark::InWork);
        store.reply_task(id, "dev", "Two repos share file names.", "t3").unwrap();
        assert!(store.monitor_has_news().unwrap());
        assert_eq!(store.take_messages(MONITOR, "t4").unwrap()[0].from, "dev");
        store.reply_task(id, MONITOR, "Clear, thanks.", "t5").unwrap();
        assert_eq!(store.messages(id).unwrap().len(), 3);
        assert!(store.reply_task(id, "stranger", "hello", "t6").is_err());
        store.close_task(id, "done", "t7").unwrap();
        // A word on a closed task is kept in the thread; nothing is delivered and the task stays closed.
        assert!(!store.reply_task(id, "dev", "one more", "t8").unwrap());
        assert_eq!(store.messages(id).unwrap().len(), 4);
        assert_eq!(store.task(id).unwrap().unwrap().status, "done");
        assert_eq!(store.unread_count(MONITOR).unwrap(), 0);
        assert!(!store.monitor_has_news().unwrap());
        assert!(store.reply_task(id, "stranger", "hello", "t9").is_err());
        assert!(store.task_marks().unwrap().is_empty());
    }

    #[test]
    fn a_new_owner_inherits_the_open_threads() {
        let mut store = sample_store();
        store.set_owner(&pr("acme/widgets#1"), "old").unwrap();
        let id = store.add_task("fix", "acme/widgets#1", MONITOR, "old", "Fix the lint check.", "t1").unwrap();
        store.set_owner(&pr("acme/widgets#1"), "new").unwrap();
        assert_eq!(store.owned_by("new").unwrap(), ["acme/widgets#1"]);
        assert_eq!(store.take_messages("new", "t2").unwrap().len(), 1);
        store.reply_task(id, "new", "Done in the next push.", "t3").unwrap();
    }

    #[test]
    fn dependents_and_followers_are_told_once_each_and_the_owner_is_not() {
        let mut store = sample_store();
        // In the sample, widgets#1 must merge before widgets#2, and #2 before #3.
        store.set_owner(&pr("acme/widgets#1"), "first").unwrap();
        store.set_owner(&pr("acme/widgets#2"), "second").unwrap();
        store.follow(&pr("acme/widgets#1"), "watcher").unwrap();
        store.follow(&pr("acme/widgets#1"), "first").unwrap();
        // New commits concern only what is built on them: #2 merely merges after #1.
        assert_eq!(store.notify_dependents(&pr("acme/widgets#1"), "got new commits", true, "t0").unwrap(), 1);
        assert_eq!(store.take_messages("watcher", "t0").unwrap().len(), 1);
        assert_eq!(store.notify_dependents(&pr("acme/widgets#1"), "merged", false, "t1").unwrap(), 2);
        let told = store.take_messages("second", "t2").unwrap();
        assert_eq!(told[0].text, "acme/widgets#1 merged. Your acme/widgets#2 depends on it (merge_before).");
        assert_eq!(store.take_messages("watcher", "t2").unwrap()[0].text, "acme/widgets#1 merged. You follow it.");
        assert_eq!(store.unread_count("first").unwrap(), 0);
        // A notice is not work the monitor waits on, so it leaves no mark on the board.
        assert!(store.task_marks().unwrap().is_empty());
    }

    fn dead(_: &SessionRow) -> bool {
        false
    }
    fn live(_: &SessionRow) -> bool {
        true
    }

    #[test]
    fn a_dead_session_with_an_unread_task_gets_one_blocked_item_that_names_its_transcript() {
        let store = with_dev();
        let task = store.add_task("fix", "acme/widgets#1", MONITOR, "dev", "Fix it.", "t1").unwrap();
        assert_eq!(store.flag_dead_sessions(&live, "t2").unwrap(), 0);
        assert!(store.items(Some("open")).unwrap().is_empty());
        assert_eq!(store.flag_dead_sessions(&dead, "t2").unwrap(), 1);
        // Polling again changes nothing.
        assert_eq!(store.flag_dead_sessions(&dead, "t3").unwrap(), 0);
        let items = store.items(Some("open")).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].kind, "blocked");
        assert_eq!(items[0].refs, ["acme/widgets#1"]);
        assert!(items[0].body.contains("Transcript id: dev"), "{}", items[0].body);
        // A new task changes the set: the old item goes and a new one stands.
        store.add_task("reply", "acme/widgets#2", MONITOR, "dev", "Reply.", "t4").unwrap();
        assert_eq!(store.flag_dead_sessions(&dead, "t5").unwrap(), 1);
        assert_eq!(store.items(Some("open")).unwrap().len(), 1);
        // The session runs again: the item resolves.
        store.flag_dead_sessions(&live, "t6").unwrap();
        assert!(store.items(Some("open")).unwrap().is_empty());
        let _ = task;
    }

    #[test]
    fn the_item_resolves_when_the_tasks_are_read_and_notices_or_tasks_without_a_pull_request_raise_none() {
        let mut store = with_dev();
        store.add_task("question", "", MONITOR, "dev", "Why?", "t1").unwrap();
        assert_eq!(store.flag_dead_sessions(&dead, "t2").unwrap(), 0);
        store.add_task("fix", "acme/widgets#1", MONITOR, "dev", "Fix it.", "t1").unwrap();
        assert_eq!(store.flag_dead_sessions(&dead, "t2").unwrap(), 1);
        store.take_messages("dev", "t3").unwrap();
        store.flag_dead_sessions(&dead, "t4").unwrap();
        assert!(store.items(Some("open")).unwrap().is_empty());
    }

    #[test]
    fn running_needs_a_live_process_and_pruning_keeps_exactly_one_monitor() {
        let store = with_dev();
        store.register_session("m1", "monitor", "/work/a", "", "t1").unwrap();
        store.register_session("m2", "monitor", "/work/b", "", "t2").unwrap();
        store.register_session("m3", "monitor", "/work/c", "", "t3").unwrap();
        let dev = store.session("dev").unwrap().unwrap();
        assert!(dev.running(&live) && !dev.running(&dead));
        // m1 is the only live one, though m3 was seen last: m2 and m3 are gone.
        let only_m1 = |s: &SessionRow| s.id == "m1";
        assert_eq!(store.prune_monitors(&only_m1, "t4").unwrap(), 2);
        let running: Vec<_> = store.sessions().unwrap().into_iter().filter(|s| s.role == MONITOR && s.ended_at.is_empty()).collect();
        assert_eq!(running.len(), 1);
        assert_eq!(running[0].id, "m1");
        assert_eq!(store.prune_monitors(&only_m1, "t5").unwrap(), 0);
        // With none alive, the one seen last stays.
        store.register_session("m4", "monitor", "/work/d", "", "t6").unwrap();
        store.prune_monitors(&dead, "t7").unwrap();
        let running: Vec<_> = store.sessions().unwrap().into_iter().filter(|s| s.role == MONITOR && s.ended_at.is_empty()).collect();
        assert_eq!(running.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["m4"]);
        // Two live monitors both stay: ending a live one would only be undone by its next hook.
        store.register_session("m5", "monitor", "/work/e", "", "t8").unwrap();
        assert_eq!(store.prune_monitors(&live, "t9").unwrap(), 0);
    }
}
