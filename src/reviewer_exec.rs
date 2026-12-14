//! What a reviewer may run, and only through here.
//!
//! A reviewer has no shell. When `[reviewer.exec]` is enabled it may call `bantou reviewer-exec` to run
//! a command in the snapshot of its pull request (`head/`) or of its base (`base/`), and `bantou
//! reviewer-job` to submit, read and tail cluster jobs. Both read the reviewer's id from the
//! environment and enforce the limits of the config: a memory guard in front of every command, a time
//! limit per command and in all, the GPU hidden from the process, no credentials in its environment, a
//! cap on jobs, job ids recorded on the desk. The word list that refuses `git push`, `gh`, `ssh` and
//! the like is a best effort, not a sandbox: a pull request's tests are its own code.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rusqlite::params;

use crate::config::{Config, Exec};
use crate::model::PrRef;
use crate::reviewer::scratch;
use crate::store::Store;

/// The environment variable that tells the wrappers which reviewer calls them.
pub const ENV_ID: &str = "BANTOU_REVIEWER";

/// Environment a command must not see: credentials.
const SCRUBBED: &[&str] = &["GH_TOKEN", "GITHUB_TOKEN", "GH_ENTERPRISE_TOKEN", "SSH_AUTH_SOCK", "ANTHROPIC_API_KEY", "SLACK_TOKEN"];

/// The word in `command` that is not allowed, if any.
pub fn denied<'a>(exec: &'a Exec, command: &[String]) -> Option<&'a str> {
    let words: Vec<&str> =
        command.iter().flat_map(|part| part.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == '.'))).collect();
    exec.deny.iter().map(String::as_str).find(|word| words.contains(word))
}

struct Active {
    id: String,
    pr: PrRef,
    dir: std::path::PathBuf,
    used: i64,
}

fn active(store: &Store, config: &Config) -> Result<Active> {
    anyhow::ensure!(config.reviewer.exec.enabled, "running commands is off: set `enabled = true` under [reviewer.exec] in config.toml");
    let id = std::env::var(ENV_ID).ok().filter(|id| !id.is_empty()).context("this command is for a reviewer started by the desk")?;
    let (row, ended) = store.reviewer_by_id(&id)?.context("there is no such reviewer")?;
    anyhow::ensure!(!ended, "this reviewer has ended");
    let used: i64 = store.conn.query_row("SELECT exec_seconds FROM reviewer WHERE id = ?1", params![id], |row| row.get(0))?;
    Ok(Active { id: id.clone(), pr: PrRef::parse(&row.pr)?, dir: scratch(&id)?, used })
}

/// The last `bytes` of `text`, on a character.
fn tail(text: &str, bytes: usize) -> String {
    if text.len() <= bytes {
        return text.to_string();
    }
    let mut start = text.len() - bytes;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("[... {start} bytes cut ...]\n{}", &text[start..])
}

fn read_all(mut pipe: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).to_string()
    })
}

/// Runs `command` in `head/` or `base/` under the guard and the limits; returns its exit status.
pub fn exec(store: &Store, config: &Config, which: &str, command: &[String]) -> Result<i32> {
    let exec = &config.reviewer.exec;
    let reviewer = active(store, config)?;
    anyhow::ensure!(["head", "base"].contains(&which), "run in `head` or `base`");
    let folder = reviewer.dir.join(which);
    anyhow::ensure!(folder.is_dir(), "there is no {which}/ snapshot for this reviewer");
    if let Some(word) = denied(exec, command) {
        bail!("`{word}` is not allowed here: nothing is posted, pushed or fetched from a reviewer's commands");
    }
    let left = exec.total_seconds as i64 - reviewer.used;
    anyhow::ensure!(left > 0, "this reviewer has used its {} seconds of commands", exec.total_seconds);
    let limit = Duration::from_secs((exec.command_seconds as i64).min(left).max(1) as u64);
    let mut parts: Vec<&String> = exec.guard.iter().chain(command.iter()).collect();
    let program = parts.remove(0);
    let mut child = Command::new(program);
    child.args(parts).current_dir(&folder).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for name in SCRUBBED {
        child.env_remove(name);
    }
    // The workstation's GPU must never be used.
    child
        .env("CUDA_VISIBLE_DEVICES", "")
        .env("NVIDIA_VISIBLE_DEVICES", "void")
        .env("HIP_VISIBLE_DEVICES", "")
        .env("ROCR_VISIBLE_DEVICES", "");
    let started = Instant::now();
    let mut child = child.spawn().with_context(|| format!("could not run `{program}`"))?;
    let out_reader = read_all(child.stdout.take().context("no output")?);
    let err_reader = read_all(child.stderr.take().context("no output")?);
    let mut timed_out = false;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            timed_out = true;
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let (stdout, stderr) = (out_reader.join().unwrap_or_default(), err_reader.join().unwrap_or_default());
    let seconds = started.elapsed().as_secs();
    store
        .conn
        .execute("UPDATE reviewer SET exec_seconds = exec_seconds + ?2 WHERE id = ?1", params![reviewer.id, seconds.max(1) as i64])?;
    let mut shown = std::io::stdout();
    write!(shown, "{}", tail(&stdout, 12_000))?;
    if !stderr.is_empty() {
        write!(shown, "\n[stderr]\n{}", tail(&stderr, 6_000))?;
    }
    let code = status.code().unwrap_or(-1);
    if timed_out {
        writeln!(shown, "\n[stopped after {} seconds]", limit.as_secs())?;
    }
    writeln!(shown, "\n[exit status {code}, {seconds} s; {} s of {} left]", (left - seconds as i64).max(0), exec.total_seconds)?;
    Ok(if timed_out { 124 } else { code })
}

fn ssh(exec: &Exec, remote: &str, input: Option<&str>) -> Result<String> {
    anyhow::ensure!(!exec.cluster_host.is_empty(), "no cluster is configured: set `cluster_host` under [reviewer.exec]");
    anyhow::ensure!(
        !exec.cluster_host.starts_with('-') && exec.cluster_host.chars().all(|c| c.is_alphanumeric() || "-_.@".contains(c)),
        "`cluster_host` must be a plain ssh name"
    );
    let mut child = Command::new(&exec.ssh)
        .args(["-o", "BatchMode=yes", &exec.cluster_host, remote])
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("could not run `{}`", exec.ssh))?;
    if let (Some(text), Some(mut stdin)) = (input, child.stdin.take()) {
        stdin.write_all(text.as_bytes())?;
    }
    let output = child.wait_with_output()?;
    anyhow::ensure!(output.status.success(), "the cluster said: {}", String::from_utf8_lossy(&output.stderr).trim());
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

/// `submit <script>`, `status <job>`, `log <job>` on the cluster, for the jobs this reviewer submitted.
pub fn job(store: &Store, config: &Config, action: &str, target: &str, lines: u32) -> Result<String> {
    let exec = &config.reviewer.exec;
    let reviewer = active(store, config)?;
    let count = |job: Option<&str>| -> Result<i64> {
        Ok(store.conn.query_row(
            "SELECT COUNT(*) FROM reviewer_job WHERE reviewer_id = ?1 AND (?2 IS NULL OR job = ?2)",
            params![reviewer.id, job],
            |row| row.get(0),
        )?)
    };
    let recorded = |job: &str| -> Result<()> {
        anyhow::ensure!(!job.is_empty() && job.chars().all(|c| c.is_ascii_digit()), "`{job}` is not a job number");
        anyhow::ensure!(count(Some(job))? > 0, "job {job} was not submitted by this reviewer");
        Ok(())
    };
    match action {
        "submit" => {
            let path = std::fs::canonicalize(target).with_context(|| format!("no script at {target}"))?;
            anyhow::ensure!(path.starts_with(std::fs::canonicalize(&reviewer.dir)?), "the script must be inside your own folder");
            let submitted = count(None)?;
            anyhow::ensure!(submitted < i64::from(exec.jobs_max), "this reviewer has submitted its {} jobs", exec.jobs_max);
            let script = std::fs::read_to_string(&path)?;
            // The job's output goes to a known file, so `log` needs no path from anybody.
            let options = exec.submit_options.join(" ");
            let answer = ssh(exec, &format!("sbatch --parsable {options} --output=bantou-reviewer-%j.out"), Some(&script))?;
            let job = answer.trim().split(';').next().unwrap_or_default().to_string();
            anyhow::ensure!(!job.is_empty() && job.chars().all(|c| c.is_ascii_digit()), "no job number came back: {}", answer.trim());
            let now = crate::poller::now();
            store.conn.execute(
                "INSERT INTO reviewer_job (reviewer_id, job, submitted_at, script) VALUES (?1, ?2, ?3, ?4)",
                params![reviewer.id, job, now, path.file_name().unwrap_or_default().to_string_lossy()],
            )?;
            store.add_note(
                &reviewer.pr.to_string(),
                &format!("reviewer {} submitted cluster job {job}", &reviewer.id[..4]),
                "desk",
                &now,
            )?;
            Ok(format!("submitted job {job} ({} of {} jobs); read its output with `log {job}`\n", submitted + 1, exec.jobs_max))
        }
        "status" => {
            recorded(target)?;
            ssh(exec, &format!("sacct -j {target} --format=JobID,State,Elapsed,ExitCode,NodeList -P"), None)
        }
        "log" => {
            recorded(target)?;
            ssh(exec, &format!("tail -n {} bantou-reviewer-{target}.out", lines.clamp(1, 500)), None)
        }
        other => bail!("`{other}` is not submit, status or log"),
    }
}

/// What a reviewer is told about running things when it is allowed to; empty when it is not.
pub fn instructions(config: &Config, bin: &str) -> String {
    let exec = &config.reviewer.exec;
    if !exec.enabled {
        return String::new();
    }
    let cluster = if exec.cluster_host.is_empty() {
        "There is no cluster: do not claim GPU timings.".to_string()
    } else {
        format!(
            "GPU work happens only as cluster jobs: write a job script under your folder following the repository's job rules (read them in `head/`), then `{bin} reviewer-job submit <script>` (at most {} jobs), `{bin} reviewer-job status <job>` and `{bin} reviewer-job log <job>`. The desk records every job id. Time the branch and its base the same way and report a branch-versus-base table.",
            exec.jobs_max
        )
    };
    format!(
        "\n\n# Running things\nYou may run the repository's tests, only through `{bin} reviewer-exec head -- <command>` (in `head/`) or `{bin} reviewer-exec base -- <command>` (in `base/`, the base branch). Commands run on CPU, with a memory limit and a time limit ({} s each, {} s in all); the workstation's GPU is hidden and must never be used. Make a virtual environment inside `head/` or `base/` if the tests need packages. Nothing is posted, pushed or fetched through these commands. {cluster} Report what you ran and what it showed.",
        exec.command_seconds, exec.total_seconds
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;
    use std::os::unix::fs::PermissionsExt;

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn commands_that_post_push_or_reach_out_are_refused() {
        let exec = Exec::default();
        assert_eq!(denied(&exec, &words("python -m pytest -q")), None);
        assert_eq!(denied(&exec, &words("git push origin HEAD")), Some("push"));
        assert_eq!(denied(&exec, &words("sh -c 'gh pr merge 3'")), Some("gh"));
        assert_eq!(denied(&exec, &words("curl http://x")), Some("curl"));
        assert_eq!(denied(&exec, &["sh".into(), "-c".into(), "ssh host; ls".into()]), Some("ssh"));
        assert_eq!(denied(&exec, &words("pytest tests/test_ghost.py")), None, "a word inside another is fine");
    }

    #[test]
    fn the_tail_of_long_output_is_kept() {
        assert_eq!(tail("abc", 10), "abc");
        assert!(tail("0123456789", 4).ends_with("6789") && tail("0123456789", 4).contains("cut"));
    }

    /// The wrappers, with a fake ssh: a command in the snapshot, the time limits, jobs and their cap.
    #[test]
    fn a_reviewer_runs_commands_in_its_snapshot_within_its_limits_and_submits_a_capped_number_of_jobs() {
        let folder = tempfile::tempdir().unwrap();
        std::env::set_var("BANTOU_REVIEWERS_DIR", std::env::temp_dir().join(format!("bantou-reviewers-test-{}", std::process::id())));
        let store = sample_store();
        let ssh_path = folder.path().join("ssh");
        std::fs::write(
            &ssh_path,
            "#!/bin/sh\ncase \"$*\" in\n *--parsable*) cat >/dev/null; echo \"4$$\" ;;\n *sacct*) echo 'JobID|State'; echo 'x|COMPLETED' ;;\n *tail*) echo 'epoch time 1.5 s' ;;\n *) exit 1 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut config = Config::default();
        config.reviewer.exec = Exec {
            enabled: true,
            guard: vec![],
            cluster_host: "cluster".into(),
            ssh: ssh_path.to_string_lossy().to_string(),
            jobs_max: 2,
            total_seconds: 30,
            command_seconds: 5,
            ..Exec::default()
        };
        let pr = PrRef::parse("acme/widgets#1").unwrap();
        let (id, _) = crate::reviewer::ask(&store, &config, &pr, "review", "2030-01-01T00:00:00Z").unwrap();
        let work = scratch(&id).unwrap();
        std::fs::create_dir_all(work.join("head")).unwrap();
        std::fs::write(work.join("head/test.sh"), "echo ran in $(basename $PWD); echo gpu=[$CUDA_VISIBLE_DEVICES]; test -z \"$GH_TOKEN\"")
            .unwrap();
        std::env::set_var(ENV_ID, &id);
        std::env::set_var("GH_TOKEN", "secret");
        // The command runs in head/, sees no GPU and no token, and is timed.
        assert_eq!(exec(&store, &config, "head", &words("sh test.sh")).unwrap(), 0);
        assert!(exec(&store, &config, "base", &words("true")).is_err(), "no base snapshot");
        assert!(exec(&store, &config, "head", &words("git push")).is_err());
        assert!(exec(&store, &config, "elsewhere", &words("true")).is_err());
        // One command is stopped at its limit.
        let mut slow = config.clone();
        slow.reviewer.exec.command_seconds = 1;
        assert_eq!(exec(&store, &slow, "head", &words("sleep 20")).unwrap(), 124);
        // Jobs: the script must be the reviewer's own, the number is capped, and ids are recorded on the desk.
        let script = work.join("job.sh");
        std::fs::write(&script, "#!/bin/sh\necho timing\n").unwrap();
        assert!(job(&store, &config, "submit", "/etc/hostname", 80).is_err(), "not the reviewer's own file");
        let first = job(&store, &config, "submit", &script.to_string_lossy(), 80).unwrap();
        assert!(first.contains("submitted job 4") && first.contains("1 of 2"), "{first}");
        let number = first.split_whitespace().nth(2).unwrap().to_string();
        assert!(job(&store, &config, "status", &number, 80).unwrap().contains("COMPLETED"));
        assert!(job(&store, &config, "log", &number, 80).unwrap().contains("epoch time"));
        assert!(job(&store, &config, "log", "999", 80).is_err(), "not this reviewer's job");
        assert!(job(&store, &config, "status", "1; rm -rf /", 80).is_err());
        assert!(store.notes("acme/widgets#1").unwrap().iter().any(|(_, _, text)| text.contains(&format!("job {number}"))));
        // The second job is allowed, the third is not.
        std::thread::sleep(Duration::from_millis(5));
        job(&store, &config, "submit", &script.to_string_lossy(), 80).unwrap();
        let third = job(&store, &config, "submit", &script.to_string_lossy(), 80).unwrap_err().to_string();
        assert!(third.contains("submitted its 2 jobs"), "{third}");
        // Off by default, and with no cluster there are no jobs.
        assert!(exec(&store, &Config::default(), "head", &words("true")).is_err());
        let mut no_cluster = config.clone();
        no_cluster.reviewer.exec.cluster_host = String::new();
        assert!(job(&store, &no_cluster, "status", &number, 80).is_err());
        // The time of all commands together is limited.
        let mut spent = config.clone();
        spent.reviewer.exec.total_seconds = 1;
        assert!(exec(&store, &spent, "head", &words("true")).is_err());
        std::env::remove_var(ENV_ID);
        std::env::remove_var("GH_TOKEN");
    }

    #[test]
    fn the_instructions_exist_only_when_running_is_on() {
        assert_eq!(instructions(&Config::default(), "/bin/bantou"), "");
        let mut config = Config::default();
        config.reviewer.exec.enabled = true;
        let text = instructions(&config, "/bin/bantou");
        assert!(text.contains("reviewer-exec head") && text.contains("never be used") && text.contains("no cluster"), "{text}");
        config.reviewer.exec.cluster_host = "cluster".into();
        assert!(instructions(&config, "/bin/bantou").contains("reviewer-job submit"));
    }
}
