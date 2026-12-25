//! The commands a developer session runs in its shell. They print short plain text: a session that
//! only receives tasks needs no tool server, so no tool descriptions take room in its context.

use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::config::Config;
use crate::hook::Env;
use crate::model::PrRef;
use crate::poller::now;
use crate::sessions::{SessionRow, MONITOR};
use crate::store::Store;

/// Who runs the command: an address and a readable name.
pub struct Caller {
    pub address: String,
    pub name: String,
    /// The session id, when the caller is a session.
    pub session: Option<String>,
}

impl Caller {
    fn of(session: SessionRow) -> Self {
        Self { address: session.address().to_string(), name: session.name.clone(), session: Some(session.id) }
    }
}

/// The caller named by `--as`, or the Claude Code session whose shell runs the command.
pub fn caller(store: &Store, named: Option<&str>) -> Result<Caller> {
    if let Some(name) = named {
        if name == MONITOR {
            return Ok(Caller { address: MONITOR.to_string(), name: MONITOR.to_string(), session: None });
        }
        return Ok(Caller::of(store.session(name)?.with_context(|| format!("there is no session `{name}`; see `bantou sessions`"))?));
    }
    let id = std::env::var("CLAUDE_CODE_SESSION_ID")
        .context("this command runs inside a Claude Code session; outside of one, say who you are with `--as <session or monitor>`")?;
    let env = Env::read();
    let cwd = std::env::current_dir()?.to_string_lossy().to_string();
    let role = if env.role == MONITOR { MONITOR } else { "developer" };
    Ok(Caller::of(store.register_session(&id, role, &cwd, &env.socket, &now())?))
}

/// The store key, before the session's address, of the last time its `bantou wait` looked.
pub const WAIT_SEEN: &str = "wait_seen:";

/// Blocks until something waits for the caller, then prints it, taken from the desk as get_changes or
/// `task list` would, so the wake-up itself carries the news; `timeout` of zero waits without limit.
pub fn wait(store: &mut Store, config: &Config, caller: &Caller, timeout: u64) -> Result<()> {
    // Another process (the desk, the poller, the tool server) may hold the database for a moment: a
    // locked database is waited out instead of ending the wait with an error.
    let mut locked = 0;
    loop {
        match wait_once(store, config, caller, timeout) {
            Err(error) if locked < 30 && format!("{error:#}").contains("locked") => {
                locked += 1;
                std::thread::sleep(Duration::from_secs(1));
            }
            other => return other,
        }
    }
}

fn wait_once(store: &mut Store, config: &Config, caller: &Caller, timeout: u64) -> Result<()> {
    let started = Instant::now();
    loop {
        // The hooks read this to tell a session whose wait is not running to start one.
        store.set_meta(&format!("{WAIT_SEEN}{}", caller.address), &now())?;
        if caller.address == MONITOR {
            // Each wake-up is one turn of the model: a Slack read that is due rides along with changes,
            // so the two do not cost two turns. It is due at the configured interval, not before.
            // News on a PR with a linked thread reads Slack at once.
            // While resting, nothing wakes the monitor; what came in is delivered when the rest ends.
            if crate::rest::resting(store, &config.schedule, chrono::Utc::now())? {
                if timeout > 0 && started.elapsed().as_secs() >= timeout {
                    println!("bantou: nothing new");
                    return Ok(());
                }
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            // The clock: a post to send at its time, the start of the watch hours; each comes once, with
            // the changes when there are some, else alone.
            let clock = crate::wake::due(store, &config.schedule, chrono::Local::now())?;
            if let Some(clock) = &clock {
                if !store.monitor_has_news()? {
                    println!("{clock}");
                    return Ok(());
                }
            }
            // Slack is read by the monitor itself, so it is woken when a channel is due, inside the schedule only.
            let slack_due = |ahead: i64| -> Result<bool> {
                let at = chrono::Utc::now() + chrono::Duration::minutes(ahead);
                Ok(config.schedule.is_open(chrono::Local::now()) && store.slack_due(at, &config.slack, false)?.is_some())
            };
            if store.monitor_has_news()? {
                let clock = clock.map(|text| format!("{text}\n")).unwrap_or_default();
                let slack = if config.schedule.is_open(chrono::Local::now()) && store.news_on_linked_pr()? {
                    "\nThen call slack_due with force: a PR with a Slack thread moved."
                } else if slack_due(0)? {
                    "\nThen call slack_due."
                } else {
                    ""
                };
                let changes = crate::tools::call(store, config, MONITOR, "get_changes", &serde_json::json!({}))?;
                println!(
                    "{clock}bantou: these changes are taken from the desk already (get_changes again would be empty):\n{changes}{slack}"
                );
                return Ok(());
            }
            if slack_due(0)? {
                println!("bantou: Slack is due: call slack_due");
                return Ok(());
            }
        } else {
            if store.unread_count(&caller.address)? > 0 {
                print!("bantou: task messages for you (now marked read):\n{}", task_list(store, caller, false)?);
                println!("Afterwards start `bantou wait` in the background again.");
                return Ok(());
            }
        }
        if timeout > 0 && started.elapsed().as_secs() >= timeout {
            println!("bantou: nothing new");
            return Ok(());
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Prints the caller's unread messages by task and marks them read; with `all`, every open task and its thread.
pub fn task_list(store: &mut Store, caller: &Caller, all: bool) -> Result<String> {
    let unread = store.take_messages(&caller.address, &now())?;
    let mut out = String::new();
    // Tasks the reading itself closed (a notice) are still shown once, with their reason.
    let mut tasks = store.tasks_of(&caller.address)?;
    for message in &unread {
        if !tasks.iter().any(|task| task.id == message.task_id) {
            tasks.extend(store.task(message.task_id)?);
        }
    }
    tasks.sort_by_key(|task| task.id);
    for task in tasks {
        let messages =
            if all { store.messages(task.id)? } else { unread.iter().filter(|message| message.task_id == task.id).cloned().collect() };
        if messages.is_empty() {
            continue;
        }
        let about = if task.pr.is_empty() { String::new() } else { format!(" {}", task.pr) };
        out.push_str(&format!("#{} {}{}\n", task.id, task.kind, about));
        for message in messages {
            out.push_str(&format!("  {}: {}\n", store.address_name(&message.from)?, message.text));
        }
        if !task.closed_reason.is_empty() {
            out.push_str(&format!("  closed: {}\n", task.closed_reason));
        }
    }
    // A notice needs no answer; everything else is a thread.
    if out.is_empty() {
        return Ok("no task messages\n".to_string());
    }
    out.push_str("answer or ask back: bantou task reply <id> \"<text>\"   finished: add --done   long text: --file <path> or stdin\n");
    Ok(out)
}

/// The text of a reply: the argument, or `-` or (with no argument and no `--done`) stdin, or the file.
/// Text that is exactly an unexpanded `$(...)` is refused: the shell did not run it (single quotes).
pub fn reply_text(text: &str, file: Option<&std::path::Path>, done: bool, stdin: &mut dyn std::io::Read) -> Result<String> {
    let read = |source: &mut dyn std::io::Read| -> Result<String> {
        let mut buffer = String::new();
        source.read_to_string(&mut buffer).context("could not read the reply")?;
        Ok(buffer)
    };
    let text = match (file, text) {
        (Some(_), text) if !text.is_empty() => bail!("give the reply as text or as --file, not both"),
        (Some(path), _) => std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?,
        (None, "-") => read(stdin)?,
        (None, "") if !done && !std::io::IsTerminal::is_terminal(&std::io::stdin()) => read(stdin)?,
        (None, text) => text.to_string(),
    };
    let trimmed = text.trim();
    if trimmed.starts_with("$(") && trimmed.ends_with(')') && !trimmed[2..trimmed.len() - 1].contains('\n') {
        bail!("the reply is the unexpanded `{trimmed}`: the shell did not run it (single quotes?). Use --file <path>, or pipe the text to stdin");
    }
    Ok(text)
}

/// Adds the caller's message to a thread; `done` closes it.
pub fn task_reply(store: &Store, caller: &Caller, id: i64, text: &str, done: bool) -> Result<()> {
    let task = store.task(id)?.with_context(|| format!("there is no task {id}"))?;
    // A notice comes from the desk itself: there is nobody to answer, it can only be closed.
    let wanted = task.from != crate::sessions::DESK && !text.trim().is_empty();
    if wanted && !store.reply_task(id, &caller.address, text, &now())? {
        println!("task {id} is closed: your text was recorded in its thread, nothing was sent and it stays closed");
    }
    // The rule of the task's kind may have closed it with this reply already.
    if done && store.task(id)?.is_some_and(|task| task.status == "open") {
        store.close_task(id, "done", &now())?;
    }
    if let Some(task) = store.task(id)?.filter(|task| !task.closed_reason.is_empty()) {
        println!("task {id} closed: {}", task.closed_reason);
    }
    Ok(())
}

/// Starts a thread from the caller: to the named session, else to the monitor when the caller owns
/// the pull request, else to the pull request's owner.
pub fn task_new(store: &Store, caller: &Caller, pr: Option<&PrRef>, kind: &str, to: Option<&str>, text: &str) -> Result<i64> {
    let owner = match pr {
        Some(pr) => store.owner(pr)?,
        None => None,
    };
    let target = match to {
        Some(MONITOR) => MONITOR.to_string(),
        Some(name) => store.session(name)?.with_context(|| format!("there is no session `{name}`"))?.address().to_string(),
        None => match owner {
            Some(owner) if Some(&owner) != caller.session.as_ref() => owner,
            _ => MONITOR.to_string(),
        },
    };
    if target == caller.address {
        bail!("this would send the task to yourself; name the receiver with --to");
    }
    store.add_task(kind, &pr.map(ToString::to_string).unwrap_or_default(), &caller.address, &target, text, &now())
}

/// One line per session: name, state, what it owns and what waits for it.
pub fn sessions(store: &Store) -> Result<String> {
    let mut out = String::new();
    for session in store.sessions()? {
        let state = if session.running(&crate::sessions::process_alive) { "running" } else { "ended" };
        let owns = store.owned_by(&session.id)?.join(" ");
        let unread = store.unread_count(session.address())?;
        out.push_str(&format!("{:<28} {:<9} {:<7} unread {unread}  {owns}\n", session.name, session.role, state));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn named(store: &Store, name: &str) -> Caller {
        caller(store, Some(name)).unwrap()
    }

    #[test]
    fn a_reply_comes_from_text_a_file_or_stdin_and_an_unexpanded_substitution_is_refused() {
        let mut empty: &[u8] = b"";
        assert_eq!(reply_text("hi", None, false, &mut empty).unwrap(), "hi");
        assert_eq!(reply_text("-", None, false, &mut &b"from a pipe\nline 2"[..]).unwrap(), "from a pipe\nline 2");
        let path = std::env::temp_dir().join(format!("bantou-reply-{}.md", std::process::id()));
        std::fs::write(&path, "from a file\n").unwrap();
        assert_eq!(reply_text("", Some(&path), false, &mut empty).unwrap(), "from a file\n");
        assert!(reply_text("text", Some(&path), false, &mut empty).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(reply_text("", Some(&path), false, &mut empty).is_err());
        let refused = reply_text("$(cat file.md)", None, false, &mut empty).unwrap_err().to_string();
        assert!(refused.contains("unexpanded") && refused.contains("--file"), "{refused}");
        assert!(reply_text("-", None, false, &mut &b"$(cat x)\n"[..]).is_err());
        // Text that merely contains a substitution is the writer's own.
        assert!(reply_text("run $(cat x) now", None, false, &mut empty).is_ok());
    }

    #[test]
    fn a_reviewer_asks_the_author_and_reads_the_answer() {
        let mut store = sample_store();
        let pr = PrRef::parse("acme/widgets#1").unwrap();
        store.register_session("author-id", "developer", "/work/widgets", "", "t").unwrap();
        store.register_session("reviewer-id", "developer", "/work/review", "", "t").unwrap();
        store.set_owner(&pr, "author-id").unwrap();
        let (author, reviewer) = (named(&store, "widgets-auth"), named(&store, "review-revi"));
        // A question about a pull request goes to its owner; the owner's own question goes to the monitor.
        let id = task_new(&store, &reviewer, Some(&pr), "question", None, "Why is the cache keyed by path?").unwrap();
        let listed = task_list(&mut store, &author, false).unwrap();
        assert!(listed.contains(&format!("#{id} question acme/widgets#1")) && listed.contains("review-revi: Why is the cache"), "{listed}");
        assert_eq!(task_list(&mut store, &author, false).unwrap(), "no task messages\n");
        task_reply(&store, &author, id, "Two repos share file names.", false).unwrap();
        assert!(task_list(&mut store, &reviewer, false).unwrap().contains("widgets-auth: Two repos share file names."));
        task_reply(&store, &reviewer, id, "", true).unwrap();
        assert_eq!(store.task(id).unwrap().unwrap().status, "done");
        let to_monitor = task_new(&store, &author, Some(&pr), "question", None, "May I split this?").unwrap();
        assert_eq!(store.task(to_monitor).unwrap().unwrap().to, MONITOR);
        assert!(task_list(&mut store, &author, true).unwrap().contains("May I split this?"));
    }

    #[test]
    fn a_notice_is_closed_without_an_answer() {
        let mut store = sample_store();
        store.register_session("dev-id", "developer", "/work/widgets", "", "t").unwrap();
        let id = store.add_task("notice", "", crate::sessions::DESK, "dev-id", "acme/widgets#1 merged. You follow it.", "t").unwrap();
        let dev = named(&store, "widgets-dev-");
        assert!(task_list(&mut store, &dev, false).unwrap().contains("desk: acme/widgets#1 merged"));
        task_reply(&store, &dev, id, "noted", true).unwrap();
        assert_eq!(store.messages(id).unwrap().len(), 1);
        assert_eq!(store.task(id).unwrap().unwrap().status, "done");
        assert!(sessions(&store).unwrap().contains("widgets-dev-"));
    }
}
