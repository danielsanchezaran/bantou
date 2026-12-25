// The recorded GitHub response in the tests is one large `json!`.
#![recursion_limit = "256"]

mod chat;
mod cli;
mod config;
mod diff;
mod github;
mod hook;
mod layout;
mod marks;
mod mcp;
mod merge;
mod model;
mod monitor;
mod poller;
mod rest;
mod resume;
mod review;
mod reviewer;
mod reviewer_exec;
mod sessions;
mod setup;
mod slack;
mod status;
mod store;
mod tools;
mod tour;
mod tui;
mod view;
mod wake;
mod work;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use config::Config;
use model::PrRef;
use monitor::Agent;
use status::Light;
use store::Store;

#[derive(Parser)]
#[command(name = "bantou", version, about = "A terminal desk for monitoring pull requests with Claude Code or Codex")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Who runs the command, when it is not run by a Claude Code session: a session name or `monitor`
    #[arg(long = "as", global = true)]
    as_session: Option<String>,
    /// Claude Code only. Stop and record outgoing actions for `bantou tried`
    #[arg(long, global = true)]
    dry_run: bool,
}

#[derive(Subcommand)]
enum Command {
    /// Read the watched pull requests from GitHub and store what changed
    Poll {
        /// Poll once and exit, ignoring the schedule
        #[arg(long)]
        once: bool,
    },
    /// Search GitHub for pull requests to watch, as configured
    Discover,
    /// Print the guide to working with the desk (docs/workflow.md)
    Guide,
    /// Serve the desk's tools to the monitor session over standard input and output
    Mcp {
        /// How this session is named in what it writes
        #[arg(long, default_value = "monitor")]
        session: String,
    },
    /// Start the monitor, passing arguments after `--` to the selected program
    Monitor {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Open the desk, the monitor and the poller side by side in tmux
    Up {
        #[arg(long, value_enum, default_value = "claude")]
        agent: Agent,
        /// Create the tmux session without attaching to it
        #[arg(long)]
        detached: bool,
        /// Arguments for the selected monitor program
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Return when something waits for the calling session: run it in the background
    Wait {
        /// Give up after this many seconds; zero waits without limit
        #[arg(long, default_value_t = 0)]
        timeout: u64,
    },
    /// Answer the questions queued for a headless reviewer (started by the monitor's ask_reviewer)
    #[command(hide = true)]
    ReviewerRun { id: String },
    /// What a reviewer may run, for the reviewer only: a command in the head or base of its pull request
    #[command(hide = true)]
    ReviewerExec {
        /// `head` or `base`
        which: String,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// What a reviewer may do on the cluster, for the reviewer only: submit, status, log
    #[command(hide = true)]
    ReviewerJob {
        action: String,
        /// A script under the reviewer's folder (submit) or a job number
        target: String,
        /// Lines of the log to show
        #[arg(long, default_value_t = 80)]
        lines: u32,
    },
    /// Rest until a time (the monitor is asked nothing and posts nothing), end the rest, or show it
    Rest {
        /// 17:00, Mon 08:57, tomorrow 08:00 or an RFC 3339 time, in local time
        #[arg(long)]
        until: Option<String>,
        /// End the rest now
        #[arg(long)]
        off: bool,
    },
    /// Take over the pull requests and unread tasks of a session that is gone (what a fresh session does after "start a fresh session")
    Takeover {
        /// The session to take over from: its name or id (see `bantou sessions`)
        session: String,
    },
    /// Act now on the answered "resume it" items (the poller does this by itself every few seconds)
    Resume,
    /// Show what the calling session works on, also before there is a pull request
    Work {
        #[command(subcommand)]
        command: WorkCommand,
    },
    /// Read and answer the tasks of the calling session
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    /// Keep a short fact about a pull request (owner/name#number) or a group (group:<name>)
    Note { target: String, text: String },
    /// List the sessions the desk knows
    Sessions,
    /// Join the desk as a named agent session without Claude Code hooks (Codex or any other agent); afterwards run
    /// commands with `--as <name>` or with BANTOU_SESSION=<name> in the environment
    Join { name: String },
    /// The agent answers in the conversation of a pull request (owner/name#number) or group (group:<name>) on the desk
    Say { about: String, text: String },
    /// Handle a hook event read from standard input
    Hook {
        /// session-start, session-end, stop, pre-tool-use or post-tool-use
        event: String,
    },
    /// Print the hook settings that connect Claude Code sessions to the desk
    Hooks,
    /// Add those hooks to Claude Code's user settings, so every session is connected
    Install {
        /// The settings file to change, instead of Claude Code's user settings
        #[arg(long)]
        settings: Option<std::path::PathBuf>,
        /// Add the hooks for Codex agents to Codex's hooks file instead (Codex asks to trust them in `/hooks`)
        #[arg(long)]
        codex: bool,
    },
    /// Remove the desk's hooks from Claude Code's settings
    Uninstall {
        #[arg(long)]
        settings: Option<std::path::PathBuf>,
        /// Remove them from Codex's hooks file instead
        #[arg(long)]
        codex: bool,
    },
    /// Answer a few questions to write the config: schedule, merge rules, approvals, Slack
    Init,
    /// Watch or forget pull requests
    Pr {
        #[command(subcommand)]
        command: PrCommand,
    },
    /// Group pull requests
    Group {
        #[command(subcommand)]
        command: GroupCommand,
    },
    /// Say that one pull request must merge before another, is stacked on it, or pins it
    Edge {
        /// The pull request that comes first, as owner/name#number
        from: PrRef,
        /// merge_before, base_of (the second is stacked on the first) or pinned_by (the second pins a commit of the first)
        kind: String,
        /// The pull request that comes after
        to: PrRef,
        /// For pinned_by: the submodule and commit
        #[arg(long, default_value = "")]
        detail: String,
    },
    /// Open the desk (the default); with --chat, the monitor and the poller in the same window
    Desk {
        #[arg(long, value_enum, default_value = "claude", requires = "chat")]
        agent: Agent,
        /// Run the monitor in a pane of the desk, and the poller beside it
        #[arg(long)]
        chat: bool,
        /// Arguments for the selected monitor program
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, requires = "chat")]
        args: Vec<String>,
    },
    /// Print what the monitor tried to change during dry runs
    Tried,
    /// Call one of the monitor's desk tools from a shell; without a name, list them
    Tool {
        name: Option<String>,
        /// The tool's arguments as JSON
        #[arg(default_value = "{}")]
        args: String,
    },
    /// Print every pull request by group, with its state
    Status,
    /// Print recent events
    Events {
        /// Only events not seen yet
        #[arg(long)]
        unseen: bool,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
}

#[derive(Subcommand)]
enum PrCommand {
    /// Start watching pull requests
    Add {
        #[arg(required = true)]
        prs: Vec<PrRef>,
        /// Put them into this group, created if missing
        #[arg(long)]
        group: Option<String>,
    },
    /// Stop watching and forget pull requests
    Rm {
        #[arg(required = true)]
        prs: Vec<PrRef>,
    },
    /// Make the calling session the owner of pull requests: their tasks come to it
    Own {
        #[arg(required = true)]
        prs: Vec<PrRef>,
    },
    /// Have the calling session told when these pull requests merge, close or get new commits
    Follow {
        #[arg(required = true)]
        prs: Vec<PrRef>,
    },
}

#[derive(Subcommand)]
enum WorkCommand {
    /// Set or change what you work on; what is left out stays as it was
    Set {
        /// What you are working on, in a few words (needed the first time)
        title: Option<String>,
        #[arg(long)]
        branch: Option<String>,
        /// The board group it belongs to
        #[arg(long)]
        group: Option<String>,
        /// The pull request, once there is one (owner/name#number)
        #[arg(long)]
        pr: Option<String>,
        /// A job, `<id>` or `<id>:<state>`; again with the same id to change its state
        #[arg(long = "job")]
        jobs: Vec<String>,
        /// Forget a job by id
        #[arg(long = "drop-job")]
        drop_jobs: Vec<String>,
    },
    /// Take it off the board: you are done, or it became a pull request
    Done,
    /// Show the work of every session
    List,
}

#[derive(Subcommand)]
enum TaskCommand {
    /// Print the unread task messages and mark them read
    List {
        /// Print every open task with its whole thread
        #[arg(long)]
        all: bool,
    },
    /// Answer or ask back in a task thread
    Reply {
        id: i64,
        /// The reply; `-` reads it from stdin. Without text, a pipe on stdin or `--file` gives it
        #[arg(default_value = "")]
        text: String,
        /// Read the reply from this file (for long or multi-line text; shell quoting cannot spoil it)
        #[arg(long)]
        file: Option<std::path::PathBuf>,
        /// Close the task as done
        #[arg(long)]
        done: bool,
        /// Park the task until this pull request (owner/name#number) merges or closes; `none` unparks
        #[arg(long)]
        wait_for: Option<String>,
        /// Park the task until this time (RFC 3339); you are told when the wait is over
        #[arg(long)]
        wait_until: Option<String>,
    },
    /// Start a task: a question to the owner of a pull request, or to the monitor about your own
    New {
        text: String,
        #[arg(long)]
        pr: Option<PrRef>,
        /// fix, reply, review, question, rebase or other
        #[arg(long, default_value = "question")]
        kind: String,
        /// A session name, or `monitor`
        #[arg(long)]
        to: Option<String>,
    },
}

#[derive(Subcommand)]
enum GroupCommand {
    /// Create a group
    New {
        name: String,
        /// mine, review or depends
        #[arg(long, default_value = "mine")]
        kind: String,
    },
    /// Add watched pull requests to a group, in the order given
    Add {
        name: String,
        #[arg(required = true)]
        prs: Vec<PrRef>,
    },
}

impl std::str::FromStr for PrRef {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        PrRef::parse(text)
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    if cli.dry_run {
        // The monitor's hooks run as its children and read this.
        std::env::set_var("BANTOU_DRY_RUN", "1");
    }
    // Only Claude's per-launch hooks can intercept and record outgoing actions.
    if let Some(Command::Monitor { agent, .. } | Command::Up { agent, .. } | Command::Desk { agent, .. }) = &cli.command {
        anyhow::ensure!(
            !matches!(agent, Agent::Codex) || std::env::var_os("BANTOU_DRY_RUN").is_none(),
            "--dry-run requires Claude Code's write guards. The codex monitor was not started. Use `bantou desk` for the board alone."
        );
    }
    // Only `bantou up`, creating the desk for the first time, asks the setup questions (on a terminal).
    // A desk restarted in a running session, or started by itself, never does: it says it uses the defaults.
    if matches!(cli.command, None | Some(Command::Up { .. }) | Some(Command::Desk { .. })) {
        let terminal = std::io::IsTerminal::is_terminal(&std::io::stdin());
        let may_ask = matches!(cli.command, Some(Command::Up { .. })) && !tmux_session_exists();
        setup::first_run(&mut std::io::stdin().lock(), &mut std::io::stdout(), terminal, may_ask, &config::config_dir()?)?;
    }
    let config = Config::load()?;
    let mut store = Store::open(&config::store_path()?)?;
    // An agent without hooks says once who it is, in the environment, instead of on every command.
    let from_env = std::env::var("BANTOU_SESSION").ok().filter(|name| !name.is_empty());
    let named = cli.as_session.as_deref().or(from_env.as_deref());
    match cli.command.unwrap_or(Command::Desk { agent: Agent::Claude, chat: false, args: Vec::new() }) {
        Command::Poll { once: true } => {
            let report = poller::poll_once(&mut store, &config)?;
            println!("polled {}, {} new events", report.polled, report.new_events);
            for error in &report.errors {
                eprintln!("{error}");
            }
        }
        Command::Poll { once: false } => poller::run(&mut store, &config)?,
        Command::Guide => print!("{}", include_str!("../docs/workflow.md")),
        Command::Discover => println!("{} new pull requests", poller::discover(&store, &config)?),
        Command::Pr { command: PrCommand::Add { prs, group } } => {
            let now = poller::now();
            let group_id = group.map(|name| store.ensure_group(&name, "mine")).transpose()?;
            for pr in &prs {
                let id = store.add_pr(pr, &now)?;
                if let Some(group_id) = group_id {
                    store.add_to_group(group_id, id)?;
                }
                println!("watching {pr}");
            }
            // Read them at once, so they do not stand blank until the next poll.
            if let Err(error) = poller::read_now(&mut store, &config, &prs) {
                eprintln!("could not read them from GitHub yet: {error:#}");
            }
        }
        Command::Pr { command: PrCommand::Rm { prs } } => {
            for pr in &prs {
                if !store.remove_pr(pr)? {
                    eprintln!("{pr} was not watched");
                }
            }
        }
        Command::Group { command: GroupCommand::New { name, kind } } => {
            store.ensure_group(&name, &kind)?;
        }
        Command::Group { command: GroupCommand::Add { name, prs } } => {
            let group_id = store.ensure_group(&name, "mine")?;
            for pr in &prs {
                store.add_to_group(group_id, store.require_pr_id(pr)?)?;
            }
        }
        Command::Edge { from, kind, to, detail } => {
            store.add_edge(store.require_pr_id(&from)?, store.require_pr_id(&to)?, &kind, &detail)?;
        }
        Command::Pr { command: PrCommand::Own { prs } } => {
            let caller = cli::caller(&store, named)?;
            let session = caller.session.context("only a session can own a pull request")?;
            for pr in &prs {
                store.add_pr(pr, &poller::now())?;
                store.set_owner(pr, &session)?;
            }
        }
        Command::Pr { command: PrCommand::Follow { prs } } => {
            let caller = cli::caller(&store, named)?;
            let session = caller.session.context("only a session can follow a pull request")?;
            for pr in &prs {
                store.add_pr(pr, &poller::now())?;
                store.follow(pr, &session)?;
            }
        }
        Command::Mcp { session } => mcp::serve(&mut store, &config, &session)?,
        Command::Monitor { agent, args } => {
            use std::os::unix::process::CommandExt;
            let argv = agent.command(&args)?;
            let error = std::process::Command::new(&argv[0]).env("BANTOU_ROLE", sessions::MONITOR).args(&argv[1..]).exec();
            return Err(error).with_context(|| format!("could not start `{}`", argv[0]));
        }
        Command::Up { agent, detached, args } => {
            drop(store);
            up(agent, detached, &args)?;
        }
        Command::Wait { timeout } => {
            let caller = cli::caller(&store, named)?;
            cli::wait(&mut store, &config, &caller, timeout)?
        }
        Command::ReviewerRun { id } => {
            reviewer::run(&store, &config, &id)?;
        }
        Command::Takeover { session } => {
            let caller = cli::caller(&store, named)?;
            let new = caller.session.clone().context("only a session can take over from another")?;
            let old = store.session(&session)?.with_context(|| format!("there is no session `{session}`; see `bantou sessions`"))?;
            anyhow::ensure!(old.id != new, "that is this session");
            let moved = store.take_over(&old.id, &new)?;
            println!("you own {moved} pull request(s) of {} now; their open tasks are yours: run `bantou task list`", old.name);
        }
        Command::Resume => {
            let terminal = resume::Tmux { session: config.resume.tmux_session.clone() };
            let handled = resume::handle_answered(&store, &config, &terminal, &poller::now(), resume::patience(&config))?;
            println!("handled {handled} answered item(s)");
        }
        Command::Work { command } => {
            let caller = cli::caller(&store, named)?;
            let session = caller.session.clone().context("only a session can say what it works on")?;
            match command {
                WorkCommand::Set { title, branch, group, pr, jobs, drop_jobs } => {
                    let change = work::Change {
                        title,
                        branch,
                        group,
                        pr,
                        jobs: jobs.iter().map(|job| work::parse_job(job)).collect::<Result<_>>()?,
                        drop_jobs,
                    };
                    store.set_work(&session, &change, &poller::now())?;
                    println!("on the board as: {}", store.work_of(&session)?.map(|row| row.title).unwrap_or_default());
                }
                WorkCommand::Done => println!("{}", if store.clear_work(&session)? { "taken off the board" } else { "nothing was set" }),
                WorkCommand::List => {
                    for row in store.work_rows(chrono::Utc::now())? {
                        let jobs: Vec<String> = row.jobs.iter().map(|job| format!("{} {}", job.id, job.state).trim().to_string()).collect();
                        println!("{}: {} [{}] {} jobs: {}", row.name, row.title, row.group, row.branch, jobs.join(", "));
                    }
                }
            }
        }
        Command::ReviewerExec { which, command } => {
            std::process::exit(reviewer_exec::exec(&store, &config, &which, &command)?);
        }
        Command::ReviewerJob { action, target, lines } => {
            print!("{}", reviewer_exec::job(&store, &config, &action, &target, lines)?);
        }
        Command::Rest { until, off } => {
            let now = chrono::Utc::now();
            if off {
                rest::stop(&store)?;
            } else if let Some(until) = until {
                let until = rest::parse_until(&until, chrono::Local::now())?;
                anyhow::ensure!(until > now, "that time is already past");
                rest::start(&store, until)?;
            }
            println!("{}", rest::status(&store, &config.schedule, now)?.unwrap_or_else(|| "working".to_string()));
        }
        Command::Task { command: TaskCommand::List { all } } => {
            let caller = cli::caller(&store, named)?;
            print!("{}", cli::task_list(&mut store, &caller, all)?);
        }
        Command::Task { command: TaskCommand::Reply { id, text, file, done, wait_for, wait_until } } => {
            let parking = wait_for.is_some() || wait_until.is_some();
            let text = cli::reply_text(&text, file.as_deref(), done || parking, &mut std::io::stdin())?;
            // Parked first: a parked task is not closed by the rule of its kind when the reply arrives.
            if parking {
                store.park_task(id, wait_for.as_deref().unwrap_or_default(), wait_until.as_deref().unwrap_or_default(), &poller::now())?;
                println!("task {id} parked");
            }
            cli::task_reply(&store, &cli::caller(&store, named)?, id, &text, done)?;
        }
        Command::Task { command: TaskCommand::New { text, pr, kind, to } } => {
            let id = cli::task_new(&store, &cli::caller(&store, named)?, pr.as_ref(), &kind, to.as_deref(), &text)?;
            println!("task {id}");
        }
        Command::Note { target, text } => {
            let by = cli::caller(&store, named)?.name;
            if let Some(group) = target.strip_prefix("group:") {
                store.group_by_name(group)?.with_context(|| format!("there is no group `{group}`"))?;
            } else {
                store.require_pr_id(&PrRef::parse(&target)?)?;
            }
            store.add_note(&target, &text, &by, &poller::now())?;
        }
        Command::Sessions => print!("{}", cli::sessions(&store)?),
        Command::Join { name } => {
            let cwd = std::env::current_dir()?.to_string_lossy().to_string();
            let session = store.join_session(&name, &cwd, &poller::now())?;
            println!("joined as {}: run bantou with --as {} or BANTOU_SESSION={}", session.name, session.name, session.name);
        }
        Command::Say { about, text } => store.add_desk_msg(&about, "agent", &text, &poller::now())?,
        Command::Hook { event } => {
            let input: serde_json::Value = serde_json::from_reader(std::io::stdin().lock()).context("the hook input is not JSON")?;
            if let Some(output) = hook::handle(&store, &event, &input, &hook::Env::read(), &poller::now())? {
                println!("{output}");
            }
        }
        Command::Hooks => {
            println!("{}", serde_json::to_string_pretty(&setup::hook_settings(&std::env::current_exe()?.to_string_lossy(), false))?)
        }
        Command::Tool { name: None, .. } => {
            for tool in tools::tools() {
                println!("{}\n    {}\n    {}", tool.name, tool.description, tool.schema["properties"]);
            }
        }
        Command::Tool { name: Some(name), args } => {
            let args = serde_json::from_str(&args).context("the arguments are not valid JSON")?;
            println!("{}", tools::call(&mut store, &config, named.unwrap_or(sessions::MONITOR), &name, &args)?);
        }
        Command::Tried => {
            for (at, _, text) in store.notes(hook::DRY_RUN)? {
                println!("{at}  {text}");
            }
        }
        Command::Install { settings, codex } => {
            let exe = std::env::current_exe()?.to_string_lossy().to_string();
            let (default, hooks) = if codex {
                (setup::codex_hooks_path as fn() -> Result<std::path::PathBuf>, setup::codex_hook_settings(&exe))
            } else {
                (setup::settings_path as fn() -> Result<std::path::PathBuf>, setup::hook_settings(&exe, false))
            };
            let path = settings.map_or_else(default, Ok)?;
            setup::rewrite(&path, |before| setup::with_hooks(before, &hooks))?;
            println!("hooks added to {}; sessions started from now on are connected to the desk", path.display());
        }
        Command::Uninstall { settings, codex } => {
            let path = settings.map_or_else(if codex { setup::codex_hooks_path } else { setup::settings_path }, Ok)?;
            setup::rewrite(&path, |before| Ok(setup::without_hooks(before)))?;
            println!("hooks removed from {}", path.display());
        }
        Command::Init => {
            let path = config::config_dir()?.join("config.toml");
            let chosen = setup::interview(&mut std::io::stdin().lock(), &mut std::io::stdout(), config)?;
            std::fs::create_dir_all(config::config_dir()?)?;
            std::fs::write(&path, toml::to_string_pretty(&chosen)?).with_context(|| format!("could not write {}", path.display()))?;
            println!("\nwritten to {}", path.display());
        }
        Command::Desk { chat: false, .. } => tui::run(&store, None)?,
        Command::Desk { agent, chat: true, args } => {
            let argv = agent.command(&args)?;
            // One window holds everything: the poller runs beside the desk and stops with it.
            let mut poller = std::process::Command::new(std::env::current_exe()?)
                .arg("poll")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .context("could not start the poller")?;
            let result = tui::run(&store, Some(&argv));
            let _ = poller.kill();
            let _ = poller.wait();
            result?;
        }
        Command::Status => print_status(&store)?,
        Command::Events { unseen, limit } => {
            for event in store.events(unseen, limit)? {
                let mark = if event.seen_by_user { ' ' } else { '•' };
                println!("{mark} {} {} {} {} {}", event.at, event.pr, event.kind, event.actor, event.summary);
            }
        }
    }
    Ok(())
}

/// The tmux session `bantou up` creates.
const TMUX_SESSION: &str = "bantou";

fn tmux(args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("tmux").args(args).status().context("could not run `tmux`; is it installed?")?;
    anyhow::ensure!(status.success(), "`tmux {}` failed", args.join(" "));
    Ok(())
}

/// Wraps an argument in single quotes for the shell tmux runs a pane's command with.
fn quoted(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}

/// Whether the desk's tmux session is already running.
fn tmux_session_exists() -> bool {
    std::process::Command::new("tmux").args(["has-session", "-t", TMUX_SESSION]).output().is_ok_and(|output| output.status.success())
}

/// Builds the tmux session, or repairs a running one: the desk on the left, the monitor on the right, the poller in the window `poll`.
fn up(agent: Agent, detached: bool, monitor_args: &[String]) -> Result<()> {
    let exe = quoted(&std::env::current_exe()?.to_string_lossy());
    let program = agent.program();
    let dry_run = std::env::var_os("BANTOU_DRY_RUN").is_some();
    let mode = format!("BANTOU_MONITOR={program}{}", if dry_run { "-dry-run" } else { "" });
    let dry_flag = if dry_run { " --dry-run" } else { "" };
    let monitor = std::iter::once(format!("{exe} monitor{dry_flag} --agent {program} --"))
        .chain(monitor_args.iter().map(|arg| quoted(arg)))
        .collect::<Vec<_>>()
        .join(" ");
    if tmux_session_exists() {
        // Reattaching never replaces a monitor. In particular, a trial must not attach to a live agent.
        // A session made before this was recorded has no mode: it is a Claude monitor, so a Claude run may repair it.
        let running = std::process::Command::new("tmux").args(["show-environment", "-t", TMUX_SESSION, "BANTOU_MONITOR"]).output()?;
        let actual = String::from_utf8_lossy(&running.stdout);
        let legacy = !running.status.success() && mode == "BANTOU_MONITOR=claude";
        anyhow::ensure!(
            legacy || (running.status.success() && actual.trim() == mode),
            "the running bantou session has a different or unknown monitor. Inspect it with `tmux attach -t bantou`."
        );
    } else {
        // A long-lived tmux server may have inherited another desk's paths.
        let db = format!("BANTOU_DB={}", std::path::absolute(config::store_path()?)?.display());
        let config = format!("BANTOU_CONFIG_DIR={}", std::path::absolute(config::config_dir()?)?.display());
        tmux(&["new-session", "-d", "-s", TMUX_SESSION, "-n", "desk", "-e", &mode, "-e", &db, "-e", &config, &exe])?;
        // The command carries the dry-run flag. Ignore a stale value from the server.
        tmux(&["set-environment", "-r", "-t", TMUX_SESSION, "BANTOU_DRY_RUN"])?;
    }
    // A fresh session has only the desk; a running one is repaired. Panes are moved, never killed.
    let listing = std::process::Command::new("tmux")
        .args(["list-panes", "-s", "-t", TMUX_SESSION, "-F", layout::LIST_FORMAT])
        .output()
        .context("could not run `tmux`; is it installed?")?;
    anyhow::ensure!(listing.status.success(), "`tmux list-panes` failed");
    let panes = layout::parse_panes(&String::from_utf8_lossy(&listing.stdout));
    for command in layout::plan(TMUX_SESSION, &panes, &exe, &monitor) {
        let args: Vec<&str> = command.iter().map(String::as_str).collect();
        tmux(&args)?;
    }
    if detached {
        println!("tmux attach -t {TMUX_SESSION}");
        return Ok(());
    }
    // Inside tmux a client switches to the session; outside, it attaches.
    let verb = if std::env::var_os("TMUX").is_some() { "switch-client" } else { "attach-session" };
    tmux(&[verb, "-t", TMUX_SESSION])
}

/// The symbol and ANSI colour of a light, for plain terminal output.
fn paint(light: Light) -> &'static str {
    match light {
        Light::Merged => "\x1b[35m●\x1b[0m",
        Light::Closed => "\x1b[2;31m✖\x1b[0m",
        Light::Unknown => "\x1b[2m?\x1b[0m",
        Light::Draft => "\x1b[90m○\x1b[0m",
        Light::Healthy => "\x1b[32m●\x1b[0m",
        Light::Ready => "\x1b[1;92m✔\x1b[0m",
        Light::Merging => "\x1b[35m◐\x1b[0m",
        Light::Pending => "\x1b[33m●\x1b[0m",
        Light::Failing => "\x1b[31m●\x1b[0m",
    }
}

/// Prints the board's rows as plain coloured lines.
fn print_status(store: &Store) -> Result<()> {
    let board = view::Board::load(store, chrono::Utc::now())?;
    for tab in [view::Tab::Groups, view::Tab::Review] {
        for row in board.rows(store, tab, &std::collections::HashSet::new())? {
            match row {
                view::Row::Group { name, kind, .. } => println!("\x1b[1m{name}\x1b[0m \x1b[2m({kind})\x1b[0m"),
                view::Row::Pr(item) => {
                    let news = if item.news > 0 { format!(" \x1b[34m•{}\x1b[0m", item.news) } else { String::new() };
                    let why =
                        if item.blockers.is_empty() { String::new() } else { format!("  \x1b[2m{}\x1b[0m", item.blockers.join(", ")) };
                    println!("  {} {} {}{news}{why}", paint(item.light), item.pr, item.title);
                }
                view::Row::Work { work, .. } => {
                    let jobs: Vec<String> = work.jobs.iter().map(|job| format!("job {} {}", job.id, job.state)).collect();
                    println!("  \x1b[36m⚙\x1b[0m {} \x1b[2m{} {}\x1b[0m", work.title, work.branch, jobs.join(", "));
                }
                view::Row::Mark { mark, .. } => println!("  \x1b[2m[{}] {}\x1b[0m", mark.name, mark.text),
                view::Row::Event { .. } => {}
            }
        }
    }
    if let Some(at) = store.meta("last_poll")? {
        println!("\x1b[2mlast poll {at}\x1b[0m");
    }
    Ok(())
}
