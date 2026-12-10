# bantou

番頭 (bantou): the head clerk who runs the shop for the owner and brings them only what needs
deciding.

A terminal desk for following pull requests with Claude Code. One Claude Code session, the
**monitor**, is the middleman between you and everything else: it shows you what needs you and
carries your words to the sessions that own the work. It never writes code itself.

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
- **Chat.** The monitor is the unmodified `claude` program beside the board, with tools that read
  and write the desk. Say "this" and it knows what you have selected.
- **Sessions.** Hooks register every Claude Code session. The session that runs `gh pr create`
  owns the pull request; "fix it" goes to that session as a task, and a task is a thread, so
  questions go back and forth. Sessions that depend on a pull request are told when it merges or
  changes.
- **Slack.** The monitor reads Slack through its own connector; threads that name a watched pull
  request are tied to it, and decisions are kept with their words.
- **Merging and reviews.** Per pull request: you merge, the desk asks you, or the monitor merges
  when it is ready. Reviews follow the repository's own rule files, or `rules/default.md`.

The poller, the board, the merge questions and the notices use no model. The design, with the
reasons, is in [docs/design.md](docs/design.md); what was asked for and where it stands is in
[docs/requirements.md](docs/requirements.md).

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

Needs: Rust, the GitHub CLI `gh` (logged in) and Claude Code.

```sh
cargo install --path .
bantou init          # a few questions: schedule, merge rules, approvals, Slack
bantou install       # adds the hooks to Claude Code's user settings (bantou uninstall removes them)
bantou desk --chat   # one window: the board, the inbox, the monitor's Claude Code, and the poller
```

`F2` moves the keys between the board and Claude Code. Arguments after `--` go to `claude`, for
example `bantou desk --chat -- --resume`. `bantou up` opens the same three parts as tmux panes
instead, for those who prefer tmux.

To try it without consequences, add `--dry-run`: `bantou --dry-run desk --chat`. The monitor then
changes nothing outside the desk: a merge, a comment, a push or a Slack post is stopped and
recorded, and `bantou tried` lists what it would have done. Point `BANTOU_DB` and
`BANTOU_CONFIG_DIR` at a scratch folder to keep the trial out of your real store.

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
| `F2` | go to Claude Code and back (`c` also goes there); there, Shift+PageUp / PageDown scroll |
| `1`–`9`, `t`, `x` | in the inbox: choose an answer, type one, drop the item |
| `q` | quit |

## In a developer session

A session with the hooks needs nothing else. When a task arrives it is told, and it uses:

```sh
bantou task list                      # read what waits
bantou task reply 12 "which rule?"    # answer or ask back; --done closes the task
bantou task new --pr owner/name#12 "why is the cache keyed by path?"   # ask the owner
bantou note owner/name#12 "blocked on the pin"                          # tell the monitor a fact
bantou pr own owner/name#12           # take over a pull request opened elsewhere
bantou pr follow owner/name#9         # be told when it merges or changes
```
