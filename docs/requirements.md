# Requirements and milestones

The user's requests, in the order given, each with the milestone that delivers it. Every milestone
ends with a check of this list and a commit. Status: `open`, `done (Mn)`, or `partly (Mn): what is
left`.

## Requests

| Id | Request | Milestone | Status |
|---|---|---|---|
| R1 | A tool usable inside an organization, in a new repository that holds no company content | M0 | done (M0) |
| R2 | A dashboard in TUI form | M2 | done (M2) |
| R3 | PRs grouped semantically (the sets that sessions handle today) | M1, M2 | partly (M2): groups made by command; Claude proposing groups comes with M3 |
| R4 | A separate tab for PRs the user is asked to review | M2 | done (M2) |
| R5 | No webhooks; polling only | M1 | done (M1) |
| R6 | See quickly whether things changed | M2 | done (M2): blue count per PR and per group, cleared on open |
| R7 | See quickly whether Claude needs the user's input; nothing gets missed | M3 | open |
| R8 | PR chains and merge order | M1, M2 | partly (M2): members shown in merge order, open predecessors block "ready"; pin checks in M6 |
| R9 | A space for meta questions across PRs (merge order, cross-PR decisions) | M3 | open |
| R10 | Embedded Claude conversation; the real Claude Code, no other harness | M7 | open |
| R11 | Get in context for one PR, or the whole picture | M3 | open |
| R12 | Accept merge, review, schedule and reply policies, or interview the user to create them | M6 | open |
| R13 | The tool is for one monitor Claude; code and large reviews go to developer sessions or subagents | M4 | open |
| R14 | Slack threads are tracked; associate an existing thread or create a new one | M5 | open |
| R15 | Monitor and developer sessions connect without copying ids; the monitor knows which session does what | M4 | open |
| R16 | Decide merges per PR: mark "ready to merge"; per PR automatic or on the user's go | M6 | open |
| R17 | Slack through Claude's connector | M5 | open |
| R18 | Review rules per project (AGENTS.md and others), with a default ruleset when there are none | M6 | open |
| R19 | A developer session opens a PR and the monitor takes over the conversation, with as little friction as possible | M4 | open |
| R20 | Visual communication with colour: green for healthy, a ready-to-merge mark, purple for merging and merged; little text | M2 | partly (M2): lights, ready mark, purple for merged, merge-mode letter; "merging" and the orange needs-you mark come with M3 and M6 |
| R21 | "Fix it" about a PR goes to that PR's developer session; the monitor is only a middleman | M4 | open |
| R22 | Replies, on GitHub and on Slack, come from the Claude with the right context | M4, M5 | open |
| R23 | Information and decisions made in Slack are captured | M5 | open |
| R24 | Markers for stale PRs or groups, and for points not fully addressed | M2, M6 | partly (M2): whose turn and for how long, stale mark, stale count per group, Stale tab; open threads counted; per-point tracking in M6 |
| R25 | Named `bantou`, written in Rust | M0 | done (M0) |
| R26 | Covers what the current monitor sessions do (design section 17) | M1 to M8 | open |
| R27 | Slack is read cheaply (one search per channel, helper, adaptive interval) | M5 | open |
| R28 | One monitor for everything; topics separated visually | M2, M3 | open |
| R29 | Milestones, a commit after each, checked against this list | all | open |
| R30 | When a PR merges or changes, the sessions whose work depends on it are notified automatically, so they can adjust | M4 | open |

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
