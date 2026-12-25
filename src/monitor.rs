//! Start the interactive monitor with a private connection to this desk.
use anyhow::{Context, Result};
use clap::ValueEnum;
use serde_json::json;

// Codex can shorten MCP's initialization text. Fetch the full rules through the desk
// so the user's monitor.md never appears in the process list or shell history.
const CODEX_ROLE: &str = include_str!("../rules/codex.md");

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
}

impl Agent {
    pub fn from_env() -> Self {
        if std::env::var("BANTOU_AGENT").as_deref() == Ok("codex") {
            Self::Codex
        } else {
            Self::Claude
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    /// Share desk rules, keep Claude's background command and posting exceptions
    /// specific to Claude, and give the user's own monitor.md the last word.
    pub fn rules(self) -> Result<String> {
        let mut rules = include_str!("../rules/monitor.md").trim_end().to_string();
        if matches!(self, Self::Claude) {
            let exe = std::env::current_exe().map(|path| path.to_string_lossy().to_string()).unwrap_or_else(|_| "bantou".to_string());
            let claude = include_str!("../rules/claude.md").replace("`bantou wait --as monitor`", &format!("`{exe} wait --as monitor`"));
            rules.push_str("\n\n");
            rules.push_str(claude.trim_end());
        }
        let path = crate::config::config_dir()?.join("monitor.md");
        match std::fs::read_to_string(&path) {
            Ok(own) if !own.trim().is_empty() => {
                rules.push_str("\n\n**Your user's own rules** (they win over the ones above)\n\n");
                rules.push_str(own.trim());
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("could not read {}", path.display())),
        }
        Ok(rules)
    }

    pub fn command(self, args: &[String]) -> Result<Vec<String>> {
        let exe = std::env::current_exe()?.to_string_lossy().to_string();
        let mut argv = match self {
            Agent::Claude => vec![
                self.program().to_string(),
                "--mcp-config".to_string(),
                json!({ "mcpServers": { "bantou": { "command": exe, "args": ["mcp"] } } }).to_string(),
                "--settings".to_string(),
                crate::setup::monitor_hook_settings(&exe, std::env::var_os("BANTOU_DRY_RUN").is_some()).to_string(),
            ],
            Agent::Codex => vec![
                self.program().to_string(),
                // A shared daemon could have the environment of a different desk.
                "--no-daemon".to_string(),
                "-c".to_string(),
                r#"sandbox_mode="read-only""#.to_string(),
                "-c".to_string(),
                format!("developer_instructions={}", json!(CODEX_ROLE)),
                "-c".to_string(),
                format!(
                    r#"mcp_servers.bantou={{command={}, args=["mcp"], cwd={}, required=true, env={{BANTOU_AGENT="codex"}}, env_vars={}}}"#,
                    json!(exe),
                    json!(std::env::current_dir()?),
                    json!([
                        "BANTOU_DB",
                        "BANTOU_CONFIG_DIR",
                        "BANTOU_REVIEWERS_DIR",
                        "XDG_CONFIG_HOME",
                        "XDG_DATA_HOME",
                        "GH_CONFIG_DIR",
                        "GH_HOST"
                    ])
                ),
            ],
        };
        argv.extend(args.iter().cloned());
        Ok(argv)
    }
}
