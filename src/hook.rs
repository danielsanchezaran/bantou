//! What the desk does at Claude Code's hook events. `bantou hook <event>` reads the event's JSON
//! from standard input and prints what Claude Code should do with it.
//!
//! The hooks make the connection between sessions automatic: a session is registered when it
//! starts, owns the pull requests it opens, and is told at the end of a turn when a task waits.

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
}

impl Env {
    pub fn read() -> Self {
        Self {
            role: std::env::var("BANTOU_ROLE").unwrap_or_default(),
            socket: std::env::var("CLAUDE_CODE_MESSAGING_SOCKET").unwrap_or_default(),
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

/// What the monitor is, said once when its session starts.
pub const MONITOR_ROLE: &str = "You are the monitor of the user's bantou desk: a middleman. You show the user clearly what \
needs them and carry their words to the sessions that own the work. You never write code, never fix a pull request and never \
answer a reviewer yourself: 'fix it', 'reply', 'rebase' go to the owning session with send_task. Whatever needs the user goes \
into their inbox with add_item, not only into the chat. Keep `bantou wait` running in the background; when it returns, call \
get_changes. When the user says 'this' or 'it', call get_focus.";

/// The tools the monitor may not use: it relays work, it does not do it.
const EDIT_TOOLS: &[&str] = &["Edit", "Write", "NotebookEdit"];

/// The first pull request link in `text`.
pub fn pr_in(text: &str) -> Option<PrRef> {
    const HOST: &str = "https://github.com/";
    text.match_indices(HOST).find_map(|(start, _)| {
        let mut parts = text[start + HOST.len()..].splitn(4, '/');
        let (owner, name, pull, rest) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if pull != "pull" || owner.is_empty() || name.is_empty() {
            return None;
        }
        Some(PrRef { repo: format!("{owner}/{name}"), number: number.parse().ok()? })
    })
}

fn register(store: &Store, input: &Value, env: &Env, now: &str) -> Result<SessionRow> {
    let id = input["session_id"].as_str().unwrap_or_default();
    store.register_session(id, env.role(), input["cwd"].as_str().unwrap_or_default(), &env.socket, now)
}

/// One line that tells a session what waits for it, or nothing.
fn waiting_line(store: &Store, session: &SessionRow) -> Result<Option<String>> {
    if session.role == MONITOR {
        return Ok(store.monitor_has_news()?.then(|| "bantou: changes wait for you: call get_changes.".to_string()));
    }
    let unread = store.unread_count(session.address())?;
    Ok((unread > 0).then(|| format!("bantou: {unread} task message(s) wait for you: run `bantou task list`.")))
}

/// Handles one hook event and returns what to print, if anything.
pub fn handle(store: &Store, event: &str, input: &Value, env: &Env, now: &str) -> Result<Option<String>> {
    match event {
        "session-start" => {
            let session = register(store, input, env, now)?;
            // Printed text becomes context, so a developer session with nothing waiting gets none.
            let waiting = waiting_line(store, &session)?;
            if session.role != MONITOR {
                return Ok(waiting);
            }
            Ok(Some(format!("{MONITOR_ROLE}\n{}", waiting.unwrap_or_default()).trim_end().to_string()))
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
            Ok(waiting_line(store, &session)?.map(|reason| json!({ "decision": "block", "reason": reason }).to_string()))
        }
        "pre-tool-use" => {
            let tool = input["tool_name"].as_str().unwrap_or_default();
            if env.role != MONITOR || !EDIT_TOOLS.contains(&tool) {
                return Ok(None);
            }
            let reason = "You are the monitor: you do not write or change files. Send the work to the session that owns the \
                          pull request with send_task, or ask the user in the inbox when no session owns it.";
            Ok(Some(
                json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason } })
                    .to_string(),
            ))
        }
        "post-tool-use" => {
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
                 you as tasks. Keep `bantou wait` running in the background; when it returns, run `bantou task list`. \
                 Tell the monitor what it must know about this pull request with `bantou note {pr} \"<text>\"`."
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
        Env { role: MONITOR.to_string(), socket: String::new() }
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
        assert!(handle(&store, "session-start", &input, &monitor(), "t1").unwrap().unwrap().contains("a middleman"));
        assert_eq!(store.session("m1").unwrap().unwrap().address(), MONITOR);
        handle(&store, "session-end", &input, &monitor(), "t2").unwrap();
        assert_eq!(store.session("m1").unwrap().unwrap().ended_at, "t2");
        assert!(handle(&store, "nope", &input, &monitor(), "t3").is_err());
    }
}
