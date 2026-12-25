# bantou: a PR monitoring desk with Claude (design, draft 1)

Name: `bantou` (番頭, the head clerk who runs the shop for the owner). Status: design for discussion, no code yet. Date: 2026-12-10.

## 1. Purpose

One terminal window where a person sees the state of the pull requests they care about, the
questions Claude has for them, and a Claude conversation, side by side.

It replaces the current practice: a long-running "watch" Claude Code session whose chat is at once
the state display, the question queue and the news feed, with state kept in scratchpad files.

Problems it must solve:

- Questions and news scroll away in the chat and get missed.
- State (who owns which PR, merge order, last-read Slack reply) lives in hand-written files.
- The link between the monitor session and the developer sessions is set up by hand, by copying
  session ids.
- Rules (merge policy, watch hours, Slack style) live in one person's private memory files.

## 2. Scope

In scope:

- PRs grouped by topic, with chains and merge order, across several repositories.
- A separate view of PRs the user is asked to review.
- Slack threads tracked like PRs and linked to PRs or groups.
- An inbox of items that need the user, including questions that span several PRs.
- A Claude Code conversation in the same window, aware of what is selected on the board.
- A registry of Claude sessions and the PRs each one owns, with tasks sent between them.
- Policies (merge, review, schedule, replies) as configuration.

Out of scope for now:

- Webhooks. Everything is polled.
- A shared, multi-user store. One user, one machine; group and policy files can be shared in git.
- Writing code. The monitor Claude watches, reviews and relays; code belongs to developer sessions.

**This repository holds no organization content.** No repository names, people, channels, review
rules or policies of any company are committed here. Everything specific to an organization lives
in the user's config folder or in a separate private "overlay" repository that the config points
to (section 10). The repository ships only generic defaults.

## 2a. What is code, what is rules, what is config

Three kinds of thing make the desk work. Each new need is put into exactly one of them.

| | Code (the desk, Rust) | Rules (text for Claude) | Config (the user's values) |
|---|---|---|---|
| What it is | Facts and bookkeeping. Runs without a model, gives the same result every time. | Judgment and procedure. Read by the monitor's Claude, which decides. | Choices of one user or team. |
| Where | `src/` | In this repository, the same for every user: `rules/monitor.md` (how a monitor uses the desk), `rules/default.md` (how to review). Per user, in the config folder: `monitor.md`, the user's own rules (when to merge, whom to ask, what to check, how to write), given to the monitor after the built-in ones and winning over them. Per repository: its own rule files, for reviews | `config.toml` in the config folder |
| Changes by | a code change and a release | editing a text file; no build | `bantou init` or editing the file |

**Code does** what is a fact or must never be forgotten:

- read GitHub and keep the state: checks, approvals, requested reviewers, threads, commits;
- turn changes into events and deliver each once;
- keep what it is told: groups, order, owners, tasks, notes, decisions, review points, Slack messages;
- draw the board and the inbox;
- pass messages between sessions, and tell dependents when a pull request merges or moves;
- ask the merge question once per head, and keep a ping from being repeated too soon;
- guard the few hard limits: the monitor edits no files, a dry run changes nothing outside, no whole Slack channel is read.

**Rules say** what needs understanding, and so is done by Claude, not by code:

- what matters to the user and how to say it shortly;
- whose move it really is, whether a failed check counts, whether a pull request is blocked for a reason GitHub cannot see;
- whether a commit answers a review point, and whether a point was valid;
- when a go with a condition has come true;
- what a measurement proves and for which commit, whether a pinned commit is still right, which files two pull requests share (the monitor checks these with read-only commands and writes the result down as a note);
- how to review, by the repository's own rule files;
- who to ask, when, and with which words.

For these the code offers only a place to write the answer down and show it: `set_mark` (a named,
coloured mark of the agent's own choosing on a pull request or group, with three mechanical
switches: holds the merge, whose turn, excuses a check), `record_decision`,
`review_points`. It never works the answer out, and it has no tool per meaning: the desk is a
display and a message channel between the agent and the user. Hooks, not the agent's memory, put
the rules in front of the agent: at session start and after every compaction, and a line on each
prompt and before stopping while changes wait. When a wish sounds like "the desk should understand X", it is a rule; when it
sounds like "the desk should remember or show X", it is code.

**Config holds** what differs between users: watch hours, merge method and window, whether an LGTM
comment counts, which posts need approval, Slack intervals, which files are review rules.

## 3. Roles

| Role | What it is | What it does |
|---|---|---|
| User | The person at the desk | Reads the board, answers inbox items, talks to the monitor |
| Monitor Claude | One Claude Code session, running in a pane of the desk | Reads changes, reviews logic, asks the user, drafts Slack posts, sends tasks, merges under the merge policy |
| Developer session | Any other Claude Code session that owns code | Implements fixes, replies on its own PRs, reports back |
| Reviewer | A subagent of the monitor, or a dedicated session for a large review | Reviews one head and returns findings |
| Poller | A background program, no model | Fetches PR state and writes changes to the store |

**The monitor is a middleman and never writes code.** Its job is to present information and
decisions to the user clearly, and to carry the user's words to the session that owns the work.

- "Fix it", "rebase it", "address that comment" said about a PR means: create a task for the
  session that owns that PR, with the user's words quoted and the relevant links. The monitor then
  shows the task on the board and reports when it is done.
- If no session owns the PR, the monitor says so and proposes starting a developer session; it does
  not do the work itself.
- This is enforced, not only instructed: the monitor's session runs with a hook that denies file
  edits, commits and pushes in code repositories. The only writes it can make are to the desk's
  store, Slack posts after approval, GitHub review replies and merges allowed by policy.
- **Replies come from whoever has the context.** On a PR owned by a developer session, that
  session answers the reviewers, since it knows the code. On a PR the user is reviewing, the
  monitor (or the reviewer it started) answers, since it holds the review. With no owner, the
  monitor asks the user.
- **The same holds for Slack.** A new Slack reply about a PR goes as a task to the session with
  the context; that session writes the draft (`draft_post`). The draft still appears in the inbox
  as an `approve_post` item, and after approval the monitor posts it, so there is one approval
  step and one posting path whoever wrote the text.
- When the monitor passes something on, it marks what is the user's wording and what is its own
  addition, so a developer session never takes the monitor's suggestion for a user instruction.

## 4. Architecture

```
            GitHub (gh, one batched query)        Slack (see section 9)
                       │                                 │
                    Poller ───────────────┐              │
                                          ▼              ▼
                                  ┌──────────────────────────┐
     Board / Inbox panes ◄──────► │  Store (SQLite, 1 file)  │
        (our program)             └──────────────────────────┘
                                          ▲
                                          │  local MCP server (stdio)
                 ┌────────────────────────┼─────────────────────────┐
           Monitor Claude          Developer session A        Developer session B
        (Claude Code, in a pane)   (Claude Code, elsewhere)   (Claude Code, elsewhere)
```

Principles:

- **The store is the only source of state.** Panes render it; Claude reads and writes it through
  MCP tools; nothing important exists only in a chat.
- **The poller uses no tokens.** Claude is woken only when something changed.
- **Claude Code runs unmodified**, each user with their own login. The desk gives it a pane and an
  MCP server; it is not a different harness (section 12).
- **Every user answer is stored word for word** with its time, and delivered from the store.

Stack: Rust, one binary with subcommands, so a colleague installs one file.

| Part | Choice | Reason |
|---|---|---|
| Screen | `ratatui` + `crossterm` | The standard Rust TUI library; full colour |
| Embedded Claude pane | `portable-pty` + a terminal-emulator widget (`tui-term`) | Runs the real `claude` inside a pane |
| Store | SQLite through `rusqlite` | One file, no server |
| GitHub | calls to the user's `gh` (`gh api graphql`) | Reuses the user's login; no token handling in the tool |
| MCP server | written in the crate, stdio, synchronous | A tool server needs four requests (`initialize`, `ping`, `tools/list`, `tools/call`), one JSON message per line; no protocol library or async runtime is needed |
| Config | `serde` + TOML | The Rust YAML crates are deprecated |

Subcommands: `bantou` (the desk), `bantou poll` (poller alone), `bantou mcp` (MCP server started
by Claude Code), `bantou hook <event>` (called by the plugin's hooks). The state of `tui-term` is checked before the embedded pane is built
(section 15).

**Token economy.** The desk exists to save the model's attention, so its own cost is a design
rule:

- The poller, the board, readiness, staleness, notices to dependent sessions and the change queue
  use no model.
- The monitor is woken only when something by someone else happened, and gets the changes of one
  wake in one batch.
- Tool results are compact JSON with empty fields left out, long texts cut with a link to the
  rest, and lists capped with a count of what was left out. Nothing is returned twice: changes and
  answers are delivered once.
- The monitor reads one pull request or group at a time; the store, not its context, holds the
  state.

## 5. Store

Tables (main columns only):

| Table | Columns | Notes |
|---|---|---|
| `pr` | repo, number, title, author, head_sha, base, head_branch, state, is_draft, review_decision, merge_state, ci_state, updated_at, merge_mode, ready, not_ready_reasons, review_profile | One row per watched PR; the poller's last snapshot plus the desk's own fields (sections 9a, 9b) |
| `review` | pr, head_sha, profile, rule_sources (path and commit of each), findings, verdict, by, at | One row per review of one head; records which rules were applied |
| `pr_event` | pr, kind, actor, summary, url, external_id, at, seen_by_user, seen_by_monitor | One row per comment, review, new head, CI change, state change; `external_id` (plus the comment's `updated_at`) makes it unique, so no event repeats |
| `group` | id, name, description, kind (`mine` / `review`) | The semantic groups; `review` holds PRs the user is asked to review |
| `group_pr` | group, pr, position | Membership and display order |
| `edge` | from_pr, to_pr, kind (`merge_before` / `base_of` / `pinned_by`, `from` always comes first), detail | Chains and order; for `pinned_by`, `detail` is the submodule and pinned commit |
| `thread` | channel, parent_ts, title, last_read_ts, last_reply_ts | A tracked Slack thread |
| `thread_link` | thread, pr or group, role (`review_request` / `discussion`) | A thread can belong to several PRs |
| `session` | name, session_id, transcript_path, cwd, branch, role (`monitor` / `developer` / `reviewer`), last_seen | The session registry (section 8) |
| `ownership` | pr, session, source (`branch` / `created` / `assigned`) | Which session owns which PR |
| `item` | id, type, title, body, options, refs (PRs, groups, threads), created_by, status (`open` / `answered` / `done` / `dropped`), answer, answered_at | The inbox (section 7) |
| `task` | id, to_session, refs, body, status (`queued` / `delivered` / `acknowledged` / `done` / `failed`), report | Work sent between sessions (section 8) |
| `note` | pr or group, text, at, by | Short facts the monitor wants kept (replaces the plan file) |
| `decision` | text (quoted), by, at, source (`inbox` / `chat` / `slack`), link, refs (PRs, groups), supersedes | The decision log (section 9) |
| `policy` | loaded from files (section 10) | Read-only copy for MCP queries |

Derived checks computed by the poller or on demand, shown on the board:

- **Pin ancestry:** for every `pins` edge, whether the pinned commit is on the submodule's main
  branch and contains the commit that the consuming repo's main pins.
- **Order violations:** a PR that is mergeable while a `merge_before` predecessor is still open.
- **Stale ownership:** a PR whose owning session has not been seen for longer than a set time.

## 6. Poller

- One process per user. Polls every 2 minutes inside the watch schedule, otherwise sleeps. The schedule
  is the days and hours of `config.toml`, with an optional earlier end on some weekdays (`day_ends`).
  A rest asked for with `bantou rest --until` slows it to `rest_interval_seconds` (default 10 minutes).
- One GraphQL query for all watched PRs (head, state, draft, review decision, merge state, check
  rollup, reviews, comments, review threads), so the request count does not grow with the PR count.
- Also lists the user's own open PRs and PRs with a review requested from the user in the
  configured repositories, and adds new ones to the store (ungrouped) with an FYI inbox item.
- Compares with the stored snapshot and writes `pr_event` rows. Because the snapshot is stored,
  changes made at night or during a restart are reported at the next start.
- A merge conflict, CI failure or approval is one event per change of value, not per round.
- Writes a heartbeat; the board shows when the last successful poll was.

### 6a. Rest

Outside the schedule, and from `bantou rest --until <time>` until that time (stored in the `meta`
table as `rest_until`; `--off` clears it), the monitor rests (`src/rest.rs`). The decision is made
in three places only: the stop hook returns nothing for the monitor, so no wait, change, summary,
silent-task or desk-line demand is made; `bantou wait --as monitor` keeps waiting instead of waking
it; and the pre-tool-use hook denies outward actions (pushes, `gh` writes, Slack and other MCP writes)
with the reason, while reads and the desk's own commands pass. Nothing is dropped: events are written
as at any other time, so the first hook or wait after the rest delivers them once. The desk footer
shows `☾ resting until …`. Developer sessions are not affected.

### 6b. Headless reviewers

`ask_reviewer` (`src/reviewer.rs`) queues a question in `reviewer_msg` for the reviewer of a pull request,
creating the `reviewer` row, and a session row with role `reviewer`, on the first question, and starts
`bantou reviewer-run <id>` in the background, in a folder of its own (`reviewers/<id>/` next to the store)
holding the head of the pull request (a GitHub tarball, `head/`) and one diff file per changed file. The runner (one per reviewer at a time, claimed by pid)
answers the queue in order with `claude -p --session-id <id>` the first time (a brief of the rules at the
base branch and the diff) and `--resume <id>` later (the question, plus the diff between the last head
it saw and the current one). It runs with `--tools=<read-only list>`, `--strict-mcp-config` with no config
(none of the user's MCP servers) and `BANTOU_ROLE=reviewer`, which makes the hooks do nothing, so it
cannot post, merge or write. The answer is stored, its fenced `json` block of points goes to
`review_points`, and a `reviewer_answer` event reaches the monitor. The poller ends a reviewer when its
pull request merges or closes; an answer that arrives after the end is dropped.

With `[reviewer.exec]` enabled (`src/reviewer_exec.rs`) the runner also fetches the base branch to `base/`,
gives the reviewer `Bash` limited by `--allowedTools` to two wrappers, and runs it with
`--permission-mode dontAsk --setting-sources=` (without these, a command outside the list still runs
under the user's own broad settings). `reviewer-exec` runs a command in `head/` or `base/` behind the
configured memory guard with per-command and total time limits, the GPU hidden and credentials removed
from the environment; `reviewer-job` submits a script from the reviewer's folder over ssh, caps the number
of jobs, records each id (`reviewer_job`, a note on the pull request) and reads only those jobs.

## 7. Inbox

An item is something that waits for the user. Types:

| Type | Example | Keys |
|---|---|---|
| `decide` | "PR A pins a commit that is not on the submodule's main. Merge B first?" | options given by Claude, or free text |
| `approve_post` | A Slack draft with its thread, or a new-thread draft with its channel; with `send_at`, the exact time to send it | post, edit, drop |
| `merge_go` | "PR approved, CI green, owner confirms nothing pending" | go, hold |
| `meta` | A question across PRs or groups: merge order, who moves a pin, what to drop | options or free text |
| `fyi` | "Reviewer approved", "new PR found" | acknowledge |
| `blocked` | "Cannot continue: missing access" | free text |

Rules:

- Items stay open until answered or dropped. The inbox is sorted by type, then age.
- An item names its PRs, groups and threads; selecting it highlights them on the board.
- The answer is stored verbatim. The monitor receives exactly that text; a merge go exists only as
  an answered `merge_go` item, so a go relayed by another session cannot be mistaken for one.
- "Discuss" on any item puts its reference into the chat focus, so the user can talk it through
  with the monitor before answering.
- If the user states a general rule while answering, the monitor proposes a policy change as a
  `decide` item rather than remembering it privately.

## 8. Sessions: how the monitor and the developers find each other

Goal: no session ids copied by hand.

**Registration.** Claude Code hooks call `bantou hook <event>` (`bantou hooks` prints the
settings). The `SessionStart` hook registers the session: its id, folder and messaging socket. A
resumed session keeps its id, so it is the same session to the desk. Each session gets a readable
name, the folder name and the first characters of the id (`widgets-14f2`); that name, or its start,
is all the monitor or the user ever types.

**Liveness.** A session is running only if it has not ended and its process is alive, checked when
read: its messaging socket accepts a connection, or, with no socket, it was seen in the last half
hour. After each poll the desk ends all but one monitor row (the live one seen last, else the one
seen last; tasks stay) and, for a developer session that is not running and has unread tasks for a
pull request, puts one `blocked` item in the inbox per session and task set. Its body carries the
transcript id (the session id) so the monitor can offer to resume it. The item is dropped when the
session runs again or its tasks are read or change.

**Resume it.** The item offers `resume it`, `start a fresh session instead` and `leave it`. The poller
acts on the answer within seconds, once, and writes what happened on the item (it closes as done):

- *Resume*: it starts `claude --resume <id>` in a new window of the tmux session (`[resume]
  tmux_session`, default `bantou`) in the session's folder, with a first message that tells the
  session to read its tasks with `bantou task list`. It waits (`[resume] wait_seconds`, default 90)
  until the session shows life and has read its tasks, and reports the window.
- *A prompt*: if the screen shows a trust or permission question, the desk stops, copies what the
  screen shows to the item and never types an answer; the user answers it in the window. It then
  offers a second item, `start a fresh session`: a new session in `[resume] fresh_folder` (a folder
  Claude Code already trusts; unset means the item says what to set) whose first message tells it to
  run `bantou takeover <old session>`, which makes it the owner of the old session's pull requests
  and moves their open tasks.
- *Failed*: a process that ends at once, shows no life in time, or cannot start (no folder set for the
  fresh session, say) is reported with the last lines of its window. The item stays open with that
  report and no answer, so the user can fix the cause and answer again, or choose the fresh session.
  The config is read again at each step, so a setting added while the poller runs counts at once.
  Windows start `claude` by its full path with the poller's PATH, as the tmux server's own PATH may
  be shorter.

`bantou resume` does the same once from a shell.

**Two ways in, by role.** The monitor uses the tool server. A developer session uses hooks and a
few shell commands (`bantou task list`, `bantou task reply`, `bantou note`, `bantou wait`), which
print short plain text. Claude Code puts the session id in the environment of a session's shell, so
these commands know who calls them. A developer session therefore carries no tool descriptions in
its context, and a session with nothing waiting gets no text from the hooks at all.

**Ownership.**

1. By creation: the hook after `gh pr create` records the new pull request for the session that
   ran it, starts watching it, and tells the session in one message how tasks will reach it.
2. By claim: a session runs `bantou pr own <pr>`.
3. By assignment: the monitor calls `assign_pr` when the user says which session works on it.

When ownership moves, the open threads move with it. `bantou pr follow <pr>` (or `assign_pr` with
`follow_only`) has a session told about a pull request it does not own.

**Tasks.** The monitor sends work with `send_task(pr, kind, text)`; it does not need to know which
session owns the pull request. A task without an owner is refused with the instruction to ask the
user. Delivery needs no polling by a model:

- A session that is working is told when its turn ends: the `Stop` hook holds it once with
  "N task messages wait".
- A session that is idle is woken by `bantou wait`, which it keeps running in the background.
- A session that starts or is resumed with messages waiting is told by the `SessionStart` hook.

The board shows a yellow `⇢` while the receiving session has not read a task and a cyan `⇄` while
it works on it. When the owner's session has ended, `send_task` says so and the monitor puts a
`blocked` item into the inbox.

**Notices to dependent sessions.** When the poller records that a pull request merged, closed,
reopened or got new commits, the desk itself (no model) tells the sessions that depend on it: the
owners of the pull requests it has an edge to, and its followers. New commits are told only to
what is stacked on the pull request or pins it. The notice is a task of kind `notice` from `desk`;
it needs no answer.

**Questions and answers during a review.** A review often needs some back and forth: the reviewer
does not understand a choice, or the author needs the reviewer to explain a point. Every task is
therefore a thread, not a single message: either side adds messages (`task_reply`) until the task
is closed. A reviewer asks the session that owns the pull request with a task of kind `question`
and waits for the reply before it finalises its findings; a developer session asks back the same
way. A question nobody but the user can answer becomes an inbox item linked to the thread, and the
user's answer is added to it. The thread is stored with the review, so the final findings show
which questions were asked and how they were answered.

**Reviews.** Small reviews run as subagents of the monitor. For a large one the monitor creates a
task for a session with role `reviewer`. In both cases the findings are stored against the reviewed
head, so a new head shows which findings were checked again.

## 8a. Handoff: from "developer opened a PR" to "monitor handles it"

The usual flow is that a developer session opens a PR and from then on the monitor carries the
conversation around it: watching reviewers, Slack, merge order. This handoff must need no action
from the user and no ids.

1. **The developer session runs `gh pr create`.** A hook of the plugin records the new PR in the
   store with the session as its owner. Nothing else is required for the PR to be watched.
2. **The developer session adds a handoff note** with the MCP tool `handoff_pr`: a one-paragraph
   summary, PRs it depends on or must merge before, what it verified, and what it still intends to
   push. The plugin's skill tells developer sessions to do this right after opening a PR. If the
   note is missing, the monitor asks for it with a task; the PR is watched either way.
3. **The monitor picks the PR up at its next wake** and does the routine part by policy, without
   asking: places the PR in the group of the PRs it depends on (or proposes a group), sets the
   edges, sets the default merge mode, resolves the review profile, requests the usual reviewers,
   and finds the Slack thread or drafts the review-request post.
4. **The user sees one line on the board** (new PR, group, owner) and only the items that really
   need them, normally the Slack post to approve.
5. **From then on the developer session is passive.** It gets a task when a reviewer asks for a
   change, a base moved, or a pin must move, and closes the task with a report. It never polls
   the PR or Slack itself.

**Automatic notices to dependent sessions.** Work often depends on another PR merging first. When
a PR merges, gets a new head, is closed, or its base or a pin moves, the desk itself (the poller,
no model and no request from the user) sends a notice to every session that depends on it:

- the owners of PRs linked to it by an edge (`merge_before`, `base_of`, `pinned_by`);
- sessions that declared a dependency for work that has no PR yet (`depends_on(pr)` at
  registration or in a handoff note);
- sessions that subscribed to the PR (`subscribe(pr)`).

A notice carries the facts the session needs to act: what happened, the merge commit or new head,
the base branch and its new commit. It is stored like a task with a delivery state, so a session
that was closed gets it when it next starts. The monitor is told too, and adds a task on top only
when the change needs judgement (for example a conflict it found by trial merge).

The reverse also works: when the user asks the monitor for something that needs code, the monitor
creates the task for the owner of the PR, or, when no session owns the topic, an inbox item
proposing to start a developer session for it.

## 9. Slack threads

A thread is a tracked object like a PR.

**Associating an existing thread.**

- Automatic: a message that contains the link of a watched pull request ties its whole thread to
  that pull request. The desk does this itself when the message is recorded.
- Manual: the monitor calls `link_thread` when the user says which thread belongs to which pull
  request or group, or when a new message in an unlinked thread is clearly about one.
- A thread can be linked to several pull requests and groups (one review-request thread often
  covers many). Its messages then show as events on each of them, also the ones stored before
  the link was made.

**Creating a thread.** When a post is needed and the reply policy finds no linked thread, the
monitor creates an `approve_post` item of kind "new thread": channel (from the policy's default
per repository or group), text and mentions. On approval it is posted, and the returned timestamp
is stored as the thread and linked to the PRs it names.

**Tracking.** Each thread has a last-read timestamp. A new reply is an event on the linked PRs and
marks the thread on the board. The Slack tab lists all threads with unread counts.

**Slack as a source of decisions.** Much information and many decisions arrive in Slack, not on
GitHub, so a reply is read for content, not only counted.

- When the monitor reads new replies, it extracts decisions and facts ("merge B first", "this
  model is dropped", "reviewer X is away") and stores each in the `decision` table: the text
  quoted, who said it, when, a link to the message, and the PRs or groups it affects.
- A PR's and a group's view show their decision log, from all sources: inbox answers, chat with
  the monitor, and Slack. This log is what the monitor and the developer sessions consult, so a
  decision made in Slack reaches the session that must act on it as a task.
- The user's own Slack messages count as the user's word. Other people's messages are
  information: when one implies a change of plan, the monitor raises an inbox item instead of
  acting on it.
- A decision that contradicts an earlier one is flagged with both shown side by side.

**Waking by the clock.** Two things wake the monitor at a time of day, both through `bantou wait`, each once.
An `approve_post` item may carry `send_at` (an absolute time with its offset, kept in UTC; the desk shows it
in local time on the item line and in the details). When that time has come and the item is not done or
dropped, the wait prints the item, its title and the user's answer, or says it is still unanswered; the item's
`woken_at` records it, so it is not repeated. At the start of the watch hours (the schedule's `start_hour`,
08:00 when it has none) on each day of the schedule (Monday to Friday when it names none) the wait prints a
"begin the day" note once; the day is kept in the store (`watch_wake_day`). Both survive a restart of the
desk, the poller or the wait, and neither is announced while the monitor rests: what is due then comes when the
rest ends. The clock lives in `src/wake.rs` and takes the time as an argument. A Codex monitor has no background wait:
its `wait_for_changes` counts what is due as ready (`wake::pending`, which claims nothing) and `get_changes`
claims it and returns it as `clock`.

**Reading Slack.** The desk holds no Slack token: the monitor reads through its own connector.
Because every read costs tokens, the desk makes each one as small as it can:

1. `bantou wait` wakes the monitor only when a read is due: `minutes` (30) after the last read,
   only inside the schedule, or at once when someone acts on a pull request that has a linked
   Slack thread.
2. `slack_due` returns the exact arguments of its searches: the messages that mention the user,
   anywhere, the replies in threads the user takes part in (`with:` and `is:thread`), and, only
   when the user asked for one, every watched channel (repeated `in:` filters mean "any of these"); all ask only
   for messages after the newest one already read. A message that asks the user for a review
   adds that pull request to a review group. Review requests on GitHub alone add nothing: a
   default reviewer gets too many.
3. The monitor hands to `slack_record` only the result blocks worth keeping, unchanged: threads
   already linked, messages with a pull request link, messages to the user, and messages about a
   watched pull request or group. The rest it leaves out; `seen_until` still moves the watermark.
4. The desk parses the blocks itself (message id, thread, person, text, link), so the model does
   not re-type them as structured data, and a result it cannot read is refused instead of being
   counted as "nothing new".

A read that finds nothing new is one search and about 460 output tokens. A later option, if an
administrator issues a Slack app token, is for the poller to read directly at no token cost.

**People and pings.** A person seen in Slack is remembered with their Slack id; `people` adds the
GitHub login. `record_ping` is called before a person is asked again about a pull request: it
refuses inside `ping_cooldown_hours` (24) unless the user said to ping again.

Posting always goes through the monitor's connector after an approved item, so posts stay under
the user's name and the reply policy.

## 9a. Merging

**Ready to merge.** The desk computes `ready` for every PR from the merge policy and shows it on
the board as a badge. A PR that is not ready lists the reasons. Conditions (each can be switched
per repository in `merge.toml`):

- approved in the way the repository requires, and the approval covers the current head;
- CI green on the current head; not a draft; no conflict; up to date if the repository demands it;
- no reviewer comment newer than the last author reply;
- every `merge_before` predecessor is merged;
- pin checks pass (section 5);
- the owning session has confirmed that nothing is pending;
- the time is inside the merge window.

**Merge mode, set per PR.** The default comes from the policy (per repository or group); the user
changes it on the board with one key.

| Mode | What happens when the PR becomes ready |
|---|---|
| `manual` | Badge only. The user merges. |
| `ask` | A `merge_go` inbox item. The monitor merges after the user answers "go". |
| `auto` | The monitor merges by itself after a quiet delay (policy, e.g. 10 minutes without change), and reports it as an `fyi` item. |

In every mode the monitor checks the conditions again immediately before merging, merges with the
method of the policy bound to the head commit it checked, then tells the owning session the merge
commit and re-evaluates the PRs that waited for this one. PRs not authored by the user default to
`manual` and cannot be set to `auto`.

## 9b. Review rules

Different repositories have different rules, so a review must know which rules apply before it
starts. The desk resolves a **review profile** per repository.

**Rule sources**, in the order they are layered:

1. The desk's generic default ruleset (shipped in this repository, below).
2. The repository's own rules, discovered automatically: `AGENTS.md`, `CLAUDE.md`,
   `CONTRIBUTING.md`, the PR template, review skills or checklists in the repository, and the
   nested rule files of the directories the diff touches.
3. The organization overlay and the user's own review skills or checklists (from the config).
4. A per-PR note from the user ("for this PR, also check X").

Later layers add to or override earlier ones; the profile says which.

**Discovery.** The first time a repository appears, the desk lists the rule files it found and
proposes a profile as a `decide` item: which sources to use, which review skill to run, whether
reviews run as a subagent or in a dedicated session. The user confirms or edits once; the profile
is saved in the config.

**Where rules are read from.** Rule files are read at the PR's base branch, not at the PR's head,
so a PR cannot loosen the rules it is reviewed against. A PR that changes a rule file is flagged.

**No rules found.** The generic default ruleset applies alone, and the board marks the repository
"default rules" so the user knows no project rules were used.

**Generic default ruleset** (project-neutral):

- State what the change claims to do, then try to break its logic: inputs it mishandles, hidden
  assumptions, outputs that could mislead.
- Correctness of the changed code paths and of their callers.
- Tests cover the changed behaviour; existing tests were not weakened.
- Behaviour or performance changes are measured, not asserted.
- No silent fallbacks or swallowed errors.
- No secrets, no unsafe handling of untrusted input.
- After a base-branch merge into the PR: the PR's own diff still contains what it contained before.
- Requested changes from earlier reviews are addressed in the code, not only in replies.

**Record.** Every review stores the head it covered and the exact rule sources used (path and
commit). The PR view shows "reviewed at head X with profile Y"; a new head shows which findings
must be checked again.

## 10. Policies

Files under `~/.config/bantou/`. Generic defaults ship in this repository; an organization overlay
(a private repository or folder named in the config) overrides them, and the user's own files
override both.

| File | Content |
|---|---|
| `repos.toml` | Repositories to watch, main branch of each, submodule pins to check, usual reviewers and their Slack ids |
| `merge.toml` | Ready conditions per repository, default merge mode per repository or group, quiet delay for `auto`, who may give a go, merge method, merge window, order rules (section 9a) |
| `review.toml` | Review profile per repository (rule sources, review skill, subagent or dedicated session), when a new head is reviewed, when replies are posted directly on GitHub (section 9b) |
| `schedule.toml` | Watch days and hours; what happens to night-time changes at the next start |
| `replies.toml` | Slack language, voice, mention format, default channels, thread selection, which posts need approval |
| `groups.toml` | Groups, members and edges, written by the desk; can be committed and shared |

Creation: on first start the monitor runs an interview through `decide` items and writes the files.
A situation no policy covers produces a `decide` item with the offer to save the answer as a rule.
The monitor reads policies through MCP (`get_policy`), never from its own memory.

## 11. Screen

```
┌ Board ──────────────────────────┬ Needs you (2) ───────────────────────────┐
│ [Groups] [To review] [Slack]    │ 1 DECIDE  ...                            │
│ [Sessions] [Activity]           │ 2 APPROVE ...                            │
│                                 ├ Claude ──────────────────────────────────┤
│ ▾ group name                  ● │ > ...                                    │
│   1 repo #n  state  CI  owner   │                                          │
│   2 repo #m  waits for 1  ⚠pin  │                                          │
└─────────────────────────────────┴──────────────────────────────────────────┘
```

**Visual language.** The board is read by colour and symbol, not by text. One symbol per PR row
shows its overall state; colours follow GitHub's, so nothing has to be learned.

| Symbol | Colour | Meaning |
|---|---|---|
| ● | green | open, CI green, nothing blocking |
| ● | yellow | CI running or waiting for review |
| ● | red | CI failed, conflict, or changes requested |
| ○ | grey | draft |
| ✔ | bright green, bold | ready to merge |
| ● | purple, blinking while in progress | merging, then merged |
| ✖ | red, dim | closed without merge |
| ◆ | orange | needs you (an open inbox item points at this PR) |
| • | blue, in the margin | changed since you looked |
| ⚠ | red | pin or merge-order warning |
| ◷ 3d | dim yellow, turning red with age | stale: something is waiting, with how long (see below) |
| ◐ 2/5 | yellow | partly addressed: 2 of 5 requested points done |
| A / ? / M | after the symbol | merge mode: auto, ask, manual |

**Stale and half-done work.** The desk tracks who each PR is waiting on and since when, and marks
what may have been forgotten. Thresholds are set in the policy.

| Stale kind | Detected from |
|---|---|
| Waiting on us | a reviewer comment, change request or Slack question with no reply from our side |
| Waiting on them | review requested, or a question we asked, with no answer |
| Task not moving | a task sent to a developer session that is unacknowledged or unfinished |
| Inbox item aging | an item the user has not answered |
| Decision without follow-up | a logged decision with no task, push or merge after it |
| Quiet group | no event in any PR of the group |

Partly addressed: every requested point (review thread, change-request bullet, question in Slack)
is tracked as open or addressed, and addressed means a commit or reply answers it, not that the
thread was merely resolved. A PR with open points shows the count. The stale tab of the board
lists everything stale, oldest first, with whose turn it is.

Group headers show the worst state of their members plus the count of orange, blue and stale
marks, so a collapsed group still tells whether to open it. Text in a row is limited to repository, number,
short title and owner; details open on selection.

- **Groups:** PRs in chain order with state, CI, review decision, owner session, warnings, and a
  mark for "changed since you looked". Opening a PR shows its events, notes, threads and tasks.
- **To review:** PRs where a review is requested from the user, with the reviewed head and
  whether the head moved since.
- **Slack:** tracked threads with unread counts and their links.
- **Sessions:** registered sessions, role, PRs owned, open tasks, last seen.
- **Activity:** all events in time order, for the cases where the user wants the feed.
- **Selection is shared with the chat:** the MCP tool `get_focus` returns what is selected, so
  "review this" or "what is blocking this group" needs no numbers. A selected desk mark or group
  comes back with its marks (text, who set it) rather than as a pull request.
- **Replies on a closed task:** the text is kept in the task's thread, already read; nothing is
  delivered, the task is not reopened, and the reply says so.

Build stages for the window:

1. Board and inbox in one `ratatui` program, with `claude` beside it in a tmux pane.
2. The same program hosts `claude` in its own embedded terminal pane; tmux is no longer needed.

## 12. Compliance with Claude Code's terms

- The chat is the published `claude` program in a pane, with each user's own login. The desk does
  not modify it, does not read or store its credentials, and does not send prompts on its behalf.
- Integration uses documented extension points only: an MCP server, a plugin with skills and
  hooks, and background commands.
- If a custom-drawn chat on the Agent SDK is wanted later, authentication must be settled first:
  the documentation says third-party products may not offer claude.ai login without approval and
  should use API keys. That is a separate decision.

## 13. MCP tools (first set)

Read: `get_focus`, `list_groups`, `get_group`, `get_pr` (state, events since last seen, notes,
threads, owner, tasks, checks), `get_overview` (everything changed since a time), `list_items`,
`list_sessions`, `get_policy`, `wait_for_changes` (returns when events, answers or tasks arrive).

Write: `add_item`, `close_item`, `set_mark`, `set_groups`, `set_edge`, `link_thread`,
`record_thread_replies`, `mark_seen`, `register_session`, `assign_owner`, `send_task`,
`handoff_pr`, `ack_task`, `finish_task`, `set_merge_mode`, `record_review` (findings against a head), `propose_policy_change`.

## 14. Build order

| Step | Result | Replaces |
|---|---|---|
| 1 | Store, poller with snapshot, board with groups, chains, review tab (read-only) | Hand-written poll script and baseline file |
| 2 | MCP server, inbox, `wait_for_changes`; monitor runs in the tmux layout | Questions in chat, scratchpad drafts |
| 3 | Session registry, ownership, tasks | Routing file, copied session ids |
| 4 | Slack threads: link, track, approve and post, new threads | Thread timestamps in the baseline file |
| 5 | Policy files and the interview | Rules in private memory files |
| 6 | Embedded terminal pane for `claude` inside the desk | tmux layout |

## 15. To verify before building

- That a `SessionStart` hook receives the session id and transcript path, and runs on resume.
- How reliably a background waiting command wakes an idle session, and whether direct messages
  between local sessions can be addressed by registry name.
- That an embedded terminal widget renders Claude Code correctly (step 6 only).
- GitHub API cost of the batched query at 30 PRs every 2 minutes.
- Whether a Slack app token is obtainable; otherwise the token cost of reading threads through
  the connector at the chosen interval.

## 16. Open decisions

- Tool name and repository name.
- Whether `groups.toml` is shared in a team overlay from the start.
- Default merge mode for the user's own PRs when the policy says nothing: `ask` is proposed.

Decided:

- Merge mode is set per PR (`manual`, `ask`, `auto`); ready PRs are marked on the board.
- Slack is read through Claude's connector in the first version.
- Review rules come from a per-repository profile layered on a generic default ruleset.
- The repository contains no organization content.

## 17. Additions from the review by the current monitor sessions

Two running monitor sessions compared the design with their daily work. These additions come
from their answers and amend the sections named.

### Discovery and watching (sections 5, 6)

- **Wider discovery.** Besides own PRs and review requests: PRs and Slack messages that mention
  the user anywhere in the watched repositories and channels, PRs in other organizations listed in
  the config, and bot PRs.
- **Group kind `depends`.** Other people's PRs that a chain depends on are watched without being
  review requests.
- **Base-branch events.** "Main moved", "a pin moved on main", "a merged PR touches files of one of
  our open PRs", and "a PR was merged while the user's change request was open".
- **Stable values only.** Merge state is reported after it holds the same value for two polls,
  since it flips to "unknown" after every push to the base.
- **Checks by name.** Every check run with conclusion, summary and log link, not one CI colour.
- **Repository rules.** The branch ruleset is fetched per base branch (required approvals, strict
  up to date, dismissal of approvals on push, required checks) and used by the ready conditions.
  What counts as an approval is a per-repository policy.
- **Quiet waking.** Events are batched per wake, and events caused by our own sessions' actions
  (our replies, our pushes) do not wake the monitor.

### Reviewing (sections 9b, 13)

- **Diff since a head.** `get_diff(pr, from_head, to_head)`, and a stored per-head diffstat with
  per-file line counts against the base, so "what changed since my review" and "did the base merge
  drop part of the PR" are answerable.
- **Review points.** Each point has who raised it, the monitor's verdict on the claim (valid,
  invalid, unsure) before it becomes a task, and a status set by the monitor (open, addressed),
  because only a model can judge whether a commit answers a point.
- **Review artifacts.** The posted review body and its link are stored with the review record.
- **Evidence.** A table of measurements backing a PR: job or run, the head it ran on, metric,
  result, who measured, and whether the monitor verified it or the developer only claimed it. A
  new head marks earlier evidence stale. Reports from developer sessions carry the same
  verified / claimed flag when shown to the user.
- **Trial merges.** A matrix of our open PRs against their base and against each other, with the
  conflicting files, refreshed when a base moves.
- **Pins.** Besides ancestry: "the pinned commit is on an open PR's branch" (recheck when that PR
  moves) and "the pinned commit is no longer reachable from any branch".

### Merging (section 9a)

- **Conditional standing go.** A per-PR condition in the user's words, stored and evaluated:
  "merge as soon as X approves", "unless new comments appear".
- **Owner confirmation** has a timeout after which the user is asked to override.
- **Update-branch step.** When a repository demands an up-to-date branch, bringing the base in is
  either a task for the owner or an explicitly allowed monitor action, set in the policy, and the
  design records whether that push dismisses approvals in that repository.
- **One monitor per desk.** There is exactly one monitor for everything the user watches; topics
  are separated on the board by groups, not by running several monitors. This works because the
  state is in the store, not in the monitor's context: the monitor loads one PR or group when it
  is in focus, reviews run in subagents, and the monitor can be restarted or compacted without
  losing anything. Migration imports the notes and routing of the sessions that monitor today.

### Slack and people (sections 9, 10)

- **Ping log.** Per PR: person, head, link, time, so a ping goes only to people not yet asked
  about the current head.
- **People table.** GitHub login, Slack id, availability (including what a profile name states),
  and per-person rules, for everyone seen, not only usual reviewers.
- **Reported marker per thread,** separate from last read, so a reply is reported once.
- **Who writes what.** Code replies come from the developer session; review pings and thread
  choice stay with the monitor, which holds the ping log.
- **Outgoing content filter.** Every GitHub and Slack post, from any session, passes a
  configurable filter (for example internal names, local paths, results) before it is sent.
- **Slack reading, cheap by construction.** Reading every tracked thread each round is wasteful:
  each read returns the full parent message. Instead:
  1. One search per watched channel per round: "messages in this channel after the last seen
     time", newest first, concise format, no context. It returns only new messages, thread
     replies included, and nothing when the channel is quiet. Checked on a real channel: a
     morning's new messages came back in one small result.
  2. A full thread read happens only for a thread that the search shows has a new reply and that
     the monitor must answer or quote.
  3. The same search covers discovery: mentions of the user and PR links in threads that are not
     linked to any PR yet.
  4. The search runs in a small helper (a subagent on a small model) that writes new replies to
     the store and returns only a count, so Slack text never accumulates in the monitor's
     context.
  5. Interval adapts: a channel where we are waiting for an answer is read more often than a
     quiet one.
  An app token for the poller stays an optional later improvement.

### Inbox and chat (section 7)

- **A go given in chat counts.** When the user answers in the chat pane what an open item asks,
  the monitor closes the item with the quoted words; the user is never forced to use the inbox.
- **End-of-day digest.** At the end of watch hours the board keeps a summary of what is still
  open; nothing is sent.
- **Follow-up tasks from decisions,** including documents that a decision makes outdated.

### Sessions (sections 3, 8)

- **Ownership by pusher.** The session that pushes a commit is recorded by a git hook; branch
  matching is only the fallback.
- **Delivery state.** A task shows queued, delivered, read, with the reason when a message is held
  (different permission mode) or the session has ended.
- **Monitor's git access.** The edit-denying hook allows read-only and scratch operations that
  reviews need: fetch, worktrees in a scratch folder, trial merges, `git merge-tree`.
- **Background-process registry.** Every long-running command a session starts is listed with
  owner, start time and stop rule, and shown on the board when it outlives its purpose.
- **Launching a session.** The desk can open a reviewer or developer session in another
  repository on request.
