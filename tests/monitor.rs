//! Exercise the real CLI boundary without an account, model, or tmux server.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const BANTOU: &str = env!("CARGO_BIN_EXE_bantou");

fn desk(dir: &Path) -> Command {
    let mut command = Command::new(BANTOU);
    command.env("BANTOU_DB", dir.join("desk.db")).env("BANTOU_CONFIG_DIR", dir).env_remove("BANTOU_DRY_RUN").env("PATH", dir);
    command
}

fn executable(dir: &Path, program: &str, script: &str) {
    let file = dir.join(program);
    fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn monitor_selects_the_agent_and_forwards_its_arguments() {
    let dir = tempfile::tempdir().unwrap();
    for agent in ["claude", "codex"] {
        executable(dir.path(), agent, r#"printf '%s\n' "${0##*/}" "$BANTOU_ROLE" "$@""#);
    }
    for (options, program) in [(&[][..], "claude"), (&["--agent", "codex"][..], "codex")] {
        let result = desk(dir.path()).arg("monitor").args(options).args(["--", "--model", "a b"]).output().unwrap();
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        let output = String::from_utf8(result.stdout).unwrap();
        assert!(output.starts_with(&format!("{program}\nmonitor\n")), "{output}");
        assert!(output.ends_with("--model\na b\n"));
        if program == "claude" {
            assert!(output.contains("--mcp-config\n") && output.contains("--settings\n"));
        } else {
            assert!(!output.contains("--settings"));
            let settings = output.lines().find(|line| line.starts_with("mcp_servers.bantou=")).unwrap();
            let config: toml::Value = toml::from_str(settings).unwrap();
            let server = &config["mcp_servers"]["bantou"];
            assert_eq!(server["command"].as_str().unwrap(), BANTOU);
            assert_eq!(server["args"][0].as_str(), Some("mcp"));
            assert_eq!(server["required"].as_bool(), Some(true));
            assert_eq!(server["env"]["BANTOU_AGENT"].as_str(), Some("codex"));
            for name in ["BANTOU_DB", "BANTOU_CONFIG_DIR"] {
                assert!(server["env_vars"].as_array().unwrap().iter().any(|var| var.as_str() == Some(name)));
            }
        }
    }
}

#[test]
fn codex_dry_run_stops_before_setup_or_any_child_process() {
    let dir = tempfile::tempdir().unwrap();
    for cmd in [&["monitor"][..], &["desk", "--chat"], &["up", "--detached"]] {
        for from_env in [true, false] {
            let mut command = desk(dir.path());
            if from_env {
                command.env("BANTOU_DRY_RUN", "1");
            } else {
                command.arg("--dry-run");
            }
            let result = command.args(cmd).args(["--agent", "codex"]).output().unwrap();
            let message = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success() && message.contains("--dry-run") && message.contains("codex"), "{message}");
            assert!(!dir.path().join("desk.db").exists());
        }
    }
}

#[test]
fn codex_reads_the_monitor_rules_without_putting_personal_rules_in_argv() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("monitor.md"), "Always ask before posting, even on my own PR.").unwrap();
    executable(dir.path(), "codex", r#"printf '%s\n' "$@""#);
    let output = desk(dir.path()).args(["monitor", "--agent", "codex"]).output().unwrap();
    let args = String::from_utf8(output.stdout).unwrap();
    assert!(args.contains("monitor_rules") && args.contains("get_changes"));
    assert!(!args.contains("even on my own PR"));
    let output = desk(dir.path()).env("BANTOU_AGENT", "codex").args(["tool", "monitor_rules"]).output().unwrap();
    let rules = String::from_utf8(output.stdout).unwrap();
    assert!(rules.contains("send_task") && rules.contains("approve_post") && rules.contains("even on my own PR"));
    assert!(!rules.contains("wait --as monitor") && !rules.contains("is posted without asking"));
    let claude = desk(dir.path()).env_remove("BANTOU_AGENT").args(["tool", "monitor_rules"]).output().unwrap();
    assert!(String::from_utf8_lossy(&claude.stdout).contains("wait --as monitor"));

    fs::write(dir.path().join("monitor.md"), [0xff]).unwrap();
    let invalid = desk(dir.path()).env("BANTOU_AGENT", "codex").args(["tool", "monitor_rules"]).output().unwrap();
    assert!(!invalid.status.success() && String::from_utf8_lossy(&invalid.stderr).contains("monitor.md"));
}

#[test]
fn up_preserves_the_monitor_arguments_and_rejects_a_different_running_mode() {
    let dir = tempfile::tempdir().unwrap();
    executable(dir.path(), "codex", r#"printf '%s\n' "$@""#);
    executable(
        dir.path(),
        "tmux",
        r#"
        case "$1" in
            has-session) test -f "$BANTOU_CONFIG_DIR/running" ;;
            new-session) printf '%s\n' "$@" > "$BANTOU_CONFIG_DIR/running" ;;
            split-window) for arg do :; done; /bin/sh -c "$arg" ;;
            show-environment) echo 'BANTOU_MONITOR=codex' ;;
        esac"#,
    );
    let started = desk(dir.path()).args(["up", "--detached", "--agent", "codex", "--", "--model", "a b's"]).output().unwrap();
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    assert!(String::from_utf8_lossy(&started.stdout).contains("--model\na b's\n"));
    let again = desk(dir.path()).args(["up", "--detached", "--agent", "codex"]).output().unwrap();
    assert!(again.status.success());
    let different = desk(dir.path()).args(["--dry-run", "up", "--detached"]).output().unwrap();
    assert!(!different.status.success());
    let running = fs::read_to_string(dir.path().join("running")).unwrap();
    assert!(running.contains("BANTOU_MONITOR=codex") && running.contains("BANTOU_DB="));
}
