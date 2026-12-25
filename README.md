# bantou

bantou is a canvas that Claude, or another agent, uses to show you, in a lasting way, what you need
to handle on your pull requests and your reviews, and a channel for you to answer it. The agent does
all the judging; the desk only shows and relays. Everything below is guidance on using it, not a
required process.

![The desk as `bantou up` opens it: the board of pull requests with the agent's summary and the conversation about the selected one, and the monitor's chat beside it](docs/images/board.png)

![The inbox beside the monitor's chat: what waits for your decision, answered with a key](docs/images/inbox.png)

*Sample data from the built-in walkthrough; nothing real is shown. The monitor's chat is a staged exchange about the sample pull requests.*

番頭 (bantou): the head clerk who runs the shop for the owner and brings them only what needs
deciding.

A terminal desk for following pull requests with Claude Code or Codex CLI. One session, the
**monitor**, shows you what needs your attention and carries your words to the sessions that
own the work. It leaves code changes to those sessions.

```
┌ bantou ────────────────────────────┐┌ Needs you (1) ──────────────┐┌ claude ──────────────┐
│ Groups │ To review │ Stale │ Activity││◆ MERGE  Merge widgets#12?   ││                      │
│ ▾ ● search rewrite 3 ◆1 •2          │└─────────────────────────────┘│ > fix it             │
│   ✔ ? widgets#12  Index by token    │┌ widgets#12 ─────────────────┐│                      │
│   ● ? widgets#13 ⇄ Query planner    ││ session widgets-14f2        ││ Sent to widgets-14f2 │
│   ● A gears#7 ▲2  Pin the new index ││ ⚖ merge after the release   ││ as a fix task.       │
└─────────────────────────────────────┘└─────────────────────────────┘└──────────────────────┘
```

This repository contains no organization-specific content. Repositories, people, channels, review
rules and policies are configured outside it.

## What it does

- **Board.** Pull requests in groups, in merge order, each with one coloured light. Tabs for your
  groups, the pull requests you are asked to review, the stale ones and the activity feed.
- **Inbox.** Everything that needs you is one list: decisions, posts to approve, merge questions,
  questions across pull requests. You answer with a key.
- **Chat.** The monitor runs `claude` or `codex` beside the board, with tools that read
  and write the desk. Say "this" and it knows what you have selected.
- **Sessions.** Hooks register every Claude Code session. The session that runs `gh pr create`
  owns the pull request; "fix it" goes to that session as a task, and a task is a thread, so
  questions go back and forth. Sessions that depend on a pull request are told when it merges or
  changes.
- **Slack.** The monitor reads Slack through its own connector; threads that name a watched pull
  request are tied to it, and decisions are kept with their words.
- **Work before a pull request.** `bantou work set "<title>" --branch B --group G --job ID:state` shows what a session works on, with its cluster jobs, on the board until it becomes a pull request.
- **Reviewers.** Ask the monitor for a review and it starts a cheap, headless, read-only Claude for that pull request, which stays alive for follow-ups; you only ever talk to the monitor.
- **Rest.** Working hours in `config.toml`, and `bantou rest --until "Mon 08:57"`: while the monitor rests it is asked nothing and posts nothing; what comes in waits and is delivered once at the end.
- **Merging and reviews.** Per pull request: you merge, the desk asks you, or the monitor merges
  when it is ready. Reviews follow the repository's own rule files, or `rules/default.md`.

The poller, the board, the merge questions and the notices use no model. The design, with the
reasons, is in [docs/design.md](docs/design.md); what was asked for and where it stands is in
[docs/requirements.md](docs/requirements.md). How to work with it day to day is in
[docs/workflow.md](docs/workflow.md); `bantou guide` prints it, and the monitor answers "how do I
use this?" from it.

## Marks

| Mark | Meaning |
|---|---|
| green `●` | open, checks green |
| bright green `✔` | ready to merge |
| yellow `●` | checks running |
| red `●` | a check failed, it conflicts, or changes are requested |
| grey `○` | draft |
| purple `◐` / `●` | being merged / merged |
| orange `◆n` | n things need you |
| blue `•n` | n events you have not seen |
| yellow `⇢` / cyan `⇄` | a task is with a session: not read yet / in work |
| yellow `▲n` | n review points not settled |
| red `◷←5h` / yellow `◷→3d` | stale: your turn for 5 hours / theirs for 3 days |
| `M` `?` `A` | merge mode: manual, ask, auto |

## Start

Needs:

- Rust, to build it.
- The GitHub CLI `gh`, logged in (`gh auth login`). The poller reads GitHub through it, and the
  monitor merges and comments through it, with your account's rights.
- A signed-in Claude Code (default) or [Codex CLI](#codex-as-monitor) for the monitor.
- For Slack: Claude's Slack connector, connected to your workspace (claude.ai, Settings,
  Connectors). bantou has no Slack token of its own: the monitor reads and posts through the
  connector. Without it, the desk works without Slack.

```sh
cargo install --path .
bantou init          # a few questions: schedule, merge rules, approvals, Slack
bantou install       # adds the hooks to Claude Code's user settings (bantou uninstall removes them)
bantou desk --chat   # one window: the board, the inbox, the monitor's Claude Code, and the poller
```

`F2` moves the keys between the board and the monitor. Arguments after `--` go to the selected program, for
example `bantou desk --chat -- --resume`. `bantou up` opens the same three parts as tmux panes
instead, for those who prefer tmux. Run on a session that already exists, it repairs it instead of only attaching: the desk and the monitor side by side in the window `desk` (the monitor 45% wide), the poller alone in the window `poll`, mouse on, and the status line and F2 as for a new session. It moves panes and starts what is missing; it never kills a process or a Claude session.

With Claude Code, try `bantou --dry-run desk --chat`. The monitor then
changes nothing outside the desk: a merge, a comment, a push or a Slack post is stopped and
recorded, and `bantou tried` lists what it would have done. Point `BANTOU_DB` and
`BANTOU_CONFIG_DIR` at a scratch folder to keep the trial out of your real store.

`bantou up` asks the same questions first when `config.toml` is missing, it creates the tmux session for the first time, and it runs in a terminal. Anything else (`bantou`, `bantou desk`, a desk restarted in the running session) never asks: it prints one line saying the defaults are used, and `bantou init` asks the questions.

`bantou init` writes `~/.config/bantou/config.toml`; the store is
`~/.local/share/bantou/bantou.db`. Pull requests you opened and reviews requested from you are
found by the poller. Others are added by hand or by the monitor:

```sh
bantou pr add owner/name#12 owner/name#13 --group "search rewrite"
bantou edge owner/name#12 merge_before owner/name#13
```

## Keys

| Key | Does |
|---|---|
| `↑` `↓` | move |
| `←` `→`, `1`–`4` | change tab |
| `Enter` | fold a group, or mark a pull request's events as seen |
| `m` | change the merge mode of the selected pull request |
| `i` | go to the inbox and back |
| `F2` | go to the monitor and back (`c` also goes there); there, Shift+PageUp / PageDown scroll |
| `1`–`9`, `t`, `x` | in the inbox: choose an answer, type one, drop the item |
| `q` | quit |

## Codex as monitor

With a signed-in Codex CLI supporting `--no-daemon` (tested with 0.168.0), run **one** of these
after building bantou. The monitor needs no global hook install.

```sh
bantou desk --chat --agent codex       # embedded chat and poller
bantou up --agent codex                # same desk in tmux
bantou monitor --agent codex           # monitor alone for an existing desk
```

Select a PR, switch to the monitor with F2 and ask "What's blocking this PR?" or "Watch the desk for five minutes and draft replies
only." The poller keeps running while Codex is idle. Codex reads changes on your next prompt or
during an active watch. Each wait lasts up to 45 seconds and continuing a watch uses model turns.
Use the same agent and dry-run mode when reattaching with `up`.

bantou supplies its MCP server, a read-only shell sandbox and `developer_instructions` for this
invocation. These overrides apply to this session and leave your Codex configuration files intact.
Your other configured tools may still perform writes. The Claude write guards do not run in
Codex, so `--dry-run` with Codex exits before launch. Use `bantou desk` for the board alone.

Limits of a Codex monitor:

- **No Slack.** Reading and posting on Slack goes through Claude's Slack connector, which Codex does not have.
- **No `--dry-run`.** It needs Claude Code's write guards; with `--agent codex` it exits before launch.
- **No headless reviewers.** `ask_reviewer` starts Claude Code; the Codex monitor asks before trying it.
- **Nothing wakes it while idle.** Claude's monitor is woken by a background `bantou wait`; Codex works in
  turns. During a watch, `wait_for_changes` returns ready for new changes, and also for a scheduled post that
  is due (`send_at`) or the start of the watch hours; `get_changes` then carries it as `clock`.
  Otherwise it catches up on your next prompt.
- **It asks per tool.** Codex asks before each bantou tool call; choose "Allow for this session" once per tool.
- It never posts without your go: the exception Claude's monitor has for fix replies on your own pull
  requests is part of the Claude-only rules.

## Codex and other agents

For **developer sessions**, Codex reads the same hook format as Claude Code.
`bantou install --codex` adds the desk's hooks to
`~/.codex/hooks.json` (`bantou uninstall --codex` removes them); Codex runs them only after you
trust them in `/hooks`. A Codex session is then told its name on the desk when it starts, and its
turn does not end while a task waits for it. It uses the commands of a developer session, with
`BANTOU_SESSION=<its name>` in their environment. A line for the project's AGENTS.md:

```text
You work with a bantou desk. Its hooks tell you your name on the desk and when a task waits for
you; follow what they say. Never post on GitHub or Slack yourself: replies go back with
`bantou task reply`, and the monitor posts them.
```

An agent without hooks joins by hand with `bantou join <name>` and sets `BANTOU_SESSION=<name>`.
Nothing tells it when a task arrives, so it runs `bantou task list` before and after each piece of
work. An idle session, with or without hooks, reads nothing until it is given work; a task with no
answer for 15 minutes is named to the monitor.

## In a developer session

A session with the hooks needs nothing else. When a task arrives it is told, and it uses:

```sh
bantou task list                      # read what waits
bantou task reply 12 "which rule?"    # answer or ask back; --done closes the task
                                      # on a closed task the text is only recorded in its thread
bantou task new --pr owner/name#12 "why is the cache keyed by path?"   # ask the owner
bantou note owner/name#12 "blocked on the pin"                          # tell the monitor a fact
bantou pr own owner/name#12           # take over a pull request opened elsewhere
bantou pr follow owner/name#9         # be told when it merges or changes
```

## Contributing

Pull requests are welcome. Please do not push to `master`: work on a branch and open a pull request;
the maintainer reviews and merges it.

## Development

`cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass; CI runs
them on every push and pull request. To run the first two before each commit:
`git config core.hooksPath .githooks`.

## Warning

bantou and its monitor act with your own accounts and rights: they can merge pull requests and post
on GitHub and Slack as you. Review what they do, keep the default of asking before every post and
merge unless you have chosen otherwise, and try `--dry-run` first with Claude Code. The software is
provided as is, without warranty; see the license.

## License

Apache License 2.0; see [LICENSE](LICENSE).
