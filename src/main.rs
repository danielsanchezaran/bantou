mod config;
mod diff;
mod github;
mod mcp;
mod model;
mod poller;
mod status;
mod store;
mod tools;
mod tui;
mod view;

use anyhow::Result;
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
    /// Serve the desk's tools to a Claude Code session over standard input and output
    Mcp {
        /// How this session is named in what it writes
        #[arg(long, default_value = "monitor")]
        session: String,
    },
    /// Return when something waits for the monitor: an event by others or an answer of the user
    Wait {
        /// Give up after this many seconds
        #[arg(long, default_value_t = 3600)]
        timeout: u64,
    },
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
        Command::Mcp { session } => mcp::serve(&mut store, &session)?,
        Command::Wait { timeout } => {
            let started = std::time::Instant::now();
            while !store.monitor_has_news()? {
                if started.elapsed().as_secs() >= timeout {
                    println!("nothing new");
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            println!("changes are waiting: call get_changes");
        }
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
