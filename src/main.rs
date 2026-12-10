mod cli;
mod config;
mod diff;
mod github;
mod hook;
mod mcp;
mod model;
mod poller;
mod sessions;
mod slack;
mod status;
mod store;
mod tools;
mod tui;
mod view;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};

use config::Config;
use model::PrRef;
use status::Light;
use store::{PrRow, Store};

#[derive(Parser)]
#[command(name = "bantou", version, about = "A terminal desk for monitoring pull requests with Claude Code")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    /// Who runs the command, when it is not run by a Claude Code session: a session name or `monitor`
    #[arg(long = "as", global = true)]
    as_session: Option<String>,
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
    /// Serve the desk's tools to the monitor session over standard input and output
    Mcp {
        /// How this session is named in what it writes
        #[arg(long, default_value = "monitor")]
        session: String,
    },
    /// Start Claude Code as the desk's monitor; further arguments go to `claude`
    Monitor {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Open the desk, the monitor's Claude Code and the poller side by side in tmux
    Up {
        /// Create the tmux session without attaching to it
        #[arg(long)]
        detached: bool,
        /// Arguments for the monitor's `claude`
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Return when something waits for the calling session: run it in the background
    Wait {
        /// Give up after this many seconds; zero waits without limit
        #[arg(long, default_value_t = 0)]
        timeout: u64,
    },
    /// Read and answer the tasks of the calling session
    Task {
        #[command(subcommand)]
        command: TaskCommand,
    },
    /// Keep a short fact about a pull request (owner/name#number) or a group (group:<name>)
    Note { target: String, text: String },
    /// List the Claude sessions the desk knows
    Sessions,
    /// Handle a Claude Code hook event read from standard input
    Hook {
        /// session-start, session-end, stop, pre-tool-use or post-tool-use
        event: String,
    },
    /// Print the hook settings that connect Claude Code sessions to the desk
    Hooks,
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
        /// merge_before, stacked_on or pins
        kind: String,
        /// The pull request that comes after
        to: PrRef,
        /// For pins: the submodule and commit
        #[arg(long, default_value = "")]
        detail: String,
    },
    /// Open the desk (the default)
    Desk,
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
        #[arg(default_value = "")]
        text: String,
        /// Close the task as done
        #[arg(long)]
        done: bool,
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
    let config = Config::load()?;
    let mut store = Store::open(&config::store_path()?)?;
    let named = cli.as_session.as_deref();
    match cli.command.unwrap_or(Command::Desk) {
        Command::Poll { once: true } => {
            let report = poller::poll_once(&mut store, &config)?;
            println!("polled {}, {} new events", report.polled, report.new_events);
            for error in &report.errors {
                eprintln!("{error}");
            }
        }
        Command::Poll { once: false } => poller::run(&mut store, &config)?,
        Command::Discover => println!("{} new pull requests", poller::discover(&store, &config)?),
        Command::Pr { command: PrCommand::Add { prs, group } } => {
            let now = poller::now();
            let group_id = group.map(|name| store.ensure_group(&name, "mine")).transpose()?;
            for pr in &prs {
                let id = store.add_pr(pr, &now)?;
                if let Some(group_id) = group_id {
                    store.add_to_group(group_id, id)?;
                }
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
        Command::Mcp { session } => mcp::serve(&mut store, &config.slack, &session)?,
        Command::Monitor { args } => {
            use std::os::unix::process::CommandExt;
            let exe = std::env::current_exe()?.to_string_lossy().to_string();
            let servers = serde_json::json!({ "mcpServers": { "bantou": { "command": exe, "args": ["mcp"] } } });
            let error = std::process::Command::new("claude")
                .env("BANTOU_ROLE", sessions::MONITOR)
                .args(["--mcp-config", &servers.to_string(), "--settings", &hook_settings(&exe).to_string()])
                .args(args)
                .exec();
            return Err(error).context("could not start `claude`");
        }
        Command::Up { detached, args } => {
            drop(store);
            up(detached, &args)?;
        }
        Command::Wait { timeout } => cli::wait(&store, &config, &cli::caller(&store, named)?, timeout)?,
        Command::Task { command: TaskCommand::List { all } } => {
            let caller = cli::caller(&store, named)?;
            print!("{}", cli::task_list(&mut store, &caller, all)?);
        }
        Command::Task { command: TaskCommand::Reply { id, text, done } } => {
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
        Command::Hook { event } => {
            let input: serde_json::Value = serde_json::from_reader(std::io::stdin().lock()).context("the hook input is not JSON")?;
            if let Some(output) = hook::handle(&store, &event, &input, &hook::Env::read(), &poller::now())? {
                println!("{output}");
            }
        }
        Command::Hooks => println!("{}", serde_json::to_string_pretty(&hook_settings(&std::env::current_exe()?.to_string_lossy()))?),
        Command::Desk => tui::run(&store)?,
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

/// Builds the tmux session: the desk on the left, the monitor's Claude Code on the right, the poller in a second window.
fn up(detached: bool, monitor_args: &[String]) -> Result<()> {
    let exe = quoted(&std::env::current_exe()?.to_string_lossy());
    let exists = std::process::Command::new("tmux").args(["has-session", "-t", TMUX_SESSION]).output()?.status.success();
    if !exists {
        let monitor = std::iter::once(format!("{exe} monitor")).chain(monitor_args.iter().map(|arg| quoted(arg))).collect::<Vec<_>>().join(" ");
        tmux(&["new-session", "-d", "-s", TMUX_SESSION, "-n", "desk", &exe])?;
        tmux(&["split-window", "-h", "-l", "45%", "-t", &format!("{TMUX_SESSION}:desk"), &monitor])?;
        tmux(&["new-window", "-d", "-t", TMUX_SESSION, "-n", "poller", &format!("{exe} poll")])?;
    }
    if detached {
        println!("tmux attach -t {TMUX_SESSION}");
        return Ok(());
    }
    // Inside tmux a client switches to the session; outside, it attaches.
    let verb = if std::env::var_os("TMUX").is_some() { "switch-client" } else { "attach-session" };
    tmux(&[verb, "-t", TMUX_SESSION])
}

/// Claude Code settings whose hooks call this program.
fn hook_settings(exe: &str) -> serde_json::Value {
    let run = |event: &str| serde_json::json!([{ "type": "command", "command": format!("{exe} hook {event}") }]);
    serde_json::json!({ "hooks": {
        "SessionStart": [{ "hooks": run("session-start") }],
        "SessionEnd": [{ "hooks": run("session-end") }],
        "Stop": [{ "hooks": run("stop") }],
        "PreToolUse": [{ "matcher": "Edit|Write|NotebookEdit", "hooks": run("pre-tool-use") }],
        "PostToolUse": [{ "matcher": "Bash", "hooks": run("post-tool-use") }],
    } })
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
        Light::Pending => "\x1b[33m●\x1b[0m",
        Light::Failing => "\x1b[31m●\x1b[0m",
    }
}

fn print_status(store: &Store) -> Result<()> {
    let rows = store.list_prs()?;
    let by_id: std::collections::HashMap<i64, &PrRow> = rows.iter().map(|row| (row.id, row)).collect();
    let unseen = store.unseen_counts()?;
    let edges = store.edges()?;
    let line = |id: &i64| {
        let Some(row) = by_id.get(id) else { return };
        let open_predecessors: Vec<String> = edges
            .iter()
            .filter(|edge| edge.to == row.pr && edge.kind != "pins")
            .filter(|edge| rows.iter().any(|other| other.pr == edge.from && other.state != "MERGED"))
            .map(|edge| edge.from.to_string())
            .collect();
        let light = status::light(row, &open_predecessors);
        let news = unseen.get(id).map(|count| format!(" \x1b[34m•{count}\x1b[0m")).unwrap_or_default();
        let why = match light {
            Light::Merged | Light::Closed | Light::Ready | Light::Unknown => String::new(),
            _ => format!("  \x1b[2m{}\x1b[0m", status::blockers(row, &open_predecessors).join(", ")),
        };
        println!("  {} {} {}{news}{why}", paint(light), row.pr, row.title);
    };
    for group in store.groups()? {
        println!("\x1b[1m{}\x1b[0m \x1b[2m({})\x1b[0m", group.name, group.kind);
        store.group_members(group.id)?.iter().for_each(line);
    }
    let ungrouped = store.ungrouped()?;
    if !ungrouped.is_empty() {
        println!("\x1b[1mUngrouped\x1b[0m");
        ungrouped.iter().for_each(line);
    }
    if let Some(at) = store.meta("last_poll")? {
        println!("\x1b[2mlast poll {at}\x1b[0m");
    }
    Ok(())
}
