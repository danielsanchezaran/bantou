# Requirements and milestones

The user's requests, in the order given, each with the milestone that delivers it. Every milestone
ends with a check of this list and a commit. Status: `open`, `done (Mn)`, or `partly (Mn): what is
left`.

## Assumptions

- The user's GitHub CLI `gh` is logged in; the poller and the monitor act with the user's GitHub rights.
- The monitor is an unmodified Claude Code with Claude's Slack connector; bantou holds no Slack token.
- Developer sessions are Claude Code sessions with bantou's hooks, or other agents (Codex) that join
  by name with `bantou join` and check for tasks themselves.

## Requests

| Id | Request | Milestone | Status |
|---|---|---|---|
| R1 | A tool usable inside an organization, in a new repository that holds no company content | M0 | done (M0) |
| R2 | A dashboard in TUI form | M2 | done (M2) |
| R3 | PRs grouped semantically (the sets that sessions handle today) | M1, M2 | done (M3): groups made by command or arranged by the agent with `set_groups`, at once, and rearranged whenever the user asks |
| R4 | A separate tab for PRs the user is asked to review | M2 | done (M2) |
| R5 | No webhooks; polling only | M1 | done (M1) |
| R6 | See quickly whether things changed | M2 | done (M2): blue count per PR and per group, cleared on open |
| R7 | See quickly whether Claude needs the user's input; nothing gets missed | M3 | done (M3): "Needs you" pane, orange mark on the pull request and its group, answered by key; an answer stays listed until its item is closed |
| R8 | PR chains and merge order | M1, M2 | partly (M2): members shown in merge order, open predecessors block "ready"; a check that a pinned commit contains the base's pin is not built |
| R9 | A space for meta questions across PRs (merge order, cross-PR decisions) | M3 | done (M3): inbox items of kind `meta` and `decide`, attached to a group or to several pull requests |
| R10 | Embedded Claude conversation; the real Claude Code, no other harness | M4, M7 | done (M7): `bantou desk --chat` runs the unmodified `claude` in a pane of the desk, as its terminal, with the poller beside it; `bantou up` does the same with tmux panes. Checked with a real session using the desk's tools from inside the pane |
| R11 | Get in context for one PR, or the whole picture | M3 | done (M3): `get_pr`, `get_group`, `get_overview`, and `get_focus` for the board's selection; checked with a real Claude Code session |
| R12 | Accept merge, review, schedule and reply policies, or interview the user to create them | M6, M8 | done (M8): `config.toml` holds the schedule, the merge rules (method, whether an LGTM comment counts, wait, window), the review rule files and which posts need approval; `bantou init` asks for them in the terminal and writes the file |
| R13 | The tool is for one monitor Claude; code and large reviews go to developer sessions or subagents | M4 | done (M4): `send_task` to the owning session; the monitor's edit tools are denied by hook; review storage per head in M6 |
| R14 | Slack threads are tracked; associate an existing thread or create a new one | M5 | done (M5): a thread with a watched pull request's link is tied to it by the desk, others with `link_thread`; a new thread is a post the user approves in the inbox, then linked; messages show on the pull request |
| R15 | Monitor and developer sessions connect without copying ids; the monitor knows which session does what | M4 | done (M4): sessions register by hook, named by folder; owner shown per pull request; checked with real sessions, also across a resume |
| R16 | Decide merges per PR: mark "ready to merge"; per PR automatic or on the user's go | M6 | done (M6): ready mark; per pull request `manual`, `ask` (the desk asks once per head, the answer binds to that head) or `auto` (the monitor is told to merge that exact head); new commits withdraw a question |
| R17 | Slack through Claude's connector | M5 | done (M5): the desk holds no Slack token; checked with a real monitor session reading a real channel |
| R18 | Review rules per project (AGENTS.md and others), with a default ruleset when there are none | M6 | done (M6): `review_rules` finds the repository's rule files at the base branch, else gives the default rules (`rules/default.md`, replaceable in the config); checked on real repositories |
| R19 | A developer session opens a PR and the monitor takes over the conversation, with as little friction as possible | M4 | done (M4): `gh pr create` makes the session the owner and starts the watch, with no step by the user; Slack thread at handoff in M5 |
| R20 | Visual communication with colour: green for healthy, a ready-to-merge mark, purple for merging and merged; little text | M2 | done (M6): lights, ready mark `✔`, purple `◐` while merging and `●` when merged, orange `◆` needs you, blue `•` unseen, yellow `⇢` / cyan `⇄` task with a session, yellow `▲` review points, merge-mode letter |
| R21 | "Fix it" about a PR goes to that PR's developer session; the monitor is only a middleman | M4 | done (M4): role stated at session start, edits denied, task to the owner; checked with a real monitor session |
| R22 | Replies, on GitHub and on Slack, come from the Claude with the right context | M4, M5 | partly (M5): a task of kind `reply` goes to the owning session, for GitHub and for Slack; its draft comes back and is posted after the user approves it in the inbox. Which posts need approval is in the config and is given to the monitor with the overview (M6) |
| R23 | Information and decisions made in Slack are captured | M5 | done (M5): `record_decision` keeps the words, the person and the link; shown with the pull request and returned by `get_pr` |
| R24 | Markers for stale PRs or groups, and for points not fully addressed | M2, M6 | done (M6): whose turn and for how long, stale mark, stale count per group, Stale tab; review points stay marked `▲` until a fix is verified on the new commits |
| R25 | Named `bantou`, written in Rust | M0 | done (M0) |
| R26 | Covers what the current monitor sessions do (design section 17) | M1 to M8 | partly: see "Not built yet" below |
| R27 | Slack is read cheaply (one search per channel, helper, adaptive interval) | M5 | done (M5): one search for all channels after one watermark, only relevant messages handed over, the desk parses them, a search for the user's mentions anywhere (a review asked for there joins the review queue; GitHub review requests alone do not), every 30 min inside the schedule and at once when a PR with a linked thread moves; measured about 460 output tokens for a read with nothing new |
| R28 | One monitor for everything; topics separated visually | M2, M3 | done (M4): one store, one board and one inbox for every group; whichever session holds the monitor role receives what is addressed to `monitor` |
| R29 | Milestones, a commit after each, checked against this list | all | done for M0 to M8 |
| R30 | When a PR merges or changes, the sessions whose work depends on it are notified automatically, so they can adjust | M4 | done (M4): the poller itself tells owners of dependent pull requests and followers, without a model |
| R31 | Reviews allow back and forth: reviewer and author (or the user) ask and answer questions before the review is final | M4 | done (M4): every task is a thread either side can add to; a reviewer's question goes to the pull request's owner |
| R32 | The tool does not waste tokens: no model where code suffices, compact tool results, each change delivered once | all | done (M6): poller, board, merge questions, notices and task delivery use no model; tool results compact and capped; developer sessions carry no tool descriptions; Slack reads hand over only relevant messages |
| R33 | No protocol library where a few lines do: the tool server is written in the crate | M3 | done (M3) |
| R34 | Working hours, with an earlier end on some weekdays, and a rest the user or the monitor can start until a time: while resting the monitor is asked nothing, posts and merges nothing and is not woken; events still reach the store and the desk; at the end they are delivered once | after M8 | done: `[schedule]` `day_ends`, `bantou rest --until`, the `rest` tool, the stop, pre-tool-use and wait paths, the footer mark, `rest_interval_seconds` for the poller (docs/workflow.md) |
| R35 | A task can wait on purpose (parked until a pull request merges or a time) and closes by the rule of its kind; a guided tour on sample data and a built-in guide | after M8 | done: `task reply --wait-for/--wait-until`, `walkthrough`, `bantou guide` |
| R37 | The monitor can start persistent headless reviewers, one per pull request: a cheaper model, a short brief, resumable with context, read-only, reached only through the monitor, listed on the board, ended by the monitor or when the pull request merges or closes | after M8 | done: `src/reviewer.rs`, `ask_reviewer`, `reviewers`, `end_reviewer`, `[reviewer]` config (docs/workflow.md) |
| R38 | Reviewers can run the pull request's tests on CPU and cluster timing jobs, only through guarded wrappers, off unless enabled: scratch worktrees, memory guard, no GPU on the workstation, wall-time and job caps, job ids on the desk | after M8 | done: `[reviewer.exec]`, `reviewer-exec`, `reviewer-job` (docs/workflow.md) |
| R39 | The desk shows work that has no pull request yet: per session a title, branch, group and cluster jobs with state, set by the session or the monitor, replaced by the pull request row when it appears | after M8 | done: `src/work.rs`, `bantou work`, `set_work`, the `⚙` rows (docs/workflow.md) |
| R36 | Code style is checked: rustfmt, clippy without warnings and the tests, in CI and in an optional pre-commit hook | after M8 | done: `rustfmt.toml`, `.github/workflows/ci.yml`, `.githooks/pre-commit` |

## Milestones

| M | Content | Checked by |
|---|---|---|
| M0 | Repository, design, this list, crate skeleton that builds | `cargo build`, `cargo test` |
| M1 | Store (SQLite), GitHub fetch through `gh`, poller with saved snapshot and events, groups and edges, CLI to add and list | unit tests on recorded responses; one real poll |
| M2 | Board: tabs (Groups, To review, Slack, Sessions, Activity, Stale), colours and symbols, changed and stale marks | render tests; run against the real store |
| M3 | MCP server (read and write tools), inbox pane with answers, `wait_for_changes`, focus shared with the chat | MCP round-trip test; a real Claude Code session using the tools |
| M4 | Session registry by hook, ownership, tasks and delivery state, handoff note, monitor guard hook | hook tests; two real sessions exchanging a task |
| M5 | Slack threads, people, ping log, decision log, cheap reading helper | store and tool tests; one real channel search through the monitor |
| M6 | Policies (TOML), ready-to-merge and merge modes, conditional go, review profiles and default ruleset, evidence, review points | unit tests of readiness; a real PR evaluated |
| M7 | Embedded Claude Code pane inside the desk | manual run; render check |
| M8 | Plugin packaging, install instructions, first-run interview | install on a clean config folder |

M0 to M8 are built. For M8 the hooks are installed by `bantou install` into Claude Code's
settings instead of a plugin package.

## Not built yet

From design section 17 and the requests above:

- In the chat pane: mouse selection and wheel scrolling (scrolling is Shift+PageUp / PageDown).
- Events of the base branch: "the base moved", "a merged pull request touches files of an open one".
- The branch rules of a repository (required approvals, required checks, up-to-date rule) read
  from GitHub; today what counts as an approval is one setting for all repositories.
- Per-repository overrides of the merge and review settings.
- `get_diff` between two heads, and the per-file size of a pull request per head.
- The evidence table (measurements backing a pull request, verified or only claimed).
- Trial merges between open pull requests.
- Checks on pinned commits (ancestry, still reachable).
- A standing go with a condition in the user's words; today the condition is "when ready" (mode `auto`).
- A filter on outgoing posts (names, paths, results that must not leave).
- The end-of-day summary on the board.
- Open question for the user: the monitor's edit guard (pre-tool-use for Edit and Write) also blocks scratch files outside any repository, for example a generated HTML chart in /tmp. Left as it is until the user decides whether scratch folders may be written.
- Discovery of mentions of the user, and of pull requests in other organizations.
- A registry of long-running background commands of the sessions.
- Starting a developer or reviewer session from the desk.
- Reading Slack with an app token in the poller (no tokens of the model).
- One window without tmux: board, details, the conversation of the selection, and a general
  conversation with the agent (about the desk, or no single pull request) as a desk pane. The
  agent's own Claude Code then runs hidden behind it, so the tmux layout of `bantou up` goes.
