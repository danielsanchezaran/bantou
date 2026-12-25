//! The tmux layout `bantou up` wants, and the commands that bring a running session to it.
//!
//! Target: a window `desk` with the desk on the left and the monitor's Claude Code on the right
//! (45% wide), and the poller alone in a window `poll`. The planning is a pure function of what
//! tmux reports, so it is tested without tmux. It only moves, splits and renames: it never kills
//! a pane, a window or a process.

/// What runs in a pane, told from the command the pane was started with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Desk,
    Monitor,
    Poller,
    /// A shell or anything else: left where it is.
    Other,
}

/// One pane as `tmux list-panes -s` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pane {
    pub window_id: String,
    pub window_name: String,
    pub pane_id: String,
    pub index: u32,
    pub left: u32,
    pub role: Role,
}

/// The `-F` format `parse_panes` reads.
pub const LIST_FORMAT: &str = "#{window_id}\t#{window_name}\t#{pane_id}\t#{pane_index}\t#{pane_left}\t#{pane_start_command}";

/// Splits a start command into words, honouring single and double quotes (as `quoted` writes them)
/// and backslash escapes (as tmux and the shell write them).
fn words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut started = false;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for c in command.chars() {
        if escaped {
            word.push(c);
            escaped = false;
            continue;
        }
        match (quote, c) {
            (None | Some('"'), '\\') => {
                escaped = true;
                started = true;
            }
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => {
                word.push(c);
                started = true;
            }
        }
    }
    if started {
        words.push(word);
    }
    words
}

/// The role of a pane started with `command`, when the program is `bantou`: `<exe>` alone is the desk, `<exe> monitor ...` the monitor, `<exe> poll` the poller.
pub fn role_of(command: &str) -> Role {
    let command = command.trim();
    // tmux may show the whole command wrapped in double quotes.
    let command = command.strip_prefix('"').and_then(|c| c.strip_suffix('"')).unwrap_or(command);
    let mut words = words(command);
    // A pane may be started through `env NAME=value ... <exe>` or after `NAME=value` words.
    let is_assignment = |word: &String| {
        word.split_once('=').is_some_and(|(name, _)| !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    };
    let skip = usize::from(words.first().is_some_and(|word| word.rsplit('/').next() == Some("env")));
    let assignments = words.iter().skip(skip).take_while(|word| is_assignment(word)).count();
    words.drain(..skip + assignments);
    if words.first().and_then(|exe| exe.rsplit('/').next()) != Some("bantou") {
        return Role::Other;
    }
    match words.get(1).map(String::as_str) {
        None if words.len() == 1 => Role::Desk,
        Some("desk") => Role::Desk,
        Some("monitor") => Role::Monitor,
        Some("poll") => Role::Poller,
        _ => Role::Other,
    }
}

/// Reads the output of `tmux list-panes -s -F LIST_FORMAT`; lines it cannot read are skipped.
pub fn parse_panes(output: &str) -> Vec<Pane> {
    output
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(6, '\t');
            Some(Pane {
                window_id: fields.next()?.to_string(),
                window_name: fields.next()?.to_string(),
                pane_id: fields.next()?.to_string(),
                index: fields.next()?.parse().ok()?,
                left: fields.next()?.parse().ok()?,
                role: role_of(fields.next().unwrap_or("")),
            })
        })
        .collect()
}

fn cmd(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| arg.to_string()).collect()
}

/// The tmux commands (each a list of arguments) that bring `panes` to the target layout.
/// `exe` and `monitor` are the shell commands for a missing desk or monitor; the poller is `exe poll`.
pub fn plan(session: &str, panes: &[Pane], exe: &str, monitor: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let first = |role: Role| panes.iter().find(|pane| pane.role == role);
    let (desk, monitor_pane, poller) = (first(Role::Desk), first(Role::Monitor), first(Role::Poller));
    let in_window =
        |window: &str, except: &[&str]| panes.iter().filter(|p| p.window_id == window && !except.contains(&p.pane_id.as_str())).count();

    // The desk window: the one the desk runs in, or a new one.
    let (desk_window, desk_target) = match desk {
        Some(desk) => {
            if desk.window_name != "desk" {
                out.push(cmd(&["rename-window", "-t", &desk.window_id, "desk"]));
            }
            (desk.window_id.clone(), desk.pane_id.clone())
        }
        None => {
            out.push(cmd(&["new-window", "-d", "-t", &format!("{session}:"), "-n", "desk", exe]));
            (String::new(), format!("{session}:desk"))
        }
    };

    // The monitor beside the desk, 45% wide.
    let mut moved: Vec<&str> = Vec::new();
    match monitor_pane {
        None => out.push(cmd(&["split-window", "-h", "-d", "-l", "45%", "-t", &desk_target, monitor])),
        Some(monitor) if monitor.window_id != desk_window => {
            out.push(cmd(&["join-pane", "-h", "-d", "-l", "45%", "-s", &monitor.pane_id, "-t", &desk_target]));
            moved.push(&monitor.pane_id);
        }
        Some(monitor) => {
            if let Some(desk) = desk {
                if monitor.left <= desk.left {
                    // Stacked, or the monitor on the left: put the desk first and side by side.
                    if monitor.index < desk.index {
                        out.push(cmd(&["swap-pane", "-d", "-s", &monitor.pane_id, "-t", &desk.pane_id]));
                    }
                    out.push(cmd(&["select-layout", "-t", &desk_window, "even-horizontal"]));
                }
            }
            out.push(cmd(&["resize-pane", "-t", &monitor.pane_id, "-x", "45%"]));
        }
    }

    // The poller alone in `poll`.
    match poller {
        None => out.push(cmd(&["new-window", "-d", "-t", &format!("{session}:"), "-n", "poll", &format!("{exe} poll")])),
        Some(poller) => {
            let shared = poller.window_id == desk_window || in_window(&poller.window_id, &moved) > 1;
            if shared {
                out.push(cmd(&["break-pane", "-d", "-s", &poller.pane_id, "-n", "poll"]));
            } else if poller.window_name != "poll" {
                out.push(cmd(&["rename-window", "-t", &poller.window_id, "poll"]));
            }
        }
    }

    // What `up` sets for a fresh session. A click or F2 moves between the desk and the chat, no prefix to learn.
    out.push(cmd(&["set-option", "-t", session, "mouse", "on"]));
    out.push(cmd(&["set-option", "-t", session, "status-right", " F2 or click: desk / chat "]));
    out.push(cmd(&["bind-key", "-n", "F2", "select-pane", "-t", ":.+"]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(window: &str, name: &str, id: &str, index: u32, left: u32, role: Role) -> Pane {
        Pane { window_id: window.into(), window_name: name.into(), pane_id: id.into(), index, left, role }
    }

    fn run(panes: &[Pane]) -> Vec<String> {
        plan("acme", panes, "'/opt/bantou'", "'/opt/bantou' monitor").iter().map(|c| c.join(" ")).collect()
    }

    const OPTIONS: [&str; 3] =
        ["set-option -t acme mouse on", "set-option -t acme status-right  F2 or click: desk / chat ", "bind-key -n F2 select-pane -t :.+"];

    #[test]
    fn roles_come_from_the_start_command() {
        assert_eq!(role_of("'/opt/bantou'"), Role::Desk);
        assert_eq!(role_of("\"'/opt/bantou'\""), Role::Desk);
        assert_eq!(role_of("'/opt/bantou' monitor '--resume'"), Role::Monitor);
        assert_eq!(role_of("'/opt/a b/bantou' poll"), Role::Poller);
        assert_eq!(role_of("\"'/opt/bantou' poll\""), Role::Poller);
        // Wrapped in `env`, with escaped spaces and quotes in the monitor's opening words, as tmux reports a pane.
        assert_eq!(role_of("\"env PATH=/usr/bin:/bin /opt/bantou \""), Role::Desk);
        assert_eq!(role_of("\"env PATH=/usr/bin:/bin /opt/bantou monitor --resume abc some\\\\ words\\\\ \\\\'q\\\\'\""), Role::Monitor);
        assert_eq!(role_of("FOO=1 BAR=2 /opt/bantou poll"), Role::Poller);
        assert_eq!(role_of("env FOO=1 vim poll"), Role::Other);
        assert_eq!(role_of(""), Role::Other);
        assert_eq!(role_of("/bin/bash"), Role::Other);
        assert_eq!(role_of("vim notes.txt"), Role::Other);
        assert_eq!(role_of("vim poll"), Role::Other);
    }

    #[test]
    fn panes_are_parsed() {
        let text = "@1\tdesk\t%1\t0\t0\t'/opt/bantou'\n@1\tdesk\t%2\t1\t55\t'/opt/bantou' monitor\nbad line\n@2\tzsh\t%3\t0\t0\t\n";
        let panes = parse_panes(text);
        assert_eq!(panes.len(), 3);
        assert_eq!(panes[1], pane("@1", "desk", "%2", 1, 55, Role::Monitor));
        assert_eq!(panes[2].role, Role::Other);
    }

    #[test]
    fn a_session_already_in_shape_only_gets_its_options() {
        let panes = [
            pane("@1", "desk", "%1", 0, 0, Role::Desk),
            pane("@1", "desk", "%2", 1, 55, Role::Monitor),
            pane("@2", "poll", "%3", 0, 0, Role::Poller),
        ];
        let mut want = vec!["resize-pane -t %2 -x 45%".to_string()];
        want.extend(OPTIONS.map(String::from));
        assert_eq!(run(&panes), want);
    }

    #[test]
    fn the_monitor_in_its_own_window_is_joined_beside_the_desk() {
        let panes = [
            pane("@1", "desk", "%1", 0, 0, Role::Desk),
            pane("@2", "chat", "%2", 0, 0, Role::Monitor),
            pane("@3", "poller", "%3", 0, 0, Role::Poller),
        ];
        let got = run(&panes);
        assert_eq!(got[0], "join-pane -h -d -l 45% -s %2 -t %1");
        assert_eq!(got[1], "rename-window -t @3 poll");
        assert_eq!(got.len(), 2 + 3);
    }

    #[test]
    fn the_poller_in_the_desk_window_is_broken_out() {
        let panes = [
            pane("@1", "desk", "%1", 0, 0, Role::Desk),
            pane("@1", "desk", "%2", 1, 55, Role::Monitor),
            pane("@1", "desk", "%3", 2, 55, Role::Poller),
        ];
        let got = run(&panes);
        assert!(got.contains(&"break-pane -d -s %3 -n poll".to_string()));
        assert!(!got.iter().any(|c| c.starts_with("rename-window")));
    }

    #[test]
    fn the_poller_that_shares_the_monitors_window_is_only_renamed_once_the_monitor_left() {
        let panes = [
            pane("@1", "desk", "%1", 0, 0, Role::Desk),
            pane("@2", "x", "%2", 0, 0, Role::Monitor),
            pane("@2", "x", "%3", 1, 40, Role::Poller),
        ];
        let got = run(&panes);
        assert_eq!(got[0], "join-pane -h -d -l 45% -s %2 -t %1");
        assert_eq!(got[1], "rename-window -t @2 poll");
        // With a third pane there, the poller is broken out instead.
        let mut panes = panes.to_vec();
        panes.push(pane("@2", "x", "%4", 2, 40, Role::Other));
        assert_eq!(run(&panes)[1], "break-pane -d -s %3 -n poll");
    }

    #[test]
    fn a_stacked_monitor_is_put_side_by_side() {
        let panes = [
            pane("@1", "desk", "%1", 0, 0, Role::Desk),
            pane("@1", "desk", "%2", 1, 0, Role::Monitor),
            pane("@2", "poll", "%3", 0, 0, Role::Poller),
        ];
        assert_eq!(run(&panes)[..2], ["select-layout -t @1 even-horizontal", "resize-pane -t %2 -x 45%"]);
    }

    #[test]
    fn a_monitor_on_the_left_swaps_with_the_desk() {
        let panes = [
            pane("@1", "desk", "%2", 0, 0, Role::Monitor),
            pane("@1", "desk", "%1", 1, 40, Role::Desk),
            pane("@2", "poll", "%3", 0, 0, Role::Poller),
        ];
        assert_eq!(run(&panes)[0], "swap-pane -d -s %2 -t %1");
    }

    #[test]
    fn a_window_with_the_desk_is_renamed_and_missing_parts_are_started() {
        let panes = [pane("@1", "main", "%1", 0, 0, Role::Desk)];
        let got = run(&panes);
        assert_eq!(got[0], "rename-window -t @1 desk");
        assert_eq!(got[1], "split-window -h -d -l 45% -t %1 '/opt/bantou' monitor");
        assert_eq!(got[2], "new-window -d -t acme: -n poll '/opt/bantou' poll");
    }

    #[test]
    fn nothing_running_gets_all_three() {
        let got = run(&[pane("@1", "zsh", "%1", 0, 0, Role::Other)]);
        assert_eq!(got[0], "new-window -d -t acme: -n desk '/opt/bantou'");
        assert_eq!(got[1], "split-window -h -d -l 45% -t acme:desk '/opt/bantou' monitor");
        assert_eq!(got[2], "new-window -d -t acme: -n poll '/opt/bantou' poll");
    }

    #[test]
    fn no_plan_ever_kills_anything() {
        let panes = [
            pane("@1", "a", "%1", 0, 0, Role::Monitor),
            pane("@1", "a", "%2", 1, 0, Role::Poller),
            pane("@2", "b", "%3", 0, 0, Role::Desk),
            pane("@2", "b", "%4", 1, 0, Role::Other),
        ];
        for command in plan("acme", &panes, "e", "e monitor") {
            assert!(!command[0].starts_with("kill-"), "{command:?}");
            assert!(!command.iter().any(|a| a == "respawn-pane" || a == "-k"), "{command:?}");
        }
    }
}
