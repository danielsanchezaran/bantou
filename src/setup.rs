//! Setting the desk up: the questions that write the config, and the hooks in Claude Code's settings.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::{json, Value};

use crate::config::{Config, Schedule};

/// Claude Code settings whose hooks call the program at `exe`.
///
/// For a dry run the guard also sees commands and connector tools, to stop the ones that change something.
pub fn hook_settings(exe: &str, dry_run: bool) -> Value {
    hooks_for(exe, dry_run, "")
}

/// The hooks of the monitor's own Claude Code, with its role in each command: the environment of a
/// hook may not be the one `claude` was started with, so the role does not depend on it.
pub fn monitor_hook_settings(exe: &str, dry_run: bool) -> Value {
    hooks_for(exe, dry_run, "BANTOU_ROLE=monitor ")
}

fn hooks_for(exe: &str, dry_run: bool, prefix: &str) -> Value {
    let run = |event: &str| json!([{ "type": "command", "command": format!("{prefix}{exe} hook {event}") }]);
    let guarded = if dry_run { "Edit|Write|NotebookEdit|Bash|mcp__.*" } else { "Edit|Write|NotebookEdit|mcp__.*slack_read_channel" };
    json!({ "hooks": {
        "SessionStart": [{ "hooks": run("session-start") }],
        "UserPromptSubmit": [{ "hooks": run("user-prompt-submit") }],
        "SessionEnd": [{ "hooks": run("session-end") }],
        "Stop": [{ "hooks": run("stop") }],
        "PreToolUse": [{ "matcher": guarded, "hooks": run("pre-tool-use") }],
        "PostToolUse": [{ "matcher": "Bash|mcp__.*", "hooks": run("post-tool-use") }],
    } })
}

/// Codex hooks for a developer agent: the desk's lines at start, on each prompt, and a held stop while tasks wait.
/// Codex reads the same hook format as Claude Code; `BANTOU_AGENT` tells the desk the session has no Claude Code id.
pub fn codex_hook_settings(exe: &str) -> Value {
    let run = |event: &str| json!([{ "type": "command", "command": format!("BANTOU_AGENT=codex {exe} hook {event}") }]);
    json!({ "hooks": {
        "SessionStart": [{ "matcher": "startup|resume|compact", "hooks": run("session-start") }],
        "UserPromptSubmit": [{ "hooks": run("user-prompt-submit") }],
        "Stop": [{ "hooks": run("stop") }],
    } })
}

/// Codex's user hooks file.
pub fn codex_hooks_path() -> Result<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(dir) => Ok(PathBuf::from(dir).join("hooks.json")),
        None => Ok(PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".codex").join("hooks.json")),
    }
}

/// Claude Code's user settings file.
pub fn settings_path() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR") {
        return Ok(PathBuf::from(dir).join("settings.json"));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".claude").join("settings.json"))
}

/// Whether a hook entry was put there by the desk.
fn is_ours(entry: &Value) -> bool {
    entry["hooks"].as_array().is_some_and(|hooks| {
        hooks.iter().any(|hook| hook["command"].as_str().is_some_and(|command| command.contains("bantou") && command.contains(" hook ")))
    })
}

/// Removes the desk's hooks from `settings`, leaving every other hook as it is.
pub fn without_hooks(mut settings: Value) -> Value {
    if let Some(events) = settings.get_mut("hooks").and_then(Value::as_object_mut) {
        for entries in events.values_mut() {
            if let Some(entries) = entries.as_array_mut() {
                entries.retain(|entry| !is_ours(entry));
            }
        }
        events.retain(|_, entries| entries.as_array().is_none_or(|entries| !entries.is_empty()));
        if events.is_empty() {
            settings.as_object_mut().map(|settings| settings.remove("hooks"));
        }
    }
    settings
}

/// Adds the desk's hooks to `settings`, replacing an earlier set of them.
pub fn with_hooks(settings: Value, hooks: &Value) -> Result<Value> {
    let mut settings = without_hooks(settings);
    anyhow::ensure!(settings.is_object(), "the settings file does not hold a JSON object");
    let events = settings.as_object_mut().context("settings object")?.entry("hooks").or_insert_with(|| json!({}));
    let events = events.as_object_mut().context("`hooks` in the settings file is not an object")?;
    for (event, entries) in hooks["hooks"].as_object().context("hook settings")? {
        let list = events.entry(event.clone()).or_insert_with(|| json!([]));
        let list = list.as_array_mut().with_context(|| format!("`hooks.{event}` in the settings file is not a list"))?;
        list.extend(entries.as_array().cloned().unwrap_or_default());
    }
    Ok(settings)
}

/// Rewrites the settings file at `path` with `change`, keeping a copy of the file as it was before the first change.
pub fn rewrite(path: &Path, change: impl FnOnce(Value) -> Result<Value>) -> Result<()> {
    let before = if path.exists() {
        let text = std::fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
        let backup = path.with_extension("json.before-bantou");
        if !backup.exists() {
            std::fs::write(&backup, &text).with_context(|| format!("could not write {}", backup.display()))?;
        }
        serde_json::from_str(&text).with_context(|| format!("{} is not valid JSON", path.display()))?
    } else {
        json!({})
    };
    let after = change(before)?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    std::fs::write(path, format!("{}\n", serde_json::to_string_pretty(&after)?))
        .with_context(|| format!("could not write {}", path.display()))
}

/// Asks one question and returns the answer, or `default` for an empty line.
fn ask(input: &mut impl BufRead, output: &mut impl Write, question: &str, default: &str) -> Result<String> {
    write!(output, "{question} [{default}]: ")?;
    output.flush()?;
    let mut line = String::new();
    input.read_line(&mut line)?;
    let answer = line.trim();
    Ok(if answer.is_empty() { default.to_string() } else { answer.to_string() })
}

fn yes(answer: &str) -> bool {
    matches!(answer.to_lowercase().as_str(), "y" | "yes")
}

/// `1-5` or `1,3,5` as ISO weekdays; `all` or an empty answer means every day.
fn days(answer: &str) -> Result<Vec<u32>> {
    if answer == "all" {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for part in answer.split(',') {
        let (first, last) = part.trim().split_once('-').unwrap_or((part.trim(), part.trim()));
        let (first, last): (u32, u32) =
            (first.trim().parse().context("days are numbers, 1 = Monday")?, last.trim().parse().context("days are numbers, 1 = Monday")?);
        anyhow::ensure!((1..=7).contains(&first) && (1..=7).contains(&last) && first <= last, "days go from 1 (Monday) to 7 (Sunday)");
        found.extend(first..=last);
    }
    Ok(found)
}

/// `9-17` as a start and an end hour.
fn hours(answer: &str) -> Result<(u32, u32)> {
    let (start, end) = answer.split_once('-').context("give hours as start-end, for example 8-20")?;
    let (start, end): (u32, u32) = (start.trim().parse().context("hours are numbers")?, end.trim().parse().context("hours are numbers")?);
    anyhow::ensure!(start < end && end <= 24, "hours go from 0 to 24, start before end");
    Ok((start, end))
}

fn days_text(days: &[u32]) -> String {
    if days.is_empty() {
        "all".to_string()
    } else {
        days.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")
    }
}

fn day_ends_text(ends: &[crate::config::DayEnd]) -> String {
    ends.iter().map(|end| format!("{}={}", end.day, end.end_hour)).collect::<Vec<_>>().join(",")
}

/// `5=17` or `4=18,5=17`: the end of the working day on some weekdays.
fn day_ends(text: &str) -> Result<Vec<crate::config::DayEnd>> {
    let mut ends = Vec::new();
    for part in text.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let (day, hour) = part.split_once('=').with_context(|| format!("`{part}` is not like 5=17"))?;
        let (day, end_hour): (u32, u32) =
            (day.trim().parse().context("a weekday from 1 to 7")?, hour.trim().parse().context("an hour from 0 to 24")?);
        anyhow::ensure!((1..=7).contains(&day) && end_hour <= 24, "`{part}`: the day is 1 to 7 and the hour 0 to 24");
        ends.push(crate::config::DayEnd { day, end_hour });
    }
    Ok(ends)
}

fn ask_schedule(input: &mut impl BufRead, output: &mut impl Write, what: &str, current: &Schedule) -> Result<Schedule> {
    let chosen_days =
        days(&ask(input, output, &format!("{what}: on which days? (1 = Monday, e.g. 1-5, or all)"), &days_text(&current.days))?)?;
    let (start_hour, end_hour) =
        hours(&ask(input, output, &format!("{what}: between which hours?"), &format!("{}-{}", current.start_hour, current.end_hour))?)?;
    Ok(Schedule { days: chosen_days, start_hour, end_hour, ..current.clone() })
}

/// What starting the desk does about a missing config. Only `bantou up` creating the desk for the first
/// time (`may_ask`) on a terminal runs the interview and writes the file; anything else, such as a desk
/// restarted in a running session, says once that the defaults are used and never asks. Returns whether
/// the file was written.
pub fn first_run(input: &mut impl BufRead, output: &mut impl Write, terminal: bool, may_ask: bool, folder: &Path) -> Result<bool> {
    let path = folder.join("config.toml");
    if path.exists() {
        return Ok(false);
    }
    if !terminal || !may_ask {
        writeln!(output, "bantou: no {}; the defaults are used. Run `bantou init` to answer the setup questions.", path.display())?;
        return Ok(false);
    }
    writeln!(output, "bantou: no {} yet, so the setup questions come first.\n", path.display())?;
    let chosen = interview(input, output, Config::default())?;
    std::fs::create_dir_all(folder)?;
    std::fs::write(&path, toml::to_string_pretty(&chosen)?).with_context(|| format!("could not write {}", path.display()))?;
    writeln!(output, "\nwritten to {}\n", path.display())?;
    Ok(true)
}

/// Asks the user for their rules, starting from `current`, and returns the config to write.
pub fn interview(input: &mut impl BufRead, output: &mut impl Write, current: Config) -> Result<Config> {
    let mut config = current;
    writeln!(output, "bantou setup. Press Enter to keep the value in brackets.\n")?;
    config.schedule = ask_schedule(input, output, "Watching pull requests", &config.schedule)?;
    config.schedule.day_ends = day_ends(&ask(
        input,
        output,
        "An earlier end on some weekdays, as day=hour (e.g. 5=17 for Fridays at 17; empty for none)",
        &day_ends_text(&config.schedule.day_ends),
    )?)?;
    config.schedule.interval_seconds =
        ask(input, output, "Seconds between two reads of GitHub", &config.schedule.interval_seconds.to_string())?
            .parse()
            .context("a number of seconds")?;
    config.merge.method = ask(input, output, "How pull requests are merged (merge, squash or rebase)", &config.merge.method)?;
    anyhow::ensure!(matches!(config.merge.method.as_str(), "merge" | "squash" | "rebase"), "the merge method is merge, squash or rebase");
    config.merge.lgtm_counts = yes(&ask(
        input,
        output,
        "Does a comment like \"LGTM\" count as an approval when nothing was pushed after it? (y/n)",
        if config.merge.lgtm_counts { "y" } else { "n" },
    )?);
    config.merge.wait_minutes =
        ask(input, output, "Minutes a pull request must stay ready before a merge", &config.merge.wait_minutes.to_string())?
            .parse()
            .context("a number of minutes")?;
    config.merge.window = ask_schedule(input, output, "Merging", &config.merge.window)?;
    config.reply.approve_github = yes(&ask(
        input,
        output,
        "Do you approve each reply on GitHub before it is posted? (y/n)",
        if config.reply.approve_github { "y" } else { "n" },
    )?);
    config.reply.approve_slack = yes(&ask(
        input,
        output,
        "Do you approve each Slack post before it is sent? (y/n)",
        if config.reply.approve_slack { "y" } else { "n" },
    )?);
    config.slack.minutes = ask(input, output, "Minutes between Slack reads (0 = only when you ask)", &config.slack.minutes.to_string())?
        .parse()
        .context("a number of minutes")?;
    config.slack.ping_cooldown_hours = ask(
        input,
        output,
        "Hours before the same person may be pinged again about a pull request",
        &config.slack.ping_cooldown_hours.to_string(),
    )?
    .parse()
    .context("a number of hours")?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_ends_on_some_weekdays_are_read_as_day_equals_hour() {
        assert_eq!(day_ends("").unwrap(), []);
        assert_eq!(day_ends("5=17").unwrap(), [crate::config::DayEnd { day: 5, end_hour: 17 }]);
        assert_eq!(day_ends(" 4=18, 5=17 ").unwrap().len(), 2);
        assert_eq!(day_ends_text(&day_ends("4=18,5=17").unwrap()), "4=18,5=17");
        for bad in ["5", "8=17", "5=25", "x=1", "5=17,"] {
            assert!(day_ends(bad).is_err() || bad == "5=17,", "{bad}");
        }
    }

    #[test]
    fn a_missing_config_starts_the_interview_on_a_terminal_and_otherwise_names_init() {
        let folder = std::env::temp_dir().join(format!("bantou-first-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        // Not a terminal: one line, nothing written.
        let mut out = Vec::new();
        assert!(!first_run(&mut &b""[..], &mut out, false, true, &folder).unwrap());
        let said = String::from_utf8(out).unwrap();
        assert!(said.contains("defaults are used") && said.contains("bantou init"), "{said}");
        assert!(!folder.join("config.toml").exists());
        // A terminal, but not where asking is allowed (a restarted desk): the same line, nothing written.
        let mut out = Vec::new();
        assert!(!first_run(&mut std::io::Cursor::new("\n".repeat(40)), &mut out, true, false, &folder).unwrap());
        assert!(String::from_utf8(out).unwrap().contains("defaults are used") && !folder.join("config.toml").exists());
        // A terminal: the questions are asked (empty answers keep the defaults) and the file is written.
        let mut out = Vec::new();
        assert!(first_run(&mut std::io::Cursor::new("\n".repeat(40)), &mut out, true, true, &folder).unwrap());
        assert!(String::from_utf8(out).unwrap().contains("bantou setup"));
        assert!(folder.join("config.toml").exists());
        // Once there is a config, nothing is asked.
        let mut out = Vec::new();
        assert!(!first_run(&mut &b""[..], &mut out, true, true, &folder).unwrap());
        assert!(out.is_empty());
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_hooks_are_added_once_and_other_hooks_are_kept() {
        let existing = json!({
            "model": "x",
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "notify-send done" }] }] }
        });
        let installed = with_hooks(existing.clone(), &hook_settings("/opt/bantou", false)).unwrap();
        assert_eq!(installed["model"], "x");
        assert_eq!(installed["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(installed["hooks"]["PreToolUse"][0]["matcher"], "Edit|Write|NotebookEdit|mcp__.*slack_read_channel");
        // Installing again, also from another place, does not add a second set.
        let again = with_hooks(installed.clone(), &hook_settings("/usr/bin/bantou", false)).unwrap();
        assert_eq!(again["hooks"]["Stop"].as_array().unwrap().len(), 2);
        assert_eq!(again["hooks"]["Stop"][1]["hooks"][0]["command"], "/usr/bin/bantou hook stop");
        assert_eq!(without_hooks(again), existing);
        assert!(with_hooks(json!([]), &hook_settings("/opt/bantou", false)).is_err());
    }

    #[test]
    fn the_settings_file_is_backed_up_once_and_created_when_missing() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("settings.json");
        rewrite(&path, |settings| with_hooks(settings, &hook_settings("/opt/bantou", false))).unwrap();
        assert!(!path.with_extension("json.before-bantou").exists(), "there was nothing to back up");
        rewrite(&path, |settings| Ok(without_hooks(settings))).unwrap();
        let backup = std::fs::read_to_string(path.with_extension("json.before-bantou")).unwrap();
        assert!(backup.contains("/opt/bantou hook stop"));
        assert_eq!(serde_json::from_str::<Value>(&std::fs::read_to_string(&path).unwrap()).unwrap(), json!({}));
    }

    #[test]
    fn the_interview_keeps_defaults_and_takes_answers() {
        let answers = "1-5\n8-20\n5=17\n\nmerge\ny\n10\n1-5\n9-17\nn\n\n0\n\n";
        let mut shown = Vec::new();
        let config = interview(&mut answers.as_bytes(), &mut shown, Config::default()).unwrap();
        assert_eq!((config.schedule.days.clone(), config.schedule.start_hour, config.schedule.end_hour), (vec![1, 2, 3, 4, 5], 8, 20));
        assert_eq!(config.schedule.interval_seconds, 120);
        assert_eq!(config.schedule.day_ends, [crate::config::DayEnd { day: 5, end_hour: 17 }]);
        assert_eq!((config.merge.method.as_str(), config.merge.lgtm_counts, config.merge.wait_minutes), ("merge", true, 10));
        assert_eq!((config.merge.window.start_hour, config.merge.window.end_hour), (9, 17));
        assert_eq!((config.reply.approve_github, config.reply.approve_slack), (false, true));
        assert_eq!((config.slack.minutes, config.slack.ping_cooldown_hours), (0, 24));
        // What is written can be read back.
        let text = toml::to_string_pretty(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
        assert!(String::from_utf8(shown).unwrap().contains("Seconds between two reads of GitHub [120]"));
        assert!(interview(&mut "1-9\n".as_bytes(), &mut Vec::new(), Config::default()).is_err());
    }
}
