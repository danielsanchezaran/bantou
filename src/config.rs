//! User configuration and file locations.

use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, Datelike, Local, Timelike};
use serde::{Deserialize, Serialize};

/// A GitHub search whose results are added to the store, optionally into a group.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Discover {
    pub query: String,
    #[serde(default)]
    pub group: String,
    #[serde(default = "default_kind")]
    pub kind: String,
}

fn default_kind() -> String {
    "mine".to_string()
}

/// When the poller works. Empty `days` means every day.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Schedule {
    /// ISO weekdays, 1 = Monday.
    pub days: Vec<u32>,
    pub start_hour: u32,
    pub end_hour: u32,
    pub interval_seconds: u64,
    /// An earlier (or later) end on some weekdays, such as Friday at 17: `{ day = 5, end_hour = 17 }`.
    pub day_ends: Vec<DayEnd>,
    /// Seconds between two reads of GitHub while resting on request, in the working hours.
    pub rest_interval_seconds: u64,
}

/// The end of the working day on one weekday.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DayEnd {
    /// ISO weekday, 1 = Monday.
    pub day: u32,
    pub end_hour: u32,
}

impl Default for Schedule {
    fn default() -> Self {
        Self { days: Vec::new(), start_hour: 0, end_hour: 24, interval_seconds: 120, day_ends: Vec::new(), rest_interval_seconds: 600 }
    }
}

impl Schedule {
    pub fn is_open(&self, at: DateTime<Local>) -> bool {
        let weekday = at.weekday().number_from_monday();
        let day_ok = self.days.is_empty() || self.days.contains(&weekday);
        let end = self.day_ends.iter().find(|end| end.day == weekday).map_or(self.end_hour, |end| end.end_hour);
        day_ok && (self.start_hour..end).contains(&at.hour())
    }
}

/// How often the monitor reads Slack, and how often it may ping a person.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Slack {
    /// Minutes between reads of the user's mentions and the watched channels; zero means only when asked.
    pub minutes: i64,
    /// Hours before the same person may be pinged again about the same pull request.
    pub ping_cooldown_hours: i64,
}

impl Default for Slack {
    fn default() -> Self {
        Self { minutes: 30, ping_cooldown_hours: 24 }
    }
}

/// When a pull request counts as ready to merge, and how a merge is made.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Merge {
    /// `merge`, `squash` or `rebase`: what the monitor passes to `gh pr merge`.
    pub method: String,
    /// Whether a comment such as "LGTM" by someone else, made after the last push, counts as an approval.
    pub lgtm_counts: bool,
    /// Minutes a pull request must stay ready before a merge in mode `auto` or a question in mode `ask`.
    pub wait_minutes: i64,
    /// When merges may happen.
    pub window: Schedule,
}

impl Default for Merge {
    fn default() -> Self {
        Self { method: "squash".to_string(), lgtm_counts: false, wait_minutes: 0, window: Schedule::default() }
    }
}

/// Where a review finds the rules of a repository.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Review {
    /// Files looked for at the base of the pull request, in this order.
    pub rules_files: Vec<String>,
    /// A file with the rules used when a repository has none of them; empty means the built-in rules.
    pub default_rules: String,
}

impl Default for Review {
    fn default() -> Self {
        Self {
            rules_files: ["AGENTS.md", "CLAUDE.md", ".claude/CLAUDE.md", "CONTRIBUTING.md"].map(String::from).to_vec(),
            default_rules: String::new(),
        }
    }
}

/// The headless reviewer sessions the monitor can start: Claude Code run with `-p`, one per pull request.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Reviewer {
    /// The program to run.
    pub command: String,
    /// A cheaper model than the monitor's.
    pub model: String,
    /// Turns one answer may take.
    pub max_turns: u32,
    /// Cents one answer may cost; zero means no limit.
    pub max_budget_cents: u32,
    /// Seconds before one answer is given up.
    pub timeout_seconds: u64,
    /// Bytes of diff put into a brief; the rest is cut and says so.
    pub diff_bytes: usize,
    /// Reviewers alive at once.
    pub max_alive: usize,
    /// The tools a reviewer has: read-only ones. It has no shell, no editor and none of your MCP servers.
    pub tools: Vec<String>,
    /// Running the pull request's tests and cluster jobs; off unless you turn it on.
    pub exec: Exec,
}

/// What a reviewer may run, only through `bantou reviewer-exec` and `bantou reviewer-job`.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Exec {
    pub enabled: bool,
    /// Put in front of every command: the memory guard of the machine.
    pub guard: Vec<String>,
    /// Seconds one command may run.
    pub command_seconds: u64,
    /// Seconds all commands of one reviewer may run together.
    pub total_seconds: u64,
    /// The cluster host for jobs (an ssh name); empty means no jobs.
    pub cluster_host: String,
    /// The ssh program.
    pub ssh: String,
    /// Options given to the cluster's submit command for every job, such as the environment it exports.
    pub submit_options: Vec<String>,
    /// Jobs one reviewer may submit.
    pub jobs_max: u32,
    /// Words a command may not contain (a best-effort list, not a sandbox).
    pub deny: Vec<String>,
}

impl Default for Exec {
    fn default() -> Self {
        Self {
            enabled: false,
            guard: ["systemd-run", "--user", "--scope", "-q", "-p", "MemoryMax=4G", "-p", "MemorySwapMax=0"].map(String::from).to_vec(),
            command_seconds: 1800,
            total_seconds: 7200,
            cluster_host: String::new(),
            ssh: "ssh".to_string(),
            submit_options: vec!["--export=ALL,PYTHONDONTWRITEBYTECODE=1".to_string()],
            jobs_max: 3,
            deny: ["gh", "ssh", "scp", "sftp", "rsync", "sbatch", "srun", "salloc", "sudo", "curl", "wget", "nc", "push", "systemctl"]
                .map(String::from)
                .to_vec(),
        }
    }
}

impl Default for Reviewer {
    fn default() -> Self {
        Self {
            command: "claude".to_string(),
            model: "sonnet".to_string(),
            max_turns: 12,
            max_budget_cents: 100,
            timeout_seconds: 900,
            diff_bytes: 60_000,
            max_alive: 4,
            tools: ["Read", "Grep", "Glob"].map(String::from).to_vec(),
            exec: Exec::default(),
        }
    }
}

/// Which posts wait for the user's approval in the inbox.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Reply {
    pub approve_github: bool,
    pub approve_slack: bool,
}

impl Default for Reply {
    fn default() -> Self {
        Self { approve_github: true, approve_slack: true }
    }
}

/// How the desk brings back a session that is gone when the user answers "resume it".
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Resume {
    /// The Claude Code program to start.
    pub claude: String,
    /// The tmux session whose new window holds the resumed session.
    pub tmux_session: String,
    /// A folder Claude Code already trusts, for the fresh session that takes over when a resume cannot
    /// pass a prompt. Empty: no fallback can start, and the item says so.
    pub fresh_folder: String,
    /// Seconds to wait for the session to show life before the item reports what the screen shows.
    pub wait_seconds: u64,
}

impl Default for Resume {
    fn default() -> Self {
        Self { claude: "claude".to_string(), tmux_session: "bantou".to_string(), fresh_folder: String::new(), wait_seconds: 90 }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// The `gh` program to run.
    pub gh: String,
    pub discover: Vec<Discover>,
    pub schedule: Schedule,
    pub slack: Slack,
    pub merge: Merge,
    pub review: Review,
    pub reviewer: Reviewer,
    pub reply: Reply,
    pub resume: Resume,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            gh: "gh".to_string(),
            // Review requests on GitHub are not discovered: default reviewers get too many. A review is
            // added when someone asks for it on Slack, or when the user asks.
            discover: vec![Discover { query: "is:pr is:open author:@me".to_string(), group: String::new(), kind: default_kind() }],
            schedule: Schedule::default(),
            slack: Slack::default(),
            merge: Merge::default(),
            review: Review::default(),
            reviewer: Reviewer::default(),
            reply: Reply::default(),
            resume: Resume::default(),
        }
    }
}

impl Config {
    /// Reads `config.toml` from the config folder; a missing file gives the defaults.
    pub fn load() -> Result<Self> {
        let path = config_dir()?.join("config.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path).with_context(|| format!("could not read {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
    }
}

fn home() -> Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).context("HOME is not set")
}

/// `$BANTOU_CONFIG_DIR`, or `$XDG_CONFIG_HOME/bantou`, or `~/.config/bantou`.
pub fn config_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("BANTOU_CONFIG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => Ok(PathBuf::from(dir).join("bantou")),
        None => Ok(home()?.join(".config/bantou")),
    }
}

/// `$BANTOU_DB`, or `$XDG_DATA_HOME/bantou/bantou.db`, or `~/.local/share/bantou/bantou.db`.
pub fn store_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("BANTOU_DB") {
        return Ok(PathBuf::from(path));
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(dir) => Ok(PathBuf::from(dir).join("bantou/bantou.db")),
        None => Ok(home()?.join(".local/share/bantou/bantou.db")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn schedule_gates_days_and_hours() {
        let schedule = Schedule { days: vec![1, 2, 3, 4, 5], start_hour: 8, end_hour: 20, ..Schedule::default() };
        let at = |day, hour| Local.with_ymd_and_hms(2030, 1, day, hour, 0, 0).unwrap();
        // 2030-01-07 is a Monday, 2030-01-05 a Saturday.
        assert!(schedule.is_open(at(7, 8)));
        assert!(schedule.is_open(at(7, 19)));
        assert!(!schedule.is_open(at(7, 20)));
        assert!(!schedule.is_open(at(7, 7)));
        assert!(!schedule.is_open(at(5, 12)));
        assert!(Schedule::default().is_open(at(5, 3)));
    }

    #[test]
    fn config_file_overrides_defaults_and_rejects_unknown_keys() {
        let config: Config =
            toml::from_str("gh = \"/opt/gh\"\n[schedule]\nstart_hour = 9\n[[discover]]\nquery = \"is:pr org:acme\"\ngroup = \"Acme\"\n")
                .unwrap();
        assert_eq!(config.gh, "/opt/gh");
        assert_eq!((config.schedule.start_hour, config.schedule.end_hour), (9, 24));
        assert_eq!(config.discover, [Discover { query: "is:pr org:acme".into(), group: "Acme".into(), kind: "mine".into() }]);
        assert!(toml::from_str::<Config>("ghh = \"x\"").is_err());
    }
}
