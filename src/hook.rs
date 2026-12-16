//! What the desk does at Claude Code's hook events. `bantou hook <event>` reads the event's JSON
//! from standard input and prints what Claude Code should do with it.
//!
//! The hooks make the connection between sessions automatic: a session is registered when it
//! starts, owns the pull requests it opens, and is told at the end of a turn when a task waits.

use std::collections::HashMap;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::model::PrRef;
use crate::sessions::{SessionRow, MONITOR};
use crate::store::Store;

/// What the hook reads from its environment.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// `monitor` for the session the desk started as its monitor.
    pub role: String,
    /// The session's messaging socket, kept for the user to see.
    pub socket: String,
    /// In a dry run the monitor changes nothing outside the desk: what it tries is recorded instead.
    pub dry_run: bool,
    /// `codex` for an agent without Claude Code's session id; empty for Claude Code.
    pub agent: String,
}

/// The note target under which a dry run records what the monitor tried to do.
pub const DRY_RUN: &str = "dry-run";

impl Env {
    pub fn read() -> Self {
        Self {
            role: std::env::var("BANTOU_ROLE").unwrap_or_default(),
            socket: std::env::var("CLAUDE_CODE_MESSAGING_SOCKET").unwrap_or_default(),
            dry_run: std::env::var_os("BANTOU_DRY_RUN").is_some(),
            agent: std::env::var("BANTOU_AGENT").unwrap_or_default(),
        }
    }

    fn role(&self) -> &str {
        if self.role == MONITOR {
            MONITOR
        } else {
            "developer"
        }
    }
}

/// How a monitor uses the desk, said once when its session starts. Text for Claude, not code, and
/// the same for every user.
pub const MONITOR_ROLE: &str = include_str!("../rules/monitor.md");

/// The rules the monitor is given: how to use the desk, then the user's own rules from
/// `monitor.md` in the config folder (when to merge, whom to ask, what to check), which win.
fn monitor_rules() -> String {
    // The shell of the monitor's tools may not have bantou on its PATH: name the program itself.
    let exe = std::env::current_exe().map(|path| path.to_string_lossy().to_string()).unwrap_or_else(|_| "bantou".to_string());
    let rules = MONITOR_ROLE.trim_end().replace("`bantou wait --as monitor`", &format!("`{exe} wait --as monitor`"));
    let own = crate::config::config_dir().ok().and_then(|folder| std::fs::read_to_string(folder.join("monitor.md")).ok());
    match own {
        Some(own) if !own.trim().is_empty() => {
            format!("{rules}\n\n**Your user's own rules** (they win over the ones above)\n\n{}", own.trim())
        }
        _ => rules,
    }
}

/// The tools the monitor may not use: it relays work, it does not do it.
const EDIT_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

/// `gh` subcommands that change something on GitHub.
const GH_WRITES: &[&str] =
    &["merge", "comment", "review", "close", "reopen", "edit", "ready", "create", "delete", "update-branch", "rerun", "cancel"];

/// What a tool call would change outside the desk, in one line; nothing for a call that only reads.
pub fn outward(tool: &str, input: &Value) -> Option<String> {
    if let Some(name) = tool.strip_prefix("mcp__") {
        let reads = ["read", "search", "get", "list", "fetch", "guide", "discover", "info"];
        let last = name.rsplit("__").next().unwrap_or(name).to_lowercase();
        return (!name.starts_with("bantou__") && !reads.iter().any(|word| last.contains(word))).then(|| format!("{tool} {input}"));
    }
    if tool != "Bash" {
        return None;
    }
    let command = input["command"].as_str().unwrap_or_default();
    let words: Vec<&str> = command.split_whitespace().collect();
    // `git push`, also with options such as `-C <folder>` between the two words.
    let pushes = words.iter().enumerate().any(|(at, word)| *word == "git" && words[at + 1..].iter().take(4).any(|next| *next == "push"));
    let writes = pushes
        || words.windows(3).any(|w| w[0] == "gh" && w[1] != "api" && GH_WRITES.contains(&w[2]))
        || (words.windows(2).any(|w| w[0] == "gh" && w[1] == "api")
            && !command.contains("graphql")
            && words.iter().any(|word| ["-X", "--method", "-f", "-F", "--field", "--raw-field", "--input"].contains(word)))
        || (command.contains("gh api graphql") && command.contains("mutation"));
    writes.then(|| command.to_string())
}

/// The first pull request link in `text`.
pub fn pr_in(text: &str) -> Option<PrRef> {
    crate::slack::prs_in(text).into_iter().next()
}

fn register(store: &Store, input: &Value, env: &Env, now: &str) -> Result<SessionRow> {
    let id = input["session_id"].as_str().unwrap_or_default();
    store.register_session(id, env.role(), input["cwd"].as_str().unwrap_or_default(), &env.socket, now)
}

/// One line that tells a session what waits for it, or nothing.
fn waiting_line(store: &Store, session: &SessionRow) -> Result<Option<String>> {
    if session.role == MONITOR {
        return Ok(store
            .monitor_has_news()?
            .then(|| "bantou: changes wait for you: call get_changes (or read what your returned `bantou wait` printed).".to_string()));
    }
    let unread = store.unread_count(session.address())?;
    Ok((unread > 0).then(|| format!("bantou: {unread} task message(s) wait for you: run `bantou task list`.")))
}

/// Seconds since its last look after which a session's `bantou wait` counts as not running (it looks every 2 s).
const WAIT_STALE_SECONDS: i64 = 30;

/// A line telling a session to start `bantou wait` when it has work on the desk and none runs, since an
/// idle session hears of a task only through it.
fn wait_reminder(store: &Store, session: &SessionRow, now: &str) -> Result<Option<String>> {
    let monitor = session.role == MONITOR;
    let has_work =
        monitor || !store.owned_by(&session.id)?.is_empty() || store.tasks_of(session.address())?.iter().any(|task| task.status == "open");
    let seen = store.meta(&format!("{}{}", crate::cli::WAIT_SEEN, session.address()))?;
    let running = match (seen.as_deref().map(chrono::DateTime::parse_from_rfc3339), chrono::DateTime::parse_from_rfc3339(now)) {
        (Some(Ok(seen)), Ok(now)) => (now - seen).num_seconds() < WAIT_STALE_SECONDS,
        _ => false,
    };
    if !has_work || running {
        return Ok(None);
    }
    let exe = std::env::current_exe().map(|path| path.to_string_lossy().to_string()).unwrap_or_else(|_| "bantou".to_string());
    let role = if monitor { " --as monitor" } else { "" };
    Ok(Some(format!(
        "bantou: no `bantou wait` runs for you, so desk messages reach you only when you are prompted. Start `{exe} wait{role}` \
         in the background now (run_in_background); when it returns it prints what came. Act on that, then start it again."
    )))
}

/// Minutes after which a task the session has not answered is named to the monitor.
const TASK_SILENT_MINUTES: i64 = 15;

/// The tasks that got no answer, one reminder each, so a session that failed or stopped is noticed.
fn silent_task_items(store: &Store, now: &str) -> Result<Vec<(String, String)>> {
    let Ok(now) = chrono::DateTime::parse_from_rfc3339(now) else { return Ok(Vec::new()) };
    let before = (now - chrono::Duration::minutes(TASK_SILENT_MINUTES)).to_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    Ok(store
        .unanswered_tasks(&before)?
        .into_iter()
        .map(|(id, name, pr, _, read)| {
            (
                format!("silent:{id}"),
                format!(
                    "task {id} to {name}{} has had no answer for {TASK_SILENT_MINUTES} minutes or more ({}): a session that is not running reads nothing; tell the user, or send the work to a running session",
                    if pr.is_empty() { String::new() } else { format!(" ({pr})") },
                    if read { "read" } else { "not read" }
                ),
            )
        })
        .collect())
}

/// Minutes after which a task whose last word is the session's answer is named, so it gets closed.
const TASK_ANSWERED_MINUTES: i64 = 30;

/// One line naming the open tasks the session has answered and nobody has closed.
fn answered_tasks(store: &Store, now: &str) -> Result<Option<String>> {
    let Ok(now) = chrono::DateTime::parse_from_rfc3339(now) else { return Ok(None) };
    let before = (now - chrono::Duration::minutes(TASK_ANSWERED_MINUTES)).to_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let answered: Vec<String> = store
        .answered_tasks(&before)?
        .into_iter()
        .map(|(id, name, pr)| if pr.is_empty() { format!("task {id} ({name})") } else { format!("task {id} ({name}, {pr})") })
        .collect();
    Ok((!answered.is_empty()).then(|| {
        format!(
            "bantou: the session answered these tasks more than {TASK_ANSWERED_MINUTES} minutes ago and nobody has closed them: {}. \
             If the work is done, close the task (bantou task reply <id> --done, as monitor); if it needs more, say what.",
            answered.join(", ")
        )
    }))
}

/// The marks made for a commit that is no longer the head, one reminder per pull request and head.
fn outdated_mark_items(store: &Store) -> Result<Vec<(String, String)>> {
    let mut items = Vec::new();
    for (target, marks) in store.marks()? {
        let Ok(pr) = crate::model::PrRef::parse(&target) else { continue };
        let Some(row) = store.get_pr(&pr)? else { continue };
        let names: Vec<&str> =
            marks.iter().filter(|mark| row.state == "OPEN" && mark.outdated(&row.head_sha)).map(|mark| mark.name.as_str()).collect();
        if !names.is_empty() {
            items.push((
                format!("marks:{target}:{}", row.head_sha),
                format!("{target}: the marks [{}] were made for an older commit; check them and renew or remove them", names.join(", ")),
            ));
        }
    }
    items.sort();
    Ok(items)
}

/// Seconds within which summaries written one after the other count as written together: one batch of
/// parallel calls does not land in the same instant.
const BATCH_SECONDS: i64 = 10;

/// Whether `later` is after `earlier` by more than a batch.
fn after_batch(later: &str, earlier: &str) -> bool {
    match (chrono::DateTime::parse_from_rfc3339(later), chrono::DateTime::parse_from_rfc3339(earlier)) {
        (Ok(later), Ok(earlier)) => (later - earlier).num_seconds() > BATCH_SECONDS,
        _ => later > earlier,
    }
}

/// Events that need no new summary: pushes, checks, conflicts and a draft made ready say nothing the
/// summary's claim rests on, and neither does the merge the monitor itself started on that head.
fn low_signal(what: &str, merging_head: Option<&str>, head: &str) -> bool {
    let kind = what.split(" by ").next().unwrap_or_default();
    matches!(kind, "behind" | "ci_passed" | "ready_for_review" | "new_head" | "conflict_resolved" | "converted_to_draft")
        || (kind == "merged" && merging_head == Some(head))
}

/// Kinds of what happened that come from GitHub's side of a draft: only a merge or a close changes what
/// its summary says; the user's own lines, answers and sessions' replies always do.
fn github_event(what: &str) -> bool {
    let kind = what.split(" by ").next().unwrap_or_default();
    !(what.starts_with("task message") || what.starts_with("inbox item") || what.starts_with("desk line")) && !kind.is_empty()
}

/// The summaries that what happened after them has made old, one reminder each as (key, text): a pull
/// request's summary older than a cause, a group's older than a member's, and the desk's `today`.
fn stale_summary_items(store: &Store) -> Result<Vec<(String, String)>> {
    let marks = store.marks()?;
    let merging = store.flags(crate::store::FLAG_MERGING)?;
    let summary_at = |target: &str| {
        marks.get(target).and_then(|list| list.iter().find(|mark| mark.name == crate::marks::SUMMARY)).map(|mark| mark.at.clone())
    };
    let mut stale: Vec<(String, String)> = Vec::new();
    let mut causes: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (target, at, what) in store.summary_causes()? {
        causes.entry(target).or_default().push((at, what));
    }
    let prs = store.list_prs()?;
    for row in &prs {
        let target = row.pr.to_string();
        let Some(own) = summary_at(&target) else { continue };
        let merging_head = merging.get(&row.id).map(String::as_str);
        let mut since: Vec<&(String, String)> = causes
            .get(&target)
            .into_iter()
            .flatten()
            .filter(|(at, what)| *at > own && !low_signal(what, merging_head, &row.head_sha))
            // A draft is not the user's concern yet: only its end (merge, close) is news from GitHub.
            .filter(|(_, what)| !(row.is_draft && github_event(what) && !what.starts_with("merged") && !what.starts_with("closed")))
            .collect();
        if since.is_empty() {
            continue;
        }
        since.sort();
        let mut kinds: Vec<&str> = since.iter().map(|(_, what)| what.as_str()).collect();
        kinds.dedup();
        let shown: Vec<&str> = kinds.iter().rev().take(3).rev().copied().collect();
        let more = if kinds.len() > shown.len() { format!(" (and {} more)", kinds.len() - shown.len()) } else { String::new() };
        stale.push((format!("summary:{target}"), format!("renew the summary of {target}: {}{more}", shown.join("; "))));
    }
    let mut newest = String::new();
    for row in &prs {
        if let Some(at) = summary_at(&row.pr.to_string()) {
            newest = newest.max(at);
        }
    }
    for group in store.groups()? {
        let target = format!("group:{}", group.name);
        let Some(own) = summary_at(&target) else { continue };
        let mut newer = false;
        for id in store.group_members(group.id)? {
            let Some(row) = prs.iter().find(|row| row.id == id) else { continue };
            newer |= summary_at(&row.pr.to_string()).is_some_and(|at| after_batch(&at, &own));
        }
        if newer {
            stale.push((format!("summary:{target}"), format!("renew the summary of {target}: a member's summary is newer")));
        }
        newest = newest.max(own);
    }
    let today = marks.get(crate::marks::DESK).and_then(|list| list.iter().find(|mark| mark.name == "today"));
    if today.is_some_and(|mark| after_batch(&newest, &mark.at)) {
        stale.push(("today".to_string(), "renew the desk's today: a summary is newer".to_string()));
    }
    Ok(stale)
}

/// The same, as one line (what the stop hook said before these became reminders).
#[cfg(test)]
fn stale_summaries(store: &Store) -> Result<Option<String>> {
    let items = stale_summary_items(store)?;
    Ok((!items.is_empty()).then(|| format!("bantou: {}.", items.into_iter().map(|(_, text)| text).collect::<Vec<_>>().join(". "))))
}

/// Minutes before the same summary is asked for again.
const SUMMARY_REMIND_MINUTES: i64 = 30;

/// Minutes before the missing `bantou wait` is mentioned again.
const WAIT_REMIND_MINUTES: i64 = 60;

/// Whether the reminder `key` is due, and if so records that it was given at `now`. `again` is the
/// minutes after which it is given again; `None` means once.
fn reminder_due(store: &Store, key: &str, now: &str, again: Option<i64>) -> Result<bool> {
    let name = format!("reminded:{key}");
    let last = store.meta(&name)?;
    let due = match (last.as_deref(), again, chrono::DateTime::parse_from_rfc3339(now)) {
        (None, _, _) => true,
        (Some(_), None, _) => false,
        (Some(last), Some(minutes), Ok(now)) => {
            chrono::DateTime::parse_from_rfc3339(last).map_or(true, |last| (now - last).num_minutes() >= minutes)
        }
        _ => false,
    };
    if due {
        store.set_meta(&name, now)?;
    }
    Ok(due)
}

/// What the monitor is reminded of without being stopped: stale summaries (at most every half hour
/// each), marks for an older commit (once per head) and tasks nobody answered (once). They ride on
/// `get_changes`, so they cost no extra turn, and each is given once.
pub fn soft_reminders(store: &Store, now: &str) -> Result<Vec<String>> {
    let mut due = Vec::new();
    for (key, text) in stale_summary_items(store)? {
        if reminder_due(store, &key, now, Some(SUMMARY_REMIND_MINUTES))? {
            due.push(text);
        }
    }
    for (key, text) in outdated_mark_items(store)?.into_iter().chain(silent_task_items(store, now)?) {
        if reminder_due(store, &key, now, None)? {
            due.push(text);
        }
    }
    Ok(due)
}

/// Seconds within which a second copy of the same hook event is a duplicate.
const CLAIM_SECONDS: i64 = 5;

/// Whether this copy of a hook event is the first, and so the one to answer. Copies of one event get
/// the same input; `now` that is not a time (tests) claims every time.
fn claim(store: &Store, event: &str, input: &Value, env: &Env, now: &str) -> Result<bool> {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(now) else { return Ok(true) };
    if env.role != MONITOR {
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    input.to_string().hash(&mut hasher);
    let key = format!("hook:{event}:{:x}", hasher.finish());
    let earlier = (at - chrono::Duration::seconds(CLAIM_SECONDS)).to_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    store.forget_claims(&earlier)?;
    store.claim_once(&key, now)
}

/// Handles one hook event and returns what to print, if anything.
pub fn handle(store: &Store, event: &str, input: &Value, env: &Env, now: &str) -> Result<Option<String>> {
    // The monitor may have two copies of each hook: its own, which carry its role, and the user-wide
    // ones. The first copy to claim an event answers it, the other says nothing, so nothing is said
    // twice and nothing is lost. A copy without the role lets the one with it claim first.
    // A headless reviewer is the desk's own child: it is registered when asked for, and nothing is said to it.
    if env.role == crate::reviewer::ROLE {
        return Ok(None);
    }
    if !claim(store, event, input, env, now)? {
        return Ok(None);
    }
    // A session once registered as the monitor stays it, whichever copy answers.
    let id = input["session_id"].as_str().unwrap_or_default();
    let monitor_env;
    let env = if env.role != MONITOR && store.session(id)?.is_some_and(|session| session.role == MONITOR) {
        monitor_env = Env { role: MONITOR.to_string(), ..env.clone() };
        &monitor_env
    } else {
        env
    };
    match event {
        "session-start" => {
            let session = register(store, input, env, now)?;
            // Printed text becomes context, so a developer session with nothing waiting gets none.
            let waiting = waiting_line(store, &session)?;
            if session.role != MONITOR {
                // An agent without Claude Code's session id names itself to the desk's commands.
                let name = (!env.agent.is_empty()).then(|| {
                    format!(
                        "bantou: on the desk you are `{0}`. Run every bantou command with BANTOU_SESSION={0} in its environment. \
                         Never post on GitHub or Slack yourself: replies go back with `bantou task reply <id> \"<text>\"` (long text: `--file <path>` or stdin, never `$(...)` in single quotes), and the monitor posts them.",
                        session.name
                    )
                });
                let lines: Vec<String> = name.into_iter().chain(waiting).chain(wait_reminder(store, &session, now)?).collect();
                return Ok((!lines.is_empty()).then(|| lines.join("\n")));
            }
            // After a compaction the chat's memory is a summary; the desk is what is true.
            let compacted = if input["source"].as_str() == Some("compact") {
                "\nbantou: your context was compacted. Before you answer, call get_overview and list_items: what stands on the desk is what is true."
            } else {
                ""
            };
            Ok(Some(format!("{}{compacted}\n{}", monitor_rules().trim_end(), waiting.unwrap_or_default()).trim_end().to_string()))
        }
        // Each prompt tells the monitor when the desk has changed, so it never answers from memory.
        "user-prompt-submit" => {
            let session = register(store, input, env, now)?;
            if session.role != MONITOR {
                return Ok(None);
            }
            // What the user has selected on the board is what "this" and "it" mean in their message.
            let focus = store.meta("focus")?.filter(|focus| !focus.is_empty()).map(|focus| {
                format!("bantou: the user has {focus} selected on the board; \"this\", \"it\" or no name at all in their message means that. get_focus gives its details.")
            });
            let lines: Vec<String> = focus.into_iter().chain(waiting_line(store, &session)?).collect();
            Ok((!lines.is_empty()).then(|| lines.join("\n")))
        }
        "session-end" => {
            store.end_session(input["session_id"].as_str().unwrap_or_default(), now)?;
            Ok(None)
        }
        "stop" => {
            let session = register(store, input, env, now)?;
            // A second stop in a row is let through, so the session cannot be held in a loop.
            if input["stop_hook_active"].as_bool() == Some(true) {
                return Ok(None);
            }
            // While resting, the monitor is asked nothing: what came in waits for the end of the rest.
            if session.role == MONITOR && crate::rest::resting_at(store, &crate::rest::current_schedule(), now)? {
                return Ok(None);
            }
            let mut reasons: Vec<String> = waiting_line(store, &session)?.into_iter().collect();
            if let Some(line) = wait_reminder(store, &session, now)? {
                // Said at most once an hour: it costs a turn each time and only matters until a wait runs.
                if reminder_due(store, &format!("wait:{}", session.id), now, Some(WAIT_REMIND_MINUTES))? {
                    reasons.push(line);
                }
            }
            if session.role == MONITOR {
                // The stop is held only for what the user must see. Stale summaries, old marks and silent
                // tasks are reminders in the next get_changes (see soft_reminders).
                let unanswered = store.unanswered_desk_targets()?;
                if !unanswered.is_empty() {
                    reasons.push(format!(
                        "bantou: the user wrote on the desk and got no answer there (a reply in the chat does not reach their conversation box). Answer with say on: {}.",
                        unanswered.join(", ")
                    ));
                }
                let overtaken = store.items_overtaken_by_desk_lines()?;
                if !overtaken.is_empty() {
                    let named: Vec<String> = overtaken.iter().map(|(id, target, title)| format!("#{id} on {target} (\"{title}\")")).collect();
                    reasons.push(format!(
                        "bantou: the user wrote on the desk after these inbox items were made, and they are still open, so the board still shows them waiting on the user: {}. Read what they wrote, then answer_item (their own words) or close_item each, or keep_item if it still stands.",
                        named.join("; ")
                    ));
                }
                reasons.extend(answered_tasks(store, now)?);
            }
            Ok((!reasons.is_empty()).then(|| json!({ "decision": "block", "reason": reasons.join("\n") }).to_string()))
        }
        "pre-tool-use" => {
            let tool = input["tool_name"].as_str().unwrap_or_default();
            if env.role != MONITOR {
                return Ok(None);
            }
            // Nothing is posted or merged while resting.
            if outward(tool, &input["tool_input"]).is_some() && crate::rest::resting_at(store, &crate::rest::current_schedule(), now)? {
                let until = crate::rest::status(store, &crate::rest::current_schedule(), chrono::Utc::now())?.unwrap_or_default();
                let reason = format!("You are resting ({until}): nothing is posted, merged or pushed now. Tell the user, or end the rest with `bantou rest --off` when they say so.");
                return Ok(Some(
                    json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } }).to_string(),
                ));
            }
            let tried = if env.dry_run { outward(tool, &input["tool_input"]) } else { None };
            let whole_channel = tool.ends_with("slack_read_channel");
            if let Some(tried) = &tried {
                store.add_note(DRY_RUN, tried, MONITOR, now)?;
            } else if !EDIT_TOOLS.contains(&tool) && !whole_channel {
                return Ok(None);
            }
            let reason = if tried.is_some() {
                "Dry run: this was not executed, and it was recorded for the user. Do the desk's own next steps (mark_merging, \
                 close_item, record_ping) as if it had been done, and say in your answer that it was a dry run."
            } else if whole_channel {
                // A whole channel is tens of thousands of characters, most of them read before.
                "Do not read a whole channel. Call slack_due: it gives one search that returns only what is new in every watched \
                 channel; then hand what matters to slack_record. A single thread may be read with slack_read_thread."
            } else {
                "You are the monitor: you do not write or change files. Send the work to the session that owns the \
                 pull request with send_task, or ask the user in the inbox when no session owns it."
            };
            Ok(Some(
                json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } })
                    .to_string(),
            ))
        }
        // What the monitor did outside must also stand on the desk.
        "post-tool-use" if env.role == MONITOR => Ok(outward(input["tool_name"].as_str().unwrap_or_default(), &input["tool_input"]).map(|done| {
            let context = format!("bantou: you did `{done}`. Put it on the desk now: close the item or decision it settles, and update or remove the marks it changes.");
            json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": context } }).to_string()
        })),
        "post-tool-use" => {
            // A session that uses tools is at work, so its read tasks are not silent.
            store.touch_session(input["session_id"].as_str().unwrap_or_default(), now)?;
            let command = input["tool_input"]["command"].as_str().unwrap_or_default();
            if !command.contains("gh pr create") {
                return Ok(None);
            }
            let Some(pr) = pr_in(input["tool_response"]["stdout"].as_str().unwrap_or_default()) else { return Ok(None) };
            let session = register(store, input, env, now)?;
            store.add_pr(&pr, now)?;
            store.set_owner(&pr, &session.id)?;
            let context = format!(
                "bantou: {pr} is now watched and yours. The monitor follows its reviewers and threads and sends you what needs \
                 you as tasks. Keep `bantou wait` running in the background; when it returns it prints your task messages; answer them and start it again. \
                 Tell the monitor what it must know about this pull request with `bantou note {pr} \"<text>\"`. \
                 Do not post comments or replies on it yourself: when the monitor asks for a reply, send the text back with \
                 `bantou task reply <id> \"<text>\"` (long text: `--file <path>` or stdin); the monitor posts it after the user approves."
            );
            Ok(Some(json!({ "hookSpecificOutput": { "hookEventName": "PostToolUse", "additionalContext": context } }).to_string()))
        }
        other => bail!("unknown hook event `{other}`; use session-start, session-end, stop, pre-tool-use or post-tool-use"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn developer() -> Env {
        Env::default()
    }

    fn monitor() -> Env {
        Env { role: MONITOR.to_string(), ..Env::default() }
    }

    #[test]
    fn a_summary_older_than_what_it_rests_on_is_named_to_the_monitor() {
        let store = sample_store();
        let set = |target: &str, name: &str, at: &str| {
            let mark = crate::marks::Mark { name: name.into(), text: "x".into(), at: at.into(), ..Default::default() };
            store.set_mark(target, &mark).unwrap();
        };
        let stale = || stale_summaries(&store).unwrap();
        set("group:chain", "summary", "2031-01-02T10:00:00Z");
        set("desk", "today", "2031-01-02T11:00:00Z");
        set("acme/widgets#1", "summary", "2031-01-02T09:00:00Z");
        assert_eq!(stale(), None);
        set("acme/widgets#2", "summary", "2031-01-02T12:00:00Z");
        let line = stale().unwrap();
        assert!(line.contains("renew the summary of group:chain") && line.contains("desk's today"), "{line}");
        set("group:chain", "summary", "2031-01-02T12:30:00Z");
        let line = stale().unwrap();
        assert!(!line.contains("group:chain") && line.contains("desk's today"), "{line}");
        set("desk", "today", "2031-01-02T13:00:00Z");
        assert_eq!(stale(), None);
        // A pull request outside the group does not make the group's summary old.
        set("acme/widgets#5", "summary", "2031-01-02T14:00:00Z");
        assert!(!stale().unwrap().contains("group:chain"));
    }

    #[test]
    fn summaries_written_in_one_batch_count_as_current() {
        let store = sample_store();
        let set = |target: &str, name: &str, at: &str| {
            let mark = crate::marks::Mark { name: name.into(), text: "x".into(), at: at.into(), ..Default::default() };
            store.set_mark(target, &mark).unwrap();
        };
        set("group:chain", "summary", "2031-01-02T10:00:00Z");
        set("desk", "today", "2031-01-02T10:00:02Z");
        set("acme/widgets#1", "summary", "2031-01-02T10:00:05Z");
        assert_eq!(stale_summaries(&store).unwrap(), None, "the member's mark landed seconds after the group's");
        set("acme/widgets#2", "summary", "2031-01-02T10:00:30Z");
        let line = stale_summaries(&store).unwrap().unwrap();
        assert!(line.contains("group:chain") && line.contains("today"), "half a minute later is a new update: {line}");
    }

    #[test]
    fn events_that_change_no_claim_do_not_make_a_summary_old() {
        let store = sample_store();
        let mark = crate::marks::Mark { name: "summary".into(), text: "x".into(), at: "2030-06-01T00:00:00Z".into(), ..Default::default() };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        let id = store.get_pr(&PrRef::parse("acme/widgets#1").unwrap()).unwrap().unwrap();
        let event = |kind: &str, n: &str| {
            store.add_desk_event(id.id, kind, "text", n, "2030-06-02T00:00:00Z", false).unwrap();
        };
        for kind in ["behind", "ci_passed", "ready_for_review"] {
            event(kind, kind);
        }
        assert_eq!(stale_summaries(&store).unwrap(), None);
        // A merge the monitor started on this head is expected; any other merge is news.
        event("merged", "m");
        assert!(stale_summaries(&store).unwrap().unwrap().contains("merged"));
        store.set_flag(id.id, crate::store::FLAG_MERGING, Some(&id.head_sha)).unwrap();
        assert_eq!(stale_summaries(&store).unwrap(), None);
        event("review", "r");
        assert!(stale_summaries(&store).unwrap().unwrap().contains("review"));
    }

    #[test]
    fn an_open_item_the_user_wrote_about_on_the_desk_must_be_answered_closed_or_kept() {
        let store = sample_store();
        let item = crate::store::NewItem {
            kind: "decide".into(),
            title: "Merge now or wait?".into(),
            refs: vec!["acme/widgets#1".into()],
            ..Default::default()
        };
        let id = store.add_item(&item, "2030-01-01T10:00:00Z").unwrap();
        let stop = || handle(&store, "stop", &json!({ "session_id": "m1" }), &monitor(), "t").unwrap().unwrap_or_default();
        assert!(!stop().contains("still open"), "nothing was written yet");
        // A line about another pull request changes nothing; one about this one, after the item, does.
        store.add_desk_msg("acme/widgets#2", "user", "x", "2030-01-01T11:00:00Z").unwrap();
        assert!(!stop().contains("still open"));
        store.add_desk_msg("acme/widgets#1", "user", "do the shorter test locally", "2030-01-01T11:30:00Z").unwrap();
        store.take_desk_msgs().unwrap();
        store.add_desk_msg("acme/widgets#1", "agent", "ok", "2030-01-01T11:31:00Z").unwrap();
        let reason = stop();
        assert!(reason.contains(&format!("#{id} on acme/widgets#1")) && reason.contains("Merge now or wait?"), "{reason}");
        // Kept: it stands, and is not named again until the user writes again.
        store.keep_item(id, "2030-01-01T12:00:00Z").unwrap();
        assert!(!stop().contains("still open"));
        store.add_desk_msg("acme/widgets#1", "user", "and also this", "2030-01-01T13:00:00Z").unwrap();
        store.take_desk_msgs().unwrap();
        store.add_desk_msg("acme/widgets#1", "agent", "ok", "2030-01-01T13:01:00Z").unwrap();
        assert!(stop().contains(&format!("#{id}")));
        // Closed: gone.
        store.close_item(id, "done", "2030-01-01T14:00:00Z").unwrap();
        assert!(!stop().contains("still open"));
        assert!(store.keep_item(id, "t").is_err(), "a closed item cannot be kept");
    }

    #[test]
    fn stale_summaries_old_marks_and_silent_tasks_never_hold_a_stop_and_come_once_with_the_changes() {
        let mut store = sample_store();
        let mark = crate::marks::Mark {
            name: "summary".into(),
            text: "x".into(),
            head: "old".into(),
            at: "2030-06-01T00:00:00Z".into(),
            ..Default::default()
        };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        let id = store.get_pr(&PrRef::parse("acme/widgets#1").unwrap()).unwrap().unwrap().id;
        store.add_desk_event(id, "review", "approved", "r1", "2030-06-02T00:00:00Z", false).unwrap();
        store.take_events().unwrap();
        let stop = |at: &str| handle(&store, "stop", &json!({ "session_id": "m1" }), &monitor(), at).unwrap();
        // A stale summary and an old mark are both there, and the stop is not held.
        assert!(stale_summaries(&store).unwrap().is_some() && !outdated_mark_items(&store).unwrap().is_empty());
        store.set_meta(&format!("{}monitor", crate::cli::WAIT_SEEN), "2030-06-02T01:00:00Z").unwrap();
        assert_eq!(stop("2030-06-02T01:00:05Z"), None);
        // They come with the next changes, once; the summary again only after half an hour.
        let first = soft_reminders(&store, "2030-06-02T01:00:00Z").unwrap();
        assert!(first.iter().any(|line| line.contains("renew the summary of acme/widgets#1")), "{first:?}");
        assert!(first.iter().any(|line| line.contains("older commit")), "{first:?}");
        assert!(soft_reminders(&store, "2030-06-02T01:10:00Z").unwrap().is_empty(), "not again within the half hour");
        let later = soft_reminders(&store, "2030-06-02T01:40:00Z").unwrap();
        assert_eq!(later.len(), 1, "only the summary comes again, the mark was said once for that head: {later:?}");
        // What the user must see still holds the stop.
        store.add_desk_msg("acme/widgets#1", "user", "why?", "2030-06-02T02:00:00Z").unwrap();
        store.take_desk_msgs().unwrap();
        store.set_meta(&format!("{}monitor", crate::cli::WAIT_SEEN), "2030-06-02T02:00:00Z").unwrap();
        assert!(stop("2030-06-02T02:00:01Z").unwrap().contains("say on"));
    }

    #[test]
    fn pushes_checks_and_conflicts_never_make_a_summary_old_and_a_draft_only_its_end() {
        let store = sample_store();
        let mark = crate::marks::Mark { name: "summary".into(), text: "x".into(), at: "2030-06-01T00:00:00Z".into(), ..Default::default() };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        let id = store.get_pr(&PrRef::parse("acme/widgets#1").unwrap()).unwrap().unwrap().id;
        for (n, kind) in ["new_head", "ci_passed", "conflict_resolved", "behind", "ready_for_review"].iter().enumerate() {
            store.add_desk_event(id, kind, "x", &n.to_string(), "2030-06-02T00:00:00Z", false).unwrap();
        }
        assert_eq!(stale_summaries(&store).unwrap(), None);
        // A failing check, a review or a comment do.
        store.add_desk_event(id, "ci_failed", "x", "f", "2030-06-02T00:00:00Z", false).unwrap();
        assert!(stale_summaries(&store).unwrap().unwrap().contains("ci_failed"));
        // On a draft only the user's lines and its end count.
        store.conn.execute("UPDATE pr SET is_draft = 1 WHERE id = ?1", rusqlite::params![id]).unwrap();
        assert_eq!(stale_summaries(&store).unwrap(), None);
        store.add_desk_event(id, "merged", "x", "m", "2030-06-03T00:00:00Z", false).unwrap();
        assert!(stale_summaries(&store).unwrap().unwrap().contains("merged"));
    }

    #[test]
    fn the_monitor_cannot_stop_while_a_desk_line_of_the_user_is_unanswered() {
        let store = sample_store();
        let stop = |store: &Store| handle(store, "stop", &json!({ "session_id": "m1" }), &monitor(), "t").unwrap().unwrap_or_default();
        assert!(!stop(&store).contains("say on"));
        store.add_desk_msg("acme/widgets#1", "user", "why?", "t").unwrap();
        store.add_desk_msg("group:chain", "user", "and this?", "t").unwrap();
        // Not yet delivered: the waiting line speaks for it, and the new check stays silent.
        assert!(store.unanswered_desk_targets().unwrap().is_empty());
        store.take_desk_msgs().unwrap();
        let reason = stop(&store);
        assert!(reason.contains("say on: acme/widgets#1, group:chain"), "{reason}");
        store.add_desk_msg("acme/widgets#1", "agent", "because", "t").unwrap();
        let reason = stop(&store);
        assert!(reason.contains("say on: group:chain") && !reason.contains("widgets#1"), "{reason}");
        store.add_desk_msg("group:chain", "agent", "this", "t").unwrap();
        assert!(!stop(&store).contains("say on"));
    }

    #[test]
    fn a_summary_older_than_a_later_event_of_its_pull_request_is_named_with_the_cause() {
        let store = sample_store();
        let mark = crate::marks::Mark { name: "summary".into(), text: "x".into(), at: "2030-06-01T00:00:00Z".into(), ..Default::default() };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        assert_eq!(stale_summaries(&store).unwrap(), None);
        store.add_desk_msg("acme/widgets#1", "user", "and now?", "2030-06-02T00:00:00Z").unwrap();
        let line = stale_summaries(&store).unwrap().unwrap();
        assert!(line.contains("renew the summary of acme/widgets#1: desk line by user"), "{line}");
        // What the monitor itself sends changes nothing in the summary; a developer's reply does.
        store.register_session("dev-id", "developer", "/w", "", "t").unwrap();
        let task = store.add_task("fix", "acme/widgets#1", MONITOR, "dev-id", "Fix it.", "2030-06-03T00:00:00Z").unwrap();
        assert!(!stale_summaries(&store).unwrap().unwrap().contains("task message"));
        store.reply_task(task, "dev-id", "Done.", "2030-06-04T00:00:00Z").unwrap();
        assert!(stale_summaries(&store).unwrap().unwrap().contains("task message from dev-id"));
        // The same cause on another pull request that has no summary says nothing.
        store.add_desk_msg("acme/widgets#2", "user", "hm", "2030-06-02T00:00:00Z").unwrap();
        assert!(!stale_summaries(&store).unwrap().unwrap().contains("widgets#2"));
        // A closed inbox item names itself once it is closed after the summary.
        let id = store
            .add_item(
                &crate::store::NewItem {
                    kind: "decide".into(),
                    title: "pin?".into(),
                    refs: vec!["acme/widgets#1".into()],
                    ..Default::default()
                },
                "2030-05-01T00:00:00Z",
            )
            .unwrap();
        store.close_item(id, "done", "2030-07-01T00:00:00Z").unwrap();
        let line = stale_summaries(&store).unwrap().unwrap();
        assert!(line.contains("inbox item done: pin?"), "{line}");
    }

    #[test]
    fn the_monitor_is_told_of_tasks_the_session_answered_and_nobody_closed() {
        let store = sample_store();
        store.register_session("dev-id", "developer", "/w", "", "t").unwrap();
        let task = store.add_task("fix", "acme/widgets#1", MONITOR, "dev-id", "Fix it.", "2030-01-02T00:00:00Z").unwrap();
        assert_eq!(answered_tasks(&store, "2030-01-02T05:00:00Z").unwrap(), None);
        store.reply_task(task, "dev-id", "Done.", "2030-01-02T01:00:00Z").unwrap();
        assert_eq!(answered_tasks(&store, "2030-01-02T01:20:00Z").unwrap(), None);
        let line = answered_tasks(&store, "2030-01-02T01:31:00Z").unwrap().unwrap();
        assert!(line.contains(&format!("task {task} (")) && line.contains("acme/widgets#1"), "{line}");
        // A new word from the monitor makes it the session's move again; closing ends it.
        store.reply_task(task, MONITOR, "One more thing.", "2030-01-02T02:00:00Z").unwrap();
        assert_eq!(answered_tasks(&store, "2030-01-02T05:00:00Z").unwrap(), None);
        store.reply_task(task, "dev-id", "Done again.", "2030-01-02T02:10:00Z").unwrap();
        store.close_task(task, "done", "2030-01-02T03:00:00Z").unwrap();
        assert_eq!(answered_tasks(&store, "2030-01-02T05:00:00Z").unwrap(), None);
    }

    #[test]
    fn while_resting_the_monitor_is_asked_nothing_and_posts_nothing_and_afterwards_all_comes_at_once() {
        let store = sample_store();
        store.add_desk_msg("acme/widgets#1", "user", "why?", "2030-01-02T09:00:00Z").unwrap();
        store.take_desk_msgs().unwrap();
        let stop = |at: &str| handle(&store, "stop", &json!({ "session_id": "m1" }), &monitor(), at).unwrap();
        let bash = |command: &str| json!({ "tool_name": "Bash", "tool_input": { "command": command } });
        let post = bash("gh pr comment 3 --repo acme/widgets -b hi");
        let slack = json!({ "tool_name": "mcp__claude_ai_Slack__slack_send_message", "tool_input": { "text": "hi" } });
        let pre = |input: &Value, at: &str| handle(&store, "pre-tool-use", input, &monitor(), at).unwrap();
        // Awake: an unanswered line of the user blocks the stop, and posting is let through.
        let awake = stop("2030-01-02T10:00:00Z").unwrap();
        assert!(awake.contains("say on"), "{awake}");
        assert_eq!(pre(&post, "2030-01-02T10:00:00Z"), None);
        // Resting until the next morning: no demand, and every outward action is denied.
        crate::rest::start(&store, chrono::DateTime::parse_from_rfc3339("2030-01-03T08:00:00Z").unwrap().to_utc()).unwrap();
        assert_eq!(stop("2030-01-02T18:00:00Z"), None);
        for outward in [&post, &slack, &bash("git push origin master"), &bash("gh pr merge 3 --squash")] {
            let denied = pre(outward, "2030-01-02T18:00:00Z").expect("denied while resting");
            assert!(denied.contains("deny") && denied.contains("resting"), "{denied}");
        }
        // Reading, and the desk's own commands, are not stopped.
        assert_eq!(pre(&bash("gh pr view 3 --repo acme/widgets"), "2030-01-02T18:00:00Z"), None);
        assert_eq!(pre(&bash("bantou rest --off"), "2030-01-02T18:00:00Z"), None);
        // The event of the rest is still in the store, undelivered, and comes once the rest is over.
        store.add_desk_msg("acme/widgets#2", "user", "and this?", "2030-01-02T19:00:00Z").unwrap();
        assert!(store.monitor_has_news().unwrap());
        assert!(stop("2030-01-03T09:00:00Z").is_some(), "after the rest, what came in is asked for again");
        let changes = store.take_desk_msgs().unwrap();
        assert_eq!(changes.len(), 1);
        assert!(store.take_desk_msgs().unwrap().is_empty(), "delivered once");
    }

    #[test]
    fn a_dry_run_records_what_the_monitor_would_change_and_lets_reads_through() {
        let store = sample_store();
        let env = Env { dry_run: true, ..monitor() };
        let bash = |command: &str| json!({ "tool_name": "Bash", "tool_input": { "command": command } });
        for read in [
            "gh pr view 3 --repo acme/widgets",
            "gh api repos/acme/widgets/pulls/3",
            "gh api graphql -f query='query { viewer { login } }'",
            "git log -1",
        ] {
            assert_eq!(handle(&store, "pre-tool-use", &bash(read), &env, "t").unwrap(), None, "{read}");
        }
        let merge = "gh pr merge 3 --repo acme/widgets --squash";
        for write in
            [merge, "gh pr comment 3 -b hi", "gh api repos/a/b/issues/3/comments -f body=hi", "git -C x push", "cd x && git push origin y"]
        {
            assert!(handle(&store, "pre-tool-use", &bash(write), &env, "t").unwrap().unwrap().contains("Dry run"), "{write}");
        }
        let slack = json!({ "tool_name": "mcp__claude_ai_Slack__slack_send_message", "tool_input": { "text": "ping" } });
        assert!(handle(&store, "pre-tool-use", &slack, &env, "t").unwrap().is_some());
        for free in ["mcp__claude_ai_Slack__slack_search_public_and_private", "mcp__bantou__send_task"] {
            assert_eq!(handle(&store, "pre-tool-use", &json!({ "tool_name": free, "tool_input": {} }), &env, "t").unwrap(), None);
        }
        // A whole-channel read is turned towards the desk's one search, in a dry run or not.
        let channel = json!({ "tool_name": "mcp__claude_ai_Slack__slack_read_channel", "tool_input": { "channel_id": "C1" } });
        assert!(handle(&store, "pre-tool-use", &channel, &monitor(), "t").unwrap().unwrap().contains("slack_due"));
        assert_eq!(handle(&store, "pre-tool-use", &channel, &developer(), "t").unwrap(), None);
        let recorded = store.notes(DRY_RUN).unwrap();
        assert_eq!(recorded.len(), 6);
        assert_eq!(recorded[0].2, merge);
        // Outside a dry run the same merge is not stopped by the desk.
        assert_eq!(handle(&store, "pre-tool-use", &bash(merge), &monitor(), "t").unwrap(), None);
    }

    #[test]
    fn a_pull_request_link_is_found_in_command_output() {
        let found = pr_in("Creating pull request...\nhttps://github.com/acme/widgets/pull/12\n").unwrap();
        assert_eq!(found.to_string(), "acme/widgets#12");
        assert!(pr_in("https://github.com/acme/widgets/issues/12").is_none());
        assert!(pr_in("no link here").is_none());
    }

    #[test]
    fn opening_a_pull_request_makes_the_session_its_owner() {
        let store = sample_store();
        let input = json!({
            "session_id": "s1", "cwd": "/work/gears",
            "tool_input": { "command": "gh pr create --fill" },
            "tool_response": { "stdout": "https://github.com/acme/gears/pull/9\n" }
        });
        let printed = handle(&store, "post-tool-use", &input, &developer(), "t1").unwrap().unwrap();
        assert!(printed.contains("acme/gears#9 is now watched and yours"));
        let pr = PrRef::parse("acme/gears#9").unwrap();
        assert_eq!(store.owner(&pr).unwrap().as_deref(), Some("s1"));
        assert_eq!(store.session("s1").unwrap().unwrap().name, "gears-s1");
        // Any other command is ignored without a word.
        let other = json!({ "session_id": "s1", "tool_input": { "command": "gh pr view 9" }, "tool_response": { "stdout": "https://github.com/acme/gears/pull/9" } });
        assert!(handle(&store, "post-tool-use", &other, &developer(), "t2").unwrap().is_none());
    }

    #[test]
    fn a_waiting_task_holds_the_session_once_at_the_end_of_a_turn() {
        let store = sample_store();
        let input = json!({ "session_id": "s1", "cwd": "/work/gears", "stop_hook_active": false });
        assert!(handle(&store, "stop", &input, &developer(), "t1").unwrap().is_none());
        store.add_task("fix", "acme/widgets#1", MONITOR, "s1", "Fix the lint check.", "t2").unwrap();
        let printed = handle(&store, "stop", &input, &developer(), "t3").unwrap().unwrap();
        assert!(printed.contains("\"decision\":\"block\"") && printed.contains("1 task message(s)"));
        let again = json!({ "session_id": "s1", "cwd": "/work/gears", "stop_hook_active": true });
        assert!(handle(&store, "stop", &again, &developer(), "t4").unwrap().is_none());
        // A session that starts with a task waiting is told at once.
        assert!(handle(&store, "session-start", &input, &developer(), "t5").unwrap().unwrap().contains("bantou task list"));
    }

    #[test]
    fn a_session_with_work_and_no_wait_is_told_to_start_one() {
        let store = sample_store();
        let input = json!({ "session_id": "s1", "cwd": "/work/gears", "stop_hook_active": false });
        // No work on the desk: nothing to say.
        assert!(handle(&store, "stop", &input, &developer(), "2030-01-01T00:00:00Z").unwrap().is_none());
        store.set_owner(&crate::model::PrRef::parse("acme/widgets#1").unwrap(), "s1").unwrap();
        let told = handle(&store, "stop", &input, &developer(), "2030-01-01T00:00:10Z").unwrap().unwrap();
        assert!(told.contains("\"decision\":\"block\"") && told.contains(" wait` in the background"), "{told}");
        // A wait that looked a moment ago is running: nothing to say.
        store.set_meta(&format!("{}s1", crate::cli::WAIT_SEEN), "2030-01-01T00:00:10Z").unwrap();
        assert!(handle(&store, "stop", &input, &developer(), "2030-01-01T00:00:20Z").unwrap().is_none());
        // The wait died: it is mentioned once an hour, not at every stop.
        assert!(handle(&store, "stop", &input, &developer(), "2030-01-01T00:01:00Z").unwrap().is_none());
        assert!(handle(&store, "stop", &input, &developer(), "2030-01-01T01:30:00Z").unwrap().is_some());
    }

    #[test]
    fn one_copy_of_a_hook_answers_and_the_monitor_stays_the_monitor() {
        let store = sample_store();
        let input = json!({ "session_id": "m1", "cwd": "/work", "source": "startup" });
        // The monitor's own copy answers; the user-wide copy of the same event says nothing.
        assert!(handle(&store, "session-start", &input, &monitor(), "2030-01-01T00:00:00Z").unwrap().unwrap().contains("monitor"));
        assert!(handle(&store, "session-start", &input, &developer(), "2030-01-01T00:00:01Z").unwrap().is_none());
        // With no copy of its own, the user-wide hook answers the monitor as the monitor.
        let later = json!({ "session_id": "m1", "cwd": "/work", "stop_hook_active": false });
        let told = handle(&store, "stop", &later, &developer(), "2030-01-01T00:01:00Z").unwrap().unwrap();
        assert!(told.contains("wait --as monitor"), "{told}");
        store.register_session("m1", "developer", "/work", "", "t").unwrap();
        assert_eq!(store.session("m1").unwrap().unwrap().role, MONITOR);
    }

    #[test]
    fn the_monitor_may_not_edit_files_and_a_developer_may() {
        let store = sample_store();
        let input = json!({ "session_id": "m1", "tool_name": "Edit" });
        let denied = handle(&store, "pre-tool-use", &input, &monitor(), "t1").unwrap().unwrap();
        assert!(denied.contains("\"permissionDecision\":\"deny\"") && denied.contains("send_task"));
        assert!(handle(&store, "pre-tool-use", &input, &developer(), "t1").unwrap().is_none());
        let read = json!({ "session_id": "m1", "tool_name": "Read" });
        assert!(handle(&store, "pre-tool-use", &read, &monitor(), "t1").unwrap().is_none());
    }

    #[test]
    fn the_monitor_is_registered_by_role_and_a_session_end_is_recorded() {
        let store = sample_store();
        let input = json!({ "session_id": "m1", "cwd": "/work/desk" });
        assert!(handle(&store, "session-start", &input, &monitor(), "t1").unwrap().unwrap().contains("the middleman"));
        assert_eq!(store.session("m1").unwrap().unwrap().address(), MONITOR);
        handle(&store, "session-end", &input, &monitor(), "t2").unwrap();
        assert_eq!(store.session("m1").unwrap().unwrap().ended_at, "t2");
        assert!(handle(&store, "nope", &input, &monitor(), "t3").is_err());
    }
}
