//! "Resume it": what the desk does when the user answers a `blocked` item about a session that is gone.
//!
//! The desk starts the session itself in a new window of the tmux session, hands over the unread tasks
//! (the session is started with a first message that tells it to read them), waits until the session
//! shows life, and writes the outcome on the item. It never answers a trust or permission prompt: when
//! the screen shows one it stops, says so on the item with what the screen shows, and offers a fresh
//! session in a folder the user trusts that takes over the pull requests and tasks.

use anyhow::{bail, Context, Result};
use std::time::{Duration, Instant};

use crate::config::Config;
use crate::sessions::{SessionRow, DESK, RESUME_PREFIX};
use crate::store::{NewItem, Store};

/// The action of the item that offers a fresh session in a trusted folder.
pub const FRESH_PREFIX: &str = "fresh:";

/// The terminal the sessions run in. Tmux in production; a fake in unit tests.
pub trait Terminal {
    /// Starts `command` in `folder` in a new window; returns the id of its pane.
    fn start(&self, window: &str, folder: &str, command: &[String]) -> Result<String>;
    /// What the pane shows now.
    fn screen(&self, pane: &str) -> Result<String>;
    /// Whether the pane is still there with its process running.
    fn running(&self, pane: &str) -> bool;
}

/// A window of a tmux session.
pub struct Tmux {
    pub session: String,
}

fn quoted(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}

impl Tmux {
    fn run(&self, args: &[&str]) -> Result<String> {
        let output = std::process::Command::new("tmux").args(args).output().context("could not run `tmux`; is it installed?")?;
        if !output.status.success() {
            bail!("`tmux {}` failed: {}", args.first().unwrap_or(&""), String::from_utf8_lossy(&output.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

impl Terminal for Tmux {
    fn start(&self, window: &str, folder: &str, command: &[String]) -> Result<String> {
        self.run(&["has-session", "-t", &self.session])
            .with_context(|| format!("there is no tmux session `{}`; run `bantou up`", self.session))?;
        let line = command.iter().map(|word| quoted(word)).collect::<Vec<_>>().join(" ");
        let target = format!("{}:", self.session);
        let pane = self.run(&["new-window", "-d", "-P", "-F", "#{pane_id}", "-t", &target, "-n", window, "-c", folder, &line])?;
        let pane = pane.trim().to_string();
        // A session that ends at once stays on screen, so its message can be read.
        let _ = self.run(&["set-option", "-p", "-t", &pane, "remain-on-exit", "on"]);
        Ok(pane)
    }

    fn screen(&self, pane: &str) -> Result<String> {
        self.run(&["capture-pane", "-p", "-t", pane])
    }

    fn running(&self, pane: &str) -> bool {
        self.run(&["list-panes", "-a", "-F", "#{pane_id} #{pane_dead}"])
            .is_ok_and(|listing| listing.lines().any(|line| line.trim() == format!("{pane} 0")))
    }
}

/// What came of one answered item.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The session shows life; `unread` tasks of it are still unread.
    Running { window: String, unread: i64 },
    /// The screen shows a prompt the desk does not answer.
    Prompt { window: String, screen: String },
    /// It did not start, or showed no life in time.
    Failed(String),
    /// The user did not want it.
    Declined,
}

/// Whether the user's words say yes to starting the session.
pub fn says_yes(answer: &str) -> bool {
    let answer = answer.trim().to_lowercase();
    let no = ["no", "leave", "drop", "skip", "don't", "dont", "cancel", "hold"];
    if no.iter().any(|word| answer == *word || answer.starts_with(&format!("{word} "))) {
        return false;
    }
    ["resume", "fresh", "yes", "start", "go", "ok", "do it", "please", "new"].iter().any(|word| answer.contains(word))
}

/// Whether the user asked for the fresh session rather than the resume.
fn wants_fresh(answer: &str) -> bool {
    let answer = answer.to_lowercase();
    answer.contains("fresh") || answer.contains("new session") || answer.contains("instead")
}

/// The first line of the screen that is a prompt only the user may answer: a trust question, or a
/// permission or confirmation question.
pub fn prompt_on(screen: &str) -> Option<String> {
    const MARKS: &[&str] = &[
        "do you trust",
        "trust this folder",
        "trust the files",
        "yes, i trust",
        "do you want to proceed",
        "do you want to allow",
        "press enter to continue",
        "(y/n)",
        "[y/n]",
        "bypass permissions mode",
    ];
    screen.lines().find(|line| MARKS.iter().any(|mark| line.to_lowercase().contains(mark))).map(|line| line.trim().to_string())
}

/// The last `count` lines of the screen that hold something.
fn last_lines(screen: &str, count: usize) -> String {
    let lines: Vec<&str> = screen.lines().map(str::trim_end).filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

/// The program as a path: a bare name is looked for in the PATH of this process, which may hold folders
/// (such as `~/.local/bin`) that the tmux server's own PATH lacks.
fn resolve(program: &str) -> String {
    if program.contains('/') {
        return program.to_string();
    }
    let found = std::env::var_os("PATH")
        .and_then(|paths| std::env::split_paths(&paths).map(|folder| folder.join(program)).find(|path| path.is_file()));
    found.map_or_else(|| program.to_string(), |path| path.to_string_lossy().to_string())
}

/// The command of a window: Claude Code by its full path, with the PATH of this process, so a window
/// started in a tmux server with a short PATH finds `claude`, `bantou` and the tools they run.
fn launch(config: &Config, args: Vec<String>) -> Vec<String> {
    let mut command = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        command.extend(["env".to_string(), format!("PATH={}", path.to_string_lossy())]);
    }
    command.push(resolve(&config.resume.claude));
    command.extend(args);
    command
}

fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

fn first_message_resume(unread_tasks: &str) -> String {
    format!(
        "The Bantou desk resumed you because tasks for you were unread ({unread_tasks}). Run `bantou task list` to read them, work on them, and answer with `bantou task reply`."
    )
}

fn first_message_fresh(old: &SessionRow, unread_tasks: &str) -> String {
    format!(
        "You take over from the session {} of the Bantou desk, which is gone (tasks {unread_tasks}). Run `bantou takeover {}` first: it makes you the owner of its pull requests and moves its unread tasks to you. Then run `bantou task list`, read them, work on them and answer with `bantou task reply`.",
        old.name, old.id
    )
}

fn now_string() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Waits for `check` to say something, looking at the screen every half second up to `patience`.
/// Returns the first outcome that is a stop; `None` when the time ran out.
fn watch(
    term: &dyn Terminal,
    pane: &str,
    window: &str,
    patience: Duration,
    mut check: impl FnMut() -> Result<Option<Outcome>>,
) -> Result<Option<Outcome>> {
    let started = Instant::now();
    loop {
        if let Ok(screen) = term.screen(pane) {
            if prompt_on(&screen).is_some() {
                return Ok(Some(Outcome::Prompt { window: window.to_string(), screen: last_lines(&screen, 14) }));
            }
        }
        if let Some(outcome) = check()? {
            return Ok(Some(outcome));
        }
        if !term.running(pane) {
            let screen = term.screen(pane).map(|screen| last_lines(&screen, 8)).unwrap_or_default();
            return Ok(Some(Outcome::Failed(format!("the process ended before it showed life; its window said:\n{screen}"))));
        }
        if started.elapsed() >= patience {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

fn resume_session(
    store: &Store,
    config: &Config,
    term: &dyn Terminal,
    session: &SessionRow,
    tasks: &str,
    patience: Duration,
) -> Result<Outcome> {
    let began = now_string();
    let window = format!("resume-{}", short(&session.id));
    let command = launch(config, vec!["--resume".to_string(), session.id.clone(), first_message_resume(tasks)]);
    let pane = match term.start(&window, &session.cwd, &command) {
        Ok(pane) => pane,
        Err(error) => return Ok(Outcome::Failed(format!("{error:#}"))),
    };
    let found = watch(term, &pane, &window, patience, || {
        let Some(row) = store.session(&session.id)? else { return Ok(None) };
        let alive = row.ended_at.is_empty() && row.last_seen.as_str() >= began.as_str();
        if !alive {
            return Ok(None);
        }
        // It shows life; the tasks are handed over once it has read them.
        let unread = store.unread_count(&session.id)?;
        Ok((unread == 0).then_some(Outcome::Running { window: window.clone(), unread }))
    })?;
    if let Some(outcome) = found {
        return Ok(outcome);
    }
    let alive = store.session(&session.id)?.is_some_and(|row| row.ended_at.is_empty() && row.last_seen.as_str() >= began.as_str());
    if alive {
        return Ok(Outcome::Running { window, unread: store.unread_count(&session.id)? });
    }
    let screen = term.screen(&pane).map(|screen| last_lines(&screen, 8)).unwrap_or_default();
    Ok(Outcome::Failed(format!("no sign of life from it in {} seconds; its window said:\n{screen}", patience.as_secs())))
}

fn start_fresh(store: &Store, config: &Config, term: &dyn Terminal, old: &SessionRow, tasks: &str, patience: Duration) -> Result<Outcome> {
    let folder = config.resume.fresh_folder.trim();
    if folder.is_empty() {
        return Ok(Outcome::Failed(
            "no folder is set for a fresh session: put a folder Claude Code already trusts in `[resume] fresh_folder` of the config"
                .to_string(),
        ));
    }
    let began = now_string();
    let window = format!("takeover-{}", short(&old.id));
    let command = launch(config, vec![first_message_fresh(old, tasks)]);
    let pane = match term.start(&window, folder, &command) {
        Ok(pane) => pane,
        Err(error) => return Ok(Outcome::Failed(format!("{error:#}"))),
    };
    let found = watch(term, &pane, &window, patience, || {
        // The takeover is done when the old session owns nothing and has nothing unread.
        let new_here = store
            .sessions()?
            .into_iter()
            .any(|row| row.id != old.id && row.cwd == folder && row.ended_at.is_empty() && row.last_seen.as_str() >= began.as_str());
        let handed = store.owned_by(&old.id)?.is_empty() && store.unread_count(&old.id)? == 0;
        Ok((new_here && handed).then_some(Outcome::Running { window: window.clone(), unread: 0 }))
    })?;
    if let Some(outcome) = found {
        return Ok(outcome);
    }
    let screen = term.screen(&pane).map(|screen| last_lines(&screen, 8)).unwrap_or_default();
    Ok(Outcome::Failed(format!("the fresh session did not take over in {} seconds; its window said:\n{screen}", patience.as_secs())))
}

fn describe(outcome: &Outcome, fresh: bool) -> String {
    let what = if fresh { "fresh session" } else { "session" };
    match outcome {
        Outcome::Running { window, unread: 0 } => format!("The {what} is running in tmux window `{window}` and has read its tasks."),
        Outcome::Running { window, unread } => format!("The {what} is running in tmux window `{window}`; {unread} of its tasks are still unread."),
        Outcome::Prompt { window, screen } => format!(
            "Stopped: the {what} sits at a prompt the desk does not answer (tmux window `{window}`; attach and answer it yourself if you trust it).\nThe window shows:\n{screen}"
        ),
        Outcome::Failed(reason) => format!("Did not work: {reason}"),
        Outcome::Declined => "Left as it is: nothing was started.".to_string(),
    }
}

/// Acts on every answered item that asks to bring a session back, once each. Returns how many.
pub fn handle_answered(store: &Store, config: &Config, term: &dyn Terminal, now: &str, patience: Duration) -> Result<usize> {
    let mut handled = 0;
    for item in store.items(Some("answered"))? {
        if item.created_by != DESK {
            continue;
        }
        let (fresh_item, rest) = match (item.action.strip_prefix(RESUME_PREFIX), item.action.strip_prefix(FRESH_PREFIX)) {
            (Some(rest), _) => (false, rest),
            (_, Some(rest)) => (true, rest),
            _ => continue,
        };
        let (id, tasks) = rest.split_once(':').unwrap_or((rest, ""));
        let fresh = fresh_item || wants_fresh(&item.answer);
        let outcome = if !says_yes(&item.answer) {
            Outcome::Declined
        } else {
            match store.session(id)? {
                None => Outcome::Failed(format!("the desk has no session {id}")),
                Some(session) if fresh => start_fresh(store, config, term, &session, tasks, patience)?,
                Some(session) => resume_session(store, config, term, &session, tasks, patience)?,
            }
        };
        let body = format!("{}\n\nAnswered: {}\n{} ({now})", item.body, item.answer, describe(&outcome, fresh));
        // A failure to start is not the end: the item stays open with what went wrong, so the user can
        // answer again (after fixing the config, say) or choose the fresh session. A prompt is reported
        // and closed, since the same resume would meet it again; a fresh session is offered instead.
        if let Outcome::Failed(_) = outcome {
            store.reopen_item(item.id, &body)?;
            handled += 1;
            continue;
        }
        if matches!(outcome, Outcome::Prompt { .. }) && !fresh && !store.has_item_with_action(&format!("{FRESH_PREFIX}{rest}"))? {
            let folder = config.resume.fresh_folder.trim();
            let how = if folder.is_empty() {
                "No folder is set for it yet: put one that Claude Code already trusts in `[resume] fresh_folder` of the config first."
                    .to_string()
            } else {
                format!("It starts in `{folder}`.")
            };
            store.add_item(
                &NewItem {
                    kind: "blocked".into(),
                    title: format!("Resume of {} stopped at a prompt; start a fresh session that takes over?", store.session(id)?.map_or_else(|| short(id), |row| row.name)),
                    body: format!(
                        "{}\n\nA fresh session in a folder you trust can take over the pull requests and tasks of the old one (it runs `bantou takeover`). {how}",
                        describe(&outcome, false)
                    ),
                    options: vec!["start a fresh session".into(), "leave it".into()],
                    refs: item.refs.clone(),
                    action: format!("{FRESH_PREFIX}{rest}"),
                    created_by: DESK.into(),
                    ..Default::default()
                },
                now,
            )?;
        }
        store.finish_item(item.id, &body, now)?;
        handled += 1;
    }
    Ok(handled)
}

/// How long to wait for a session to show life.
pub fn patience(config: &Config) -> Duration {
    Duration::from_secs(config.resume.wait_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn the_users_words_decide_whether_to_start_and_which() {
        assert!(says_yes("resume it") && says_yes("Yes") && says_yes("start a fresh session instead"));
        assert!(!says_yes("leave it") && !says_yes("no") && !says_yes("drop it") && !says_yes("hold"));
        assert!(wants_fresh("start a fresh session instead") && !wants_fresh("resume it"));
    }

    #[test]
    fn trust_and_permission_prompts_are_recognised_and_a_normal_screen_is_not() {
        assert!(prompt_on("Do you trust the files in this folder?\n 1. Yes, proceed").is_some());
        assert!(prompt_on("  Do you want to proceed?").is_some());
        assert!(prompt_on("> Run `bantou task list`\n● Reading tasks").is_none());
    }

    /// A started window: its name, folder and command.
    type Start = (String, String, Vec<String>);
    type OnStart = Box<dyn Fn(&[String])>;

    /// A terminal that shows a given screen and lets a test run something when a pane starts.
    struct Fake {
        screen: String,
        starts: RefCell<Vec<Start>>,
        on_start: OnStart,
        alive: bool,
    }

    impl Terminal for Fake {
        fn start(&self, window: &str, folder: &str, command: &[String]) -> Result<String> {
            self.starts.borrow_mut().push((window.to_string(), folder.to_string(), command.to_vec()));
            (self.on_start)(command);
            Ok("%1".to_string())
        }
        fn screen(&self, _: &str) -> Result<String> {
            Ok(self.screen.clone())
        }
        fn running(&self, _: &str) -> bool {
            self.alive
        }
    }

    fn fake(screen: &str, alive: bool, on_start: impl Fn(&[String]) + 'static) -> Fake {
        Fake { screen: screen.to_string(), starts: RefCell::new(Vec::new()), on_start: Box::new(on_start), alive }
    }

    fn store_with_dead_session() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("t.db")).unwrap();
        store.add_pr(&"acme/widgets#1".parse().unwrap(), "t0").unwrap();
        store.register_session("dev", "developer", "/home/user", "", "2020-01-01T00:00:00Z").unwrap();
        store.set_owner(&"acme/widgets#1".parse().unwrap(), "dev").unwrap();
        store.add_task("fix", "acme/widgets#1", "monitor", "dev", "Fix it.", "t1").unwrap();
        store.flag_dead_sessions(&|_| false, "t2").unwrap();
        (dir, store)
    }

    fn answer(store: &Store, text: &str) -> i64 {
        let item = store.items(Some("open")).unwrap().remove(0);
        store.answer_item(item.id, text, "inbox", "t3").unwrap();
        item.id
    }

    #[test]
    fn resume_it_starts_the_session_hands_over_the_tasks_and_reports_it_running() {
        let (dir, store) = store_with_dead_session();
        let id = answer(&store, "resume it");
        let terminal = {
            // Starting the pane makes the session show life and read its tasks, as the real one would.
            let db = dir.path().join("t.db");
            fake("● Reading tasks", true, move |_| {
                let other = Store::open(&db).unwrap();
                other.register_session("dev", "developer", "/home/user", "", &now_string()).unwrap();
                let mut other = other;
                other.take_messages("dev", &now_string()).unwrap();
            })
        };
        let config = Config::default();
        assert_eq!(handle_answered(&store, &config, &terminal, "t4", Duration::from_secs(5)).unwrap(), 1);
        let item = store.item(id).unwrap().unwrap();
        assert_eq!(item.status, "done");
        assert!(item.body.contains("is running in tmux window `resume-dev`") && item.body.contains("has read its tasks"), "{}", item.body);
        let starts = terminal.starts.borrow();
        assert_eq!(starts[0].1, "/home/user");
        let command = &starts[0].2;
        assert!(command.iter().any(|word| word == "--resume") && command[command.len() - 2] == "dev", "{command:?}");
        assert!(command.last().unwrap().contains("bantou task list"));
        // Nothing else was offered, and a second pass does nothing.
        assert!(store.items(Some("open")).unwrap().is_empty());
        assert_eq!(handle_answered(&store, &config, &terminal, "t5", Duration::from_secs(1)).unwrap(), 0);
    }

    #[test]
    fn a_trust_prompt_is_reported_never_answered_and_a_fresh_session_is_offered() {
        let (_dir, store) = store_with_dead_session();
        let id = answer(&store, "resume it");
        let terminal = fake("Do you trust the files in this folder?\n❯ 1. Yes, proceed\n  2. No, exit", true, |_| {});
        let config =
            Config { resume: crate::config::Resume { fresh_folder: "/work/trusted".into(), ..Default::default() }, ..Config::default() };
        handle_answered(&store, &config, &terminal, "t4", Duration::from_secs(5)).unwrap();
        let body = store.item(id).unwrap().unwrap().body;
        assert!(body.contains("sits at a prompt the desk does not answer") && body.contains("Do you trust the files"), "{body}");
        // The desk only started the window; it typed nothing into it.
        assert_eq!(terminal.starts.borrow().len(), 1);
        let offered = store.items(Some("open")).unwrap();
        assert_eq!(offered.len(), 1);
        assert!(offered[0].action.starts_with(FRESH_PREFIX) && offered[0].body.contains("/work/trusted"), "{:?}", offered[0]);
        assert_eq!(offered[0].options, ["start a fresh session", "leave it"]);
        assert_eq!(offered[0].refs, ["acme/widgets#1"]);
    }

    #[test]
    fn the_fresh_session_takes_over_the_pull_requests_and_tasks() {
        let (dir, store) = store_with_dead_session();
        answer(&store, "resume it");
        let first = fake("Do you trust this folder?", true, |_| {});
        let config =
            Config { resume: crate::config::Resume { fresh_folder: "/work/trusted".into(), ..Default::default() }, ..Config::default() };
        handle_answered(&store, &config, &first, "t4", Duration::from_secs(5)).unwrap();
        let offered = store.items(Some("open")).unwrap().remove(0);
        store.answer_item(offered.id, "start a fresh session", "inbox", "t5").unwrap();
        let db = dir.path().join("t.db");
        let second = fake("● ready", true, move |_| {
            // The new session registers in the trusted folder and runs `bantou takeover`.
            let other = Store::open(&db).unwrap();
            other.register_session("new", "developer", "/work/trusted", "", &now_string()).unwrap();
            other.take_over("dev", "new").unwrap();
        });
        handle_answered(&store, &config, &second, "t6", Duration::from_secs(5)).unwrap();
        let starts = second.starts.borrow();
        assert_eq!(starts[0].1, "/work/trusted");
        assert!(starts[0].2.last().unwrap().contains("bantou takeover dev"), "{:?}", starts[0].2);
        let body = store.item(offered.id).unwrap().unwrap().body;
        assert!(body.contains("fresh session is running in tmux window `takeover-dev`"), "{body}");
        assert_eq!(store.owned_by("new").unwrap(), ["acme/widgets#1"]);
        assert_eq!(store.unread_count("new").unwrap(), 1);
        assert_eq!(store.unread_count("dev").unwrap(), 0);
    }

    #[test]
    fn without_a_trusted_folder_the_fallback_says_what_to_set() {
        let (_dir, store) = store_with_dead_session();
        answer(&store, "resume it");
        let first = fake("Do you trust this folder?", true, |_| {});
        let config = Config::default();
        handle_answered(&store, &config, &first, "t4", Duration::from_secs(5)).unwrap();
        let offered = store.items(Some("open")).unwrap().remove(0);
        assert!(offered.body.contains("[resume] fresh_folder"), "{}", offered.body);
        store.answer_item(offered.id, "start a fresh session", "inbox", "t5").unwrap();
        let second = fake("", true, |_| {});
        handle_answered(&store, &config, &second, "t6", Duration::from_secs(5)).unwrap();
        assert!(second.starts.borrow().is_empty());
        assert!(store.item(offered.id).unwrap().unwrap().body.contains("no folder is set"));
    }

    #[test]
    fn a_process_that_ends_at_once_is_reported_with_its_last_words_and_leave_it_starts_nothing() {
        let (_dir, store) = store_with_dead_session();
        let id = answer(&store, "resume it");
        let gone = fake("error: no conversation found with session ID dev", false, |_| {});
        handle_answered(&store, &Config::default(), &gone, "t4", Duration::from_secs(5)).unwrap();
        assert!(store.item(id).unwrap().unwrap().body.contains("no conversation found"));
        let (_dir, store) = store_with_dead_session();
        let id = answer(&store, "leave it");
        let never = fake("", true, |_| {});
        handle_answered(&store, &Config::default(), &never, "t4", Duration::from_secs(5)).unwrap();
        assert!(never.starts.borrow().is_empty());
        assert!(store.item(id).unwrap().unwrap().body.contains("nothing was started"));
    }

    #[test]
    fn a_failure_leaves_the_item_open_so_the_answer_can_be_given_again_after_the_config_is_fixed() {
        let (_dir, store) = store_with_dead_session();
        answer(&store, "resume it");
        let first = fake("Do you trust this folder?", true, |_| {});
        handle_answered(&store, &Config::default(), &first, "t4", Duration::from_secs(5)).unwrap();
        let offered = store.items(Some("open")).unwrap().remove(0);
        store.answer_item(offered.id, "start a fresh session", "inbox", "t5").unwrap();
        // No folder is set: the item says so and stays open, with no answer on it.
        let second = fake("", true, |_| {});
        handle_answered(&store, &Config::default(), &second, "t6", Duration::from_secs(5)).unwrap();
        let open = store.item(offered.id).unwrap().unwrap();
        assert_eq!((open.status.as_str(), open.answer.as_str()), ("open", ""));
        assert!(open.body.contains("no folder is set"), "{}", open.body);
        // The folder is added; the same item is answered again and now works.
        let config =
            Config { resume: crate::config::Resume { fresh_folder: "/work/trusted".into(), ..Default::default() }, ..Config::default() };
        store.answer_item(offered.id, "start a fresh session", "inbox", "t7").unwrap();
        let third = fake("● ready", true, |_| {});
        handle_answered(&store, &config, &third, "t8", Duration::from_millis(600)).unwrap();
        assert_eq!(third.starts.borrow().len(), 1);
    }

    #[test]
    fn windows_start_claude_by_its_full_path_with_the_path_of_the_desk() {
        // The tmux server may have a shorter PATH than the poller: the command carries its own.
        let config = Config { resume: crate::config::Resume { claude: "sh".into(), ..Default::default() }, ..Config::default() };
        let command = launch(&config, vec!["--resume".into(), "x".into()]);
        assert_eq!(command[0], "env");
        assert!(command[1].starts_with("PATH=") && command[1].contains(&std::env::var("PATH").unwrap()));
        assert!(command[2].starts_with('/') && command[2].ends_with("/sh"), "{command:?}");
        assert_eq!(&command[3..], ["--resume", "x"]);
        assert_eq!(launch(&Config::default(), vec![]).last().map(String::as_str).map(|p| p.ends_with("claude")), Some(true));
    }
}
