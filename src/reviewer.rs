//! Headless reviewer sessions: Claude Code run with `-p`, one per pull request.
//!
//! The monitor asks a reviewer through `ask_reviewer`; it never talks to the user. The first question
//! starts the reviewer (a fixed session id, a cheaper model, a short brief of the rules and the diff);
//! later questions resume it with its context, plus the diff of the new commits when the head moved.
//! A reviewer has read-only tools, none of the user's MCP servers and no hooks, so it cannot post, merge
//! or change code. Its points are recorded as review points, its answers reach the monitor as changes.
//! Reviewers end by themselves when their pull request merges or closes.

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};

use crate::config::{Config, Reviewer as Settings};
use crate::model::PrRef;
use crate::store::{PrRow, Store};

/// The role of a reviewer's row in the session list; hooks of sessions with it do nothing.
pub const ROLE: &str = "reviewer";

#[derive(Debug, Clone, PartialEq)]
pub struct ReviewerRow {
    pub id: String,
    pub pr: String,
    pub model: String,
    pub head: String,
    pub turns: i64,
    pub cost_usd: f64,
    pub last_used: String,
    pub pending: i64,
    pub working: bool,
}

/// A new random session id in the form Claude Code wants.
fn new_id() -> String {
    if let Ok(text) = std::fs::read_to_string("/proc/sys/kernel/random/uuid") {
        let id = text.trim();
        if id.len() == 36 {
            return id.to_string();
        }
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (std::time::SystemTime::now(), std::process::id()).hash(&mut hasher);
    let (a, b) = (hasher.finish(), hasher.finish().rotate_left(17) ^ 0x4000_8000_0000_0000);
    format!("{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}", a >> 32, (a >> 16) & 0xffff, a & 0xfff, (b >> 40) & 0xfff, b & 0xffff_ffff_ffff)
}

fn alive(pid: i64) -> bool {
    pid > 0 && std::path::Path::new(&format!("/proc/{pid}")).exists()
}

impl Store {
    fn reviewer_columns() -> &'static str {
        "r.id, r.pr, r.model, r.head, r.turns, r.cost_usd, r.last_used, \
         (SELECT COUNT(*) FROM reviewer_msg m WHERE m.reviewer_id = r.id AND m.status = 'pending'), r.runner_pid"
    }

    fn reviewer_from(row: &rusqlite::Row) -> rusqlite::Result<(ReviewerRow, i64)> {
        let pid: i64 = row.get(8)?;
        Ok((
            ReviewerRow {
                id: row.get(0)?,
                pr: row.get(1)?,
                model: row.get(2)?,
                head: row.get(3)?,
                turns: row.get(4)?,
                cost_usd: row.get(5)?,
                last_used: row.get(6)?,
                pending: row.get(7)?,
                working: false,
            },
            pid,
        ))
    }

    /// The reviewers that have not ended, oldest first.
    pub fn reviewers(&self) -> Result<Vec<ReviewerRow>> {
        let mut statement = self
            .conn
            .prepare(&format!("SELECT {} FROM reviewer r WHERE r.ended_at = '' ORDER BY r.started_at, r.id", Self::reviewer_columns()))?;
        let rows = statement.query_map([], Self::reviewer_from)?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows
            .into_iter()
            .map(|(mut row, pid)| {
                row.working = alive(pid);
                row
            })
            .collect())
    }

    pub fn reviewer_of(&self, pr: &str) -> Result<Option<ReviewerRow>> {
        Ok(self.reviewers()?.into_iter().find(|row| row.pr == pr))
    }

    pub fn reviewer_by_id(&self, id: &str) -> Result<Option<(ReviewerRow, bool)>> {
        self.reviewer(id)
    }

    fn reviewer(&self, id: &str) -> Result<Option<(ReviewerRow, bool)>> {
        let found = self
            .conn
            .query_row(&format!("SELECT {}, r.ended_at FROM reviewer r WHERE r.id = ?1", Self::reviewer_columns()), params![id], |row| {
                Ok((Self::reviewer_from(row)?, row.get::<_, String>(9)?))
            })
            .optional()?;
        Ok(found.map(|((mut row, pid), ended)| {
            row.working = alive(pid);
            (row, !ended.is_empty())
        }))
    }

    /// Ends the reviewer of `pr`, if there is one; its session leaves the list and questions not yet answered are dropped.
    pub fn end_reviewer(&self, pr: &str, reason: &str, now: &str) -> Result<bool> {
        let Some(row) = self.reviewer_of(pr)? else { return Ok(false) };
        self.conn.execute("UPDATE reviewer SET ended_at = ?2, ended_reason = ?3 WHERE id = ?1", params![row.id, now, reason])?;
        self.conn.execute("UPDATE reviewer_msg SET status = 'cancelled' WHERE reviewer_id = ?1 AND status = 'pending'", params![row.id])?;
        self.end_session(&row.id, now)?;
        // The snapshot of the pull request goes with the reviewer.
        if let Ok(dir) = scratch(&row.id) {
            let _ = std::fs::remove_dir_all(dir);
        }
        Ok(true)
    }

    /// The last answer of a reviewer, as (time, text).
    pub fn last_answer(&self, id: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT answered_at, answer FROM reviewer_msg WHERE reviewer_id = ?1 AND status = 'answered' ORDER BY id DESC LIMIT 1",
                params![id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?)
    }
}

/// Queues a question for the reviewer of `pr`, starting the reviewer if there is none. Returns its
/// session id and whether it is new. The answer comes later, as a change for the monitor.
pub fn ask(store: &Store, config: &Config, pr: &PrRef, question: &str, now: &str) -> Result<(String, bool)> {
    anyhow::ensure!(!question.trim().is_empty(), "ask a question, or `review this pull request`");
    let row = store.get_pr(pr)?.with_context(|| format!("{pr} is not watched"))?;
    anyhow::ensure!(row.state == "OPEN", "{pr} is not open, so it has no reviewer");
    let target = pr.to_string();
    let (id, fresh) = match store.reviewer_of(&target)? {
        Some(existing) => (existing.id, false),
        None => {
            anyhow::ensure!(
                store.reviewers()?.len() < config.reviewer.max_alive,
                "{} reviewers are alive already (`max_alive`); end one with end_reviewer",
                config.reviewer.max_alive
            );
            let id = new_id();
            store.conn.execute(
                "INSERT INTO reviewer (id, pr, model, started_at) VALUES (?1, ?2, ?3, ?4)",
                params![id, target, config.reviewer.model, now],
            )?;
            // It shows on the board with the other sessions.
            let session = store.register_session(&id, ROLE, &scratch(&id)?.to_string_lossy(), "", now)?;
            store.conn.execute(
                "UPDATE session SET name = ?2 WHERE id = ?1",
                params![session.id, format!("reviewer-{}-{}", short(pr), &id[..4])],
            )?;
            (id, true)
        }
    };
    store
        .conn
        .execute("INSERT INTO reviewer_msg (reviewer_id, asked_at, question) VALUES (?1, ?2, ?3)", params![id, now, question.trim()])?;
    store.touch_session(&id, now)?;
    Ok((id, fresh))
}

/// The folder where reviewers keep their snapshots: next to the desk's store, or `BANTOU_REVIEWERS_DIR`.
fn scratch_root() -> Result<std::path::PathBuf> {
    match std::env::var_os("BANTOU_REVIEWERS_DIR") {
        Some(dir) => Ok(dir.into()),
        None => Ok(crate::config::store_path()?.with_file_name("reviewers")),
    }
}

/// The working folder of one reviewer: the PR's head, the diffs, and anything it is asked to make.
pub fn scratch(id: &str) -> Result<std::path::PathBuf> {
    anyhow::ensure!(id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'), "`{id}` is not a reviewer id");
    Ok(scratch_root()?.join(id))
}

fn short(pr: &PrRef) -> String {
    format!("{}{}", pr.repo.rsplit('/').next().unwrap_or_default(), pr.number)
}

/// Starts `bantou reviewer-run <id>` in the background, which answers what is queued and ends.
#[cfg(not(test))]
pub fn spawn_runner(id: &str) -> Result<()> {
    let exe = std::env::current_exe().context("could not find the bantou program")?;
    Command::new(exe)
        .args(["reviewer-run", id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("could not start the reviewer")?;
    Ok(())
}

#[cfg(test)]
pub fn spawn_runner(_id: &str) -> Result<()> {
    Ok(())
}

/// What a reviewer is told once, when it starts.
const ROLE_TEXT: &str = "You are a code reviewer working for one person's PR monitor. You only read: you have no shell and no editor, you never post on GitHub or Slack, and you never write or suggest patches as files. \
Review the pull request below against the rules given. Be specific: say where (file:line), what, and why, and say what you did not check. Keep answers short; follow-up questions come later in this same session, so keep what you learned and do not re-read files that did not change. \
End every answer with a fenced ```json block holding {\"points\": [{\"text\": \"...\", \"place\": \"file:line or empty\"}]}: the review points that are still open (an empty list when there are none); the desk records them.";

/// One file of a diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    pub path: String,
    pub added: usize,
    pub removed: usize,
    pub text: String,
}

/// A diff cut into its files, in the order of the diff.
pub fn split_diff(diff: &str) -> Vec<DiffFile> {
    let mut files: Vec<DiffFile> = Vec::new();
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map_or(rest.trim(), |(_, path)| path.trim()).to_string();
            files.push(DiffFile { path, added: 0, removed: 0, text: String::new() });
        }
        let Some(file) = files.last_mut() else { continue };
        if line.starts_with('+') && !line.starts_with("+++") {
            file.added += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            file.removed += 1;
        }
        file.text.push_str(line);
    }
    files
}

/// Writes each file's diff to `dir/<number>.diff` and returns what the reviewer is told: the list of
/// files with their sizes and where each diff is, the smaller diffs in full up to `budget` bytes.
pub fn write_diffs(dir: &std::path::Path, diff: &str, budget: usize) -> Result<String> {
    std::fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    let files = split_diff(diff);
    let mut list = String::new();
    let mut inline = String::new();
    let mut left = budget;
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&index| files[index].text.len());
    let mut shown = std::collections::HashSet::new();
    for index in order {
        if files[index].text.len() <= left {
            left -= files[index].text.len();
            shown.insert(index);
        }
    }
    for (index, file) in files.iter().enumerate() {
        let name = format!("{:03}.diff", index + 1);
        std::fs::write(dir.join(&name), &file.text)?;
        let place = if shown.contains(&index) { "below" } else { "not below: read it" };
        list.push_str(&format!(
            "- {} (+{} -{}) {}/{name}, {place}\n",
            file.path,
            file.added,
            file.removed,
            dir.file_name().unwrap_or_default().to_string_lossy()
        ));
        if shown.contains(&index) {
            inline.push_str(&format!("```diff\n{}```\n", file.text));
        }
    }
    if files.is_empty() {
        list.push_str("(no files)\n");
    }
    Ok(format!("{list}\n{inline}"))
}

/// The first message of a reviewer: who it is, the rules, the pull request and its diff.
pub fn brief(row: &PrRow, rules: &str, diff: &str, question: &str) -> String {
    format!(
        "{ROLE_TEXT}\n\n# Rules\n{rules}\n\n# Pull request\n{} {} by {} (base {}, head {})\nThe whole head is in `head/` of your working folder (read any file there); each file's diff is in `diff/`.\n\n# Files changed\n{diff}\n# Question\n{question}",
        row.pr, row.title, row.author, row.base_branch, row.head_sha,
    )
}

/// What a follow-up carries: the question, and the diff of the new commits when the head moved.
pub fn follow_up(row: &PrRow, from: &str, delta: Option<&str>, question: &str) -> String {
    match delta {
        Some(diff) => format!(
            "The pull request has new commits: head {from} is now {}. `head/` holds the new head. Only the change since then is listed below; the rest is as you saw it, do not re-read it.\n\n{diff}\n# Question\n{question}",
            row.head_sha,
        ),
        None => question.to_string(),
    }
}

fn limit(text: &str, bytes: usize) -> (String, bool) {
    if text.len() <= bytes {
        return (text.to_string(), false);
    }
    let mut end = bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn gh_text(gh: &str, args: &[&str]) -> Result<String> {
    let output = Command::new(gh).args(args).output().with_context(|| format!("could not run `{gh}`"))?;
    anyhow::ensure!(output.status.success(), "`{gh} {}` failed: {}", args.join(" "), String::from_utf8_lossy(&output.stderr).trim());
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// The files of `repo` at `rev`, read from GitHub without a clone, into `dest` (replacing what was there).
fn fetch_tree(gh: &str, repo: &str, rev: &str, dest: &std::path::Path) -> Result<()> {
    let output =
        Command::new(gh).args(["api", &format!("repos/{repo}/tarball/{rev}")]).output().with_context(|| format!("could not run `{gh}`"))?;
    anyhow::ensure!(output.status.success(), "could not fetch {repo} at {rev}: {}", String::from_utf8_lossy(&output.stderr).trim());
    let _ = std::fs::remove_dir_all(dest);
    std::fs::create_dir_all(dest)?;
    let archive = dest.with_extension("tar.gz");
    std::fs::write(&archive, &output.stdout)?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("--strip-components=1")
        .arg("-C")
        .arg(dest)
        .status()
        .context("could not run tar")?;
    let _ = std::fs::remove_file(&archive);
    anyhow::ensure!(status.success(), "could not unpack {repo} at {rev}");
    Ok(())
}

/// The rules as text: the default rules, or the repository's files read at the base branch.
fn rules_text(store: &Store, config: &Config, pr: &PrRef, base: &str) -> Result<String> {
    let rules = crate::review::rules(store, &config.gh, &config.review, pr)?;
    if rules["source"] == "default" {
        return Ok(rules["rules"].as_str().unwrap_or_default().to_string());
    }
    let mut text = String::new();
    for file in rules["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        let path = format!("repos/{}/contents/{file}?ref={base}", pr.repo);
        let body = gh_text(&config.gh, &["api", &path, "-H", "Accept: application/vnd.github.raw"])?;
        text.push_str(&format!("## {file} (at {base})\n{}\n\n", limit(&body, 20_000).0));
    }
    Ok(text)
}

/// The points in a reviewer's answer: the last fenced json block holding `{"points": [...]}`.
pub fn points_in(answer: &str) -> Vec<(String, String)> {
    let Some(start) = answer.rfind("```json") else { return Vec::new() };
    let body = &answer[start + 7..];
    let body = body.split("```").next().unwrap_or_default();
    let Ok(value) = serde_json::from_str::<Value>(body.trim()) else { return Vec::new() };
    value["points"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|point| {
            let text = point["text"].as_str()?.trim();
            (!text.is_empty()).then(|| (text.to_string(), point["place"].as_str().unwrap_or_default().trim().to_string()))
        })
        .collect()
}

/// The command line of one reviewer turn: the first one starts the fixed session, later ones resume it.
pub fn command_args(settings: &Settings, id: &str, resume: bool, bin: Option<&str>) -> Vec<String> {
    // Anything not explicitly allowed is refused (`dontAsk`), and none of the user's own settings, with
    // their broad permissions and hooks, are read: without this a command outside the list still runs.
    let mut args: Vec<String> =
        ["-p", "--output-format", "json", "--strict-mcp-config", "--setting-sources=", "--permission-mode", "dontAsk"]
            .map(String::from)
            .to_vec();
    args.push(if resume { "--resume" } else { "--session-id" }.to_string());
    args.push(id.to_string());
    args.extend(["--model".to_string(), settings.model.clone(), "--max-turns".to_string(), settings.max_turns.to_string()]);
    if settings.max_budget_cents > 0 {
        args.extend(["--max-budget-usd".to_string(), format!("{:.2}", f64::from(settings.max_budget_cents) / 100.0)]);
    }
    // Only these tools exist for it; an empty list means none at all. One token: the option takes many
    // values and would swallow the prompt, which is why `--` ends the options.
    let mut tools = settings.tools.clone();
    if let Some(bin) = bin {
        // The shell exists for the desk's two wrappers and nothing else.
        tools.push("Bash".to_string());
        args.push(format!("--allowedTools=Bash({bin} reviewer-exec:*),Bash({bin} reviewer-job:*)"));
    }
    args.push(format!("--tools={}", tools.join(",")));
    args.push("--".to_string());
    args
}

/// The answer, the turns and the cost in the JSON that `claude -p --output-format json` prints.
pub fn parse_output(stdout: &str) -> Result<(String, i64, f64)> {
    let value: Value = serde_json::from_str(stdout.trim()).context("the reviewer printed no JSON")?;
    let result = match &value {
        Value::Array(items) => items.iter().rev().find(|item| item["type"] == "result").cloned().unwrap_or(Value::Null),
        other => other.clone(),
    };
    if result["is_error"] == true {
        bail!("{}", result["result"].as_str().unwrap_or("the reviewer reported an error"));
    }
    let text = result["result"].as_str().context("the reviewer gave no answer")?.to_string();
    Ok((text, result["num_turns"].as_i64().unwrap_or(0), result["total_cost_usd"].as_f64().unwrap_or(0.0)))
}

/// Runs `command` with a time limit; returns what it printed on standard output.
fn run_limited(mut command: Command, seconds: u64) -> Result<String> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (mut out, mut err) = (child.stdout.take().context("no output")?, child.stderr.take().context("no output")?);
    let out_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        text
    });
    let err_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = err.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if seconds > 0 && started.elapsed() > Duration::from_secs(seconds) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the reviewer took longer than {seconds} seconds and was stopped");
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let (stdout, stderr) = (out_reader.join().unwrap_or_default(), err_reader.join().unwrap_or_default());
    if !status.success() && stdout.trim().is_empty() {
        bail!("the reviewer failed: {}", stderr.trim().chars().take(400).collect::<String>());
    }
    Ok(stdout)
}

fn stamp() -> String {
    crate::poller::now()
}

/// Answers every question queued for reviewer `id`, one after the other, then returns. Only one runner
/// works on a reviewer at a time.
pub fn run(store: &Store, config: &Config, id: &str) -> Result<usize> {
    // Only one runner at a time; the pid of one that died does not hold the reviewer.
    match store.reviewer(id)? {
        Some((row, false)) if !row.working => {}
        _ => return Ok(0),
    }
    store.conn.execute("UPDATE reviewer SET runner_pid = ?2 WHERE id = ?1", params![id, i64::from(std::process::id())])?;
    let mut answered = 0;
    let outcome = (|| -> Result<()> {
        while let Some((message, question)) = next_question(store, id)? {
            let (row, ended) = store.reviewer(id)?.context("the reviewer is gone")?;
            if ended {
                break;
            }
            let reply = turn(store, config, &row, &question);
            // Ended while it was thinking: the answer is dropped.
            if store.reviewer(id)?.is_none_or(|(_, ended)| ended) {
                store.conn.execute("UPDATE reviewer_msg SET status = 'cancelled' WHERE id = ?1", params![message])?;
                break;
            }
            let now = stamp();
            let pr = PrRef::parse(&row.pr)?;
            match reply {
                Ok((answer, turns, cost)) => {
                    store.conn.execute(
                        "UPDATE reviewer_msg SET status = 'answered', answered_at = ?2, answer = ?3 WHERE id = ?1",
                        params![message, now, answer],
                    )?;
                    store.conn.execute(
                        "UPDATE reviewer SET turns = turns + ?2, cost_usd = cost_usd + ?3, last_used = ?4 WHERE id = ?1",
                        params![id, turns, cost, now],
                    )?;
                    let known: Vec<String> = store.points(&pr)?.into_iter().map(|point| point.text).collect();
                    let new_points: Vec<_> = points_in(&answer).into_iter().filter(|(text, _)| !known.contains(text)).collect();
                    for (text, place) in &new_points {
                        store.add_point(&pr, text, place, &format!("reviewer {}", &id[..4]), &now)?;
                    }
                    let shown: String = answer.chars().take(1500).collect();
                    let more = if shown.len() < answer.len() { " … (the reviewers tool has all of it)" } else { "" };
                    let summary = format!("reviewer answered ({} new points recorded): {shown}{more}", new_points.len());
                    store.add_desk_event(store.require_pr_id(&pr)?, "reviewer_answer", &summary, &message.to_string(), &now, true)?;
                    answered += 1;
                }
                Err(error) => {
                    store.conn.execute(
                        "UPDATE reviewer_msg SET status = 'failed', answered_at = ?2, answer = ?3 WHERE id = ?1",
                        params![message, now, format!("{error:#}")],
                    )?;
                    let summary = format!("the reviewer could not answer: {error:#}");
                    store.add_desk_event(store.require_pr_id(&pr)?, "reviewer_failed", &summary, &message.to_string(), &now, true)?;
                }
            }
            store.touch_session(id, &now)?;
        }
        Ok(())
    })();
    store.conn.execute("UPDATE reviewer SET runner_pid = 0 WHERE id = ?1", params![id])?;
    outcome?;
    Ok(answered)
}

fn next_question(store: &Store, id: &str) -> Result<Option<(i64, String)>> {
    Ok(store
        .conn
        .query_row(
            "SELECT id, question FROM reviewer_msg WHERE reviewer_id = ?1 AND status = 'pending' ORDER BY id LIMIT 1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

/// One turn: builds what the reviewer is sent, runs it, and keeps the head it has seen.
fn turn(store: &Store, config: &Config, reviewer: &ReviewerRow, question: &str) -> Result<(String, i64, f64)> {
    let pr = PrRef::parse(&reviewer.pr)?;
    let row = store.get_pr(&pr)?.with_context(|| format!("{pr} is not watched"))?;
    let settings = &config.reviewer;
    let started = !reviewer.head.is_empty();
    let work = scratch(&reviewer.id)?;
    std::fs::create_dir_all(&work).with_context(|| format!("could not create {}", work.display()))?;
    let prompt = if !started {
        fetch_tree(&config.gh, &pr.repo, &row.head_sha, &work.join("head"))?;
        if settings.exec.enabled {
            fetch_tree(&config.gh, &pr.repo, &row.base_branch, &work.join("base"))?;
        }
        let diff = gh_text(&config.gh, &["pr", "diff", &pr.number.to_string(), "--repo", &pr.repo])?;
        let files = write_diffs(&work.join("diff"), &diff, settings.diff_bytes)?;
        brief(&row, &rules_text(store, config, &pr, &row.base_branch)?, &files, question)
    } else if reviewer.head != row.head_sha {
        fetch_tree(&config.gh, &pr.repo, &row.head_sha, &work.join("head"))?;
        let path = format!("repos/{}/compare/{}...{}", pr.repo, reviewer.head, row.head_sha);
        let diff = gh_text(&config.gh, &["api", &path, "-H", "Accept: application/vnd.github.v3.diff"])?;
        let delta = write_diffs(&work.join(format!("delta-{}", &row.head_sha[..row.head_sha.len().min(7)])), &diff, settings.diff_bytes)?;
        follow_up(&row, &reviewer.head, Some(&delta), question)
    } else {
        follow_up(&row, &reviewer.head, None, question)
    };
    let bin = std::env::current_exe().ok().map(|path| path.to_string_lossy().to_string()).filter(|_| settings.exec.enabled);
    let prompt = match (&bin, !started) {
        (Some(bin), true) => format!("{prompt}{}", crate::reviewer_exec::instructions(config, bin)),
        _ => prompt,
    };
    let mut command = Command::new(&settings.command);
    command.args(command_args(settings, &reviewer.id, started, bin.as_deref())).arg(&prompt).current_dir(work).env("BANTOU_ROLE", ROLE);
    if bin.is_some() {
        command.env(crate::reviewer_exec::ENV_ID, &reviewer.id).env("BANTOU_DB", crate::config::store_path()?);
    }
    let result = parse_output(&run_limited(command, settings.timeout_seconds)?)?;
    store.conn.execute("UPDATE reviewer SET head = ?2 WHERE id = ?1", params![reviewer.id, row.head_sha])?;
    Ok(result)
}

/// The reviewers for the monitor: who, what they cost, what waits, and the last answer in full.
pub fn list(store: &Store) -> Result<Value> {
    let mut out = Vec::new();
    for row in store.reviewers()? {
        let last = store.last_answer(&row.id)?;
        out.push(json!({
            "pr": row.pr, "session": row.id, "model": row.model, "turns": row.turns,
            "cost_usd": (row.cost_usd * 100.0).round() / 100.0,
            "state": if row.working { "working" } else if row.pending > 0 { "queued" } else { "idle" },
            "waiting_questions": row.pending, "last_answered": last.as_ref().map(|(at, _)| at), "last_answer": last.map(|(_, text)| text),
        }));
    }
    Ok(json!({ "reviewers": out }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    #[test]
    fn a_session_id_has_the_form_of_a_uuid() {
        let id = new_id();
        assert_eq!(id.len(), 36);
        assert_eq!(id.matches('-').count(), 4);
        assert_ne!(id, new_id());
    }

    #[test]
    fn answers_carry_their_points_and_a_cut_is_on_a_character() {
        let answer = "Looks fine except one thing.\n```json\n{\"points\": [{\"text\": \"No test for empty input\", \"place\": \"src/a.rs:4\"}, {\"text\": \" \"}]}\n```";
        assert_eq!(points_in(answer), [("No test for empty input".to_string(), "src/a.rs:4".to_string())]);
        assert!(points_in("no block").is_empty());
        assert!(points_in("```json\nnot json\n```").is_empty());
        assert_eq!(limit("aé", 2), ("a".to_string(), true));
        // A diff is cut into files with their counts.
        let files = split_diff("diff --git a/x.rs b/x.rs\n--- a/x.rs\n+++ b/x.rs\n+one\n+two\n-old\ndiff --git a/y.rs b/y.rs\n+only\n");
        assert_eq!(files.iter().map(|f| (f.path.as_str(), f.added, f.removed)).collect::<Vec<_>>(), [("x.rs", 2, 1), ("y.rs", 1, 0)]);
        assert_eq!(limit("abc", 10), ("abc".to_string(), false));
    }

    #[test]
    fn the_command_line_is_cheap_read_only_and_resumable() {
        let settings = Settings::default();
        let first = command_args(&settings, "abc", false, None).join(" ");
        assert!(first.contains("-p") && first.contains("--session-id abc") && !first.contains("--resume"), "{first}");
        assert!(first.contains("--model sonnet") && first.contains("--max-turns 12") && first.contains("--max-budget-usd 1.00"), "{first}");
        assert!(first.contains("--tools=Read,Grep,Glob") && first.contains("--strict-mcp-config"), "{first}");
        assert!(first.contains("--setting-sources= ") && first.contains("--permission-mode dontAsk"), "{first}");
        let later = command_args(&Settings { max_budget_cents: 0, tools: vec![], ..settings.clone() }, "abc", true, None).join(" ");
        assert!(later.contains("--resume abc") && !later.contains("--session-id") && !later.contains("--max-budget-usd"), "{later}");
        assert!(later.ends_with("--tools= --"), "{later}");
        let running = command_args(&settings, "abc", false, Some("/bin/bantou")).join(" ");
        assert!(running.contains("--tools=Read,Grep,Glob,Bash"), "{running}");
        assert!(running.contains("--allowedTools=Bash(/bin/bantou reviewer-exec:*),Bash(/bin/bantou reviewer-job:*)"), "{running}");
    }

    #[test]
    fn the_output_of_claude_is_read_as_one_object_or_a_list() {
        let one = r#"{"type":"result","result":"fine","num_turns":3,"total_cost_usd":0.12,"is_error":false}"#;
        assert_eq!(parse_output(one).unwrap(), ("fine".to_string(), 3, 0.12));
        let list = format!(r#"[{{"type":"system"}},{one}]"#);
        assert_eq!(parse_output(&list).unwrap().0, "fine");
        assert!(parse_output(r#"{"result":"Credit balance too low","is_error":true}"#).unwrap_err().to_string().contains("Credit"));
        assert!(parse_output("garbage").is_err());
    }

    #[test]
    fn the_brief_holds_the_rules_the_diff_and_the_question_and_a_follow_up_only_what_is_new() {
        let store = sample_store();
        let row = store.get_pr(&PrRef::parse("acme/widgets#1").unwrap()).unwrap().unwrap();
        let first = brief(&row, "RULES", "- a.rs (+1 -0)\n", "review it");
        for part in ["only read", "# Rules\nRULES", "a.rs (+1 -0)", "`head/`", "review it", "```json"] {
            assert!(first.contains(part), "{part}");
        }
        assert_eq!(follow_up(&row, "old", None, "and now?"), "and now?");
        let later = follow_up(&row, "old", Some("+more"), "re-check");
        assert!(
            later.contains("old is now") && later.contains("+more") && later.contains("re-check") && !later.contains("RULES"),
            "{later}"
        );
    }

    #[test]
    fn every_file_of_a_diff_is_kept_and_only_what_fits_is_shown_in_the_brief() {
        let folder = tempfile::tempdir().unwrap();
        let big = format!("diff --git a/big.rs b/big.rs\n{}", "+x\n".repeat(400));
        let diff = format!("{big}diff --git a/small.rs b/small.rs\n+tiny\n");
        let text = write_diffs(&folder.path().join("diff"), &diff, 200).unwrap();
        assert!(text.contains("- big.rs (+400 -0) diff/001.diff, not below: read it"), "{text}");
        assert!(text.contains("- small.rs (+1 -0) diff/002.diff, below") && text.contains("+tiny"), "{text}");
        assert!(!text.contains("+x\n+x"), "the big file is not inlined");
        assert_eq!(std::fs::read_to_string(folder.path().join("diff/001.diff")).unwrap(), big, "nothing is cut on disk");
        assert!(write_diffs(&folder.path().join("none"), "", 10).unwrap().contains("(no files)"));
    }

    /// A reviewer run with a fake `claude` and a fake `gh`, from the first question to the end of its pull request.
    #[test]
    fn a_reviewer_answers_keeps_its_context_records_points_and_ends_with_the_pull_request() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = folder.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path.to_string_lossy().to_string()
        };
        let log = folder.path().join("calls.log");
        let claude_body = r#"echo "$*" | tr '\n' ' ' >> LOG; echo >> LOG
case "$*" in
  *--resume*) text='Yes, the fix is right.' ;;
  *) text='One problem.\n```json\n{\"points\": [{\"text\": \"Cache is never cleared\", \"place\": \"src/c.rs:9\"}]}\n```' ;;
esac
printf '{"type":"result","is_error":false,"result":"%s","num_turns":2,"total_cost_usd":0.05}' "$text""#;
        let claude = script("claude", &claude_body.replace("LOG", &log.display().to_string()));
        // The pull request's files, as GitHub serves them: a tarball with one folder inside.
        let tree = folder.path().join("tree/widgets-abc");
        std::fs::create_dir_all(tree.join("src")).unwrap();
        std::fs::write(tree.join("src/a.rs"), "fn main() {}").unwrap();
        let tarball = folder.path().join("head.tar.gz");
        assert!(Command::new("tar")
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(folder.path().join("tree"))
            .arg("widgets-abc")
            .status()
            .unwrap()
            .success());
        let gh = script(
            "gh",
            &format!(
                "case \"$1 $2\" in \"pr diff\") printf 'diff --git a/src/a.rs b/src/a.rs\\n+new line\\n' ;; \"api graphql\") echo '{{\"data\":{{\"repository\":{{}}}}}}' ;; \"api repos/acme/widgets/compare/abc...def\") printf 'diff --git a/src/b.rs b/src/b.rs\\n+delta\\n' ;; \"api repos/acme/widgets/tarball/abc\"|\"api repos/acme/widgets/tarball/def\") cat {} ;; *) exit 1 ;; esac",
                tarball.display()
            ),
        );
        std::env::set_var("BANTOU_REVIEWERS_DIR", std::env::temp_dir().join(format!("bantou-reviewers-test-{}", std::process::id())));
        let store = sample_store();
        let config = Config { gh, reviewer: Settings { command: claude, ..Settings::default() }, ..Config::default() };
        let pr = PrRef::parse("acme/widgets#1").unwrap();
        // The board's pull request must be open to be reviewed.
        let (id, fresh) = ask(&store, &config, &pr, "review this pull request", "2030-01-01T00:00:00Z").unwrap();
        assert!(fresh);
        assert_eq!(store.session(&id).unwrap().unwrap().role, ROLE, "it is on the board with the other sessions");
        // A second question goes to the same reviewer.
        let (again, fresh) = ask(&store, &config, &pr, "is the cache right?", "2030-01-01T00:00:01Z").unwrap();
        assert_eq!((again.as_str(), fresh), (id.as_str(), false));
        let done = run(&store, &config, &id).unwrap();
        let failed: Vec<String> = store
            .conn
            .prepare("SELECT answer FROM reviewer_msg WHERE status = 'failed'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!((done, failed), (2, vec![]));
        let calls = std::fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert!(lines[0].contains(&format!("--session-id {id}")) && lines[0].contains("+new line"), "{}", lines[0]);
        assert!(lines[1].contains(&format!("--resume {id}")) && !lines[1].contains("+new line"), "{}", lines[1]);
        // Its working folder holds the whole head and one file per diff, and is where claude ran.
        let work = scratch(&id).unwrap();
        assert_eq!(std::fs::read_to_string(work.join("head/src/a.rs")).unwrap(), "fn main() {}");
        assert!(std::fs::read_to_string(work.join("diff/001.diff")).unwrap().contains("+new line"));
        // The points were recorded once, and the answers reached the monitor as changes.
        let points = store.points(&pr).unwrap();
        assert_eq!(points.iter().filter(|point| point.text == "Cache is never cleared").count(), 1);
        let listed = list(&store).unwrap();
        assert_eq!(listed["reviewers"][0]["state"], "idle");
        assert_eq!(listed["reviewers"][0]["last_answer"], "Yes, the fix is right.");
        assert_eq!(listed["reviewers"][0]["turns"], 4);
        assert!(store.monitor_has_news().unwrap());
        // New commits: the follow-up carries only the delta.
        store.conn.execute("UPDATE pr SET head_sha = 'def' WHERE repo = 'acme/widgets' AND number = 1", []).unwrap();
        store.conn.execute("UPDATE reviewer SET head = 'abc' WHERE id = ?1", params![id]).unwrap();
        ask(&store, &config, &pr, "re-check on the new head", "2030-01-01T00:00:02Z").unwrap();
        run(&store, &config, &id).unwrap();
        let calls = std::fs::read_to_string(&log).unwrap();
        let last = calls.lines().last().unwrap();
        assert!(last.contains("+delta") && last.contains("abc is now def"), "{last}");
        assert!(work.join("delta-def/001.diff").exists());
        // Merged or closed: the reviewer ends and its session leaves the list; further questions are refused.
        assert!(store.end_reviewer("acme/widgets#1", "merged", "2030-01-02T00:00:00Z").unwrap());
        assert!(store.reviewers().unwrap().is_empty());
        assert!(!work.exists(), "the snapshot goes with the reviewer");
        assert!(store.session(&id).unwrap().unwrap().ended_at.starts_with("2030"));
        assert!(!store.end_reviewer("acme/widgets#1", "merged", "t").unwrap());
        assert_eq!(run(&store, &config, &id).unwrap(), 0);
    }

    #[test]
    fn a_failing_reviewer_is_reported_and_the_number_of_reviewers_is_limited() {
        let store = sample_store();
        let config = Config { reviewer: Settings { max_alive: 1, ..Settings::default() }, ..Config::default() };
        ask(&store, &config, &PrRef::parse("acme/widgets#1").unwrap(), "review", "t").unwrap();
        let error = ask(&store, &config, &PrRef::parse("acme/widgets#2").unwrap(), "review", "t").unwrap_err().to_string();
        assert!(error.contains("max_alive"), "{error}");
        assert!(ask(&store, &config, &PrRef::parse("acme/widgets#1").unwrap(), " ", "t").is_err());
        assert!(ask(&store, &config, &PrRef::parse("acme/nothing#1").unwrap(), "review", "t").is_err());
    }
}
