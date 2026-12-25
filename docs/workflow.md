# Working with bantou

bantou is a canvas that Claude, or another agent, uses to show you, in a lasting way, what you need
to handle on your pull requests and your reviews, and a channel for you to answer it. The agent does
all the judging; the desk only shows and relays. Everything below is guidance on using it, not a
required process.

For someone who has never seen it. The monitor on your desk can answer questions from this
page: ask it "how do I use this?". `bantou guide` prints the page.

## What it is

- **One desk**: a terminal window with a board of your pull requests, an inbox of what needs you,
  and a chat.
- **One monitor**: a Claude Code or Codex CLI session beside the board. It reads what happens on your pull
  requests, tells you what matters, drafts replies and posts them after your go. It never writes
  code.
- **Developer sessions**: your other Claude Code or Codex sessions. The owner of a pull request
  does the code work when the monitor sends it a task.

You talk to the monitor; it talks to the sessions. You never copy session ids.

A guided tour: ask the monitor "walk me through the desk". It shows eight steps on the board itself,
explains each in its own words, and goes on when you press `n` or say next. On an empty desk it uses
sample pull requests, which vanish at the end; nothing real is changed.

## First start

### Codex CLI

Install bantou with `cargo install --path .`, sign in to `gh` and `codex`, and run
`bantou init`. Start `bantou desk --chat --agent codex` or `bantou up --agent codex`. Arguments after
`--` go to Codex. Use `bantou monitor --agent codex` to start only the chat for a running desk.

Ask Codex to check changes or to watch for a specific length of time. During a watch it can use
`wait_for_changes` and then `get_changes`. When idle it catches up on your next prompt, including
inbox answers and messages you typed on a row. The Claude-only `--dry-run` flag stops a Codex launch.
Headless reviewers still use Claude Code. For Codex developer sessions see [below](#codex-and-other-agents).

### Claude Code (default)

1. Needs: Rust, the GitHub CLI `gh` (logged in), Claude Code (logged in).
2. `cargo install --path .`, then `bantou install` (adds the hooks to Claude Code; `bantou uninstall`
   removes them).
3. `bantou up` (or `bantou desk --chat` for one window). On a running tmux session, `bantou up` puts the panes back in the layout (desk | monitor in the window `desk`, the poller in `poll`) without killing anything. With no config yet, the first `bantou up` asks the setup
   questions: watch days and hours, merge rules, which posts need your approval, Slack.
   `bantou init` asks them again later.
4. Add pull requests by asking the monitor ("watch owner/repo#12 and #13, merge 12 first"), or by
   hand: `bantou pr add owner/repo#12 --group "my topic"`. Pull requests you open, and reviews asked
   of you, are found by themselves.

Try it without consequences: `bantou --dry-run up`. Nothing leaves the desk; `bantou tried` lists
what the monitor would have done.

## Reading the board

One coloured light per pull request, GitHub's colours: green open, yellow checks running, red failed
or conflicting, grey draft, bright green ✔ ready to merge, purple merged.

| Mark | Meaning |
|---|---|
| `▶` | your move: something waits for you |
| `·` | waiting on others (a reviewer, a session, CI) |
| spinner | a session is working on a task for this pull request (yellow: not read yet, cyan: in work) |
| `◆n` | n inbox items need you |
| `•n` | n events you have not seen |
| `●` | the light |

Select a row: the **details** show the monitor's summary (what you need to know or do; it should say
what the pull request is about in its first line, then your open point, what changed and what was
found, without shorthand you were not given), then the
open inbox items about it. Under it is **the conversation** about that row: type to the monitor
about exactly that pull request or group, and it answers there. The **inbox** ("Needs you") lists
decisions, posts to approve and merge questions.

| Key | Does |
|---|---|
| `↑` `↓`, `←` `→` | move, change tab (`Tab` is for the panes) |
| `t` | type to the monitor about the selected row |
| `i` | go to the inbox and back; there `1`–`9` choose an answer, `t` types one, `x` drops the item |
| `m` | change the merge mode of the pull request: `M` manual, `?` ask, `A` auto |
| `Tab` `Shift+Tab` | go round the panes: board, details, conversation, typing box (in the inbox: list, item); the focused pane has a bright border and the footer names its keys |
| `↑` `↓`, `PgUp` `PgDn` | in the details or the conversation: scroll a line, a page (upwards is older in the conversation); on the board the arrows still move the selection and `PgUp` `PgDn` scroll the details; `Esc` gives the keys back to the board; a new selection starts at the top |
| `F2` | move the keys between the board and the monitor (`c` also goes there) |
| `Enter` | fold a group, or mark a pull request's events as seen |
| `q` | quit |

Where a text is longer than its pane, the bottom-right corner shows where you are (`▼ 12/40` at the
top, `▲▼` in the middle, `▲` at the end) and a thin scrollbar runs along the right edge; nothing
shows when it fits.

**Mouse.** The wheel scrolls the pane under the pointer (over the board it moves the selection), and a
click gives that pane the keys; clicking a board row or an inbox item selects it. The desk captures
the mouse, so to select text to copy, hold **Shift** while dragging (kitty, tmux and most terminals);
in tmux the wheel needs `set -g mouse on`.

## A day's loop

1. Something happens on a pull request: a review, a comment, a failed check, a push to its base.
   The poller sees it without any model.
2. The monitor decides whose move it is and whether it matters. Code work goes to the
   owning session as a task; a question for you goes to the inbox.
3. The session fixes and pushes, then replies to the monitor with the commit.
4. The monitor drafts the reply to the reviewer, shows it in the inbox, and posts it after your go.
5. When the turn is the reviewer's, the monitor asks them to review again.
6. When a pull request is ready, the monitor asks you ("merge?") or merges, by the mode you set. It
   merges only on your go for that exact commit.

Slack, when connected, is read by the monitor through Claude's own connector: threads that name a
watched pull request are tied to it, and what people decide there is kept with their words.

## Developer sessions

- `bantou install` puts the hooks in Claude Code. After that every session registers itself, and the
  one that runs `gh pr create` owns the pull request.
- A session is told when a task waits, and keeps `bantou wait` running in the background to hear
  tasks while idle. It reads them with `bantou task list`.
- It answers with `bantou task reply <id> "text"`, or `--file <path>` for long text, or text on
  stdin. `--done` closes the task. Never `$(...)` in single quotes: the desk refuses it.
- A task that waits on purpose is parked: `bantou task reply <id> "waiting" --wait-for owner/repo#504` (until that pull request merges or closes) or `--wait-until <time>`. The reminders skip it, the board shows a pause, and the session is told when the wait is over.
- It asks the owner something with `bantou task new --pr owner/repo#12 "question"`, and tells the
  monitor a fact with `bantou note owner/repo#12 "text"`.
- **A session never posts on GitHub or Slack.** It sends the text back; the monitor posts it after
  your approval.
- Tasks close by themselves: a question when it is answered, a notice when it is read, a fix when
  its reply names a commit that becomes the head, any task when the pull request merges or closes.

## Standing words

By default the monitor drafts and asks before every post and every merge: a post waits in the inbox
for your go, and a merge waits for your go on that exact commit.

You can grant more, in your own words. A grant holds only for what you name: one pull request, one
group, or a set of pull requests for a goal. It lasts until you take it back, and it does not spread
to anything else. The monitor keeps each grant on the desk as a mark on that pull request or group
(a mark named `posting`, for example), so the board always shows what is allowed where; the narrowest
grant wins. A "post it" in the chat is a go for that one post only.

Examples a user might give (not recommended behaviour, only what the wording can look like):

- "On this pull request, reply to reviewers without asking."
- "Merge this one when it is approved and the checks pass."
- "For these three pull requests, until the release is out: send the fixes, answer reviewers and ask
  them to review again, and come to me only for what is mine."

Your own long-lived rules (when to merge, whom to ask, how to write) go in `monitor.md` in your
config folder (`~/.config/bantou/monitor.md`). The monitor reads it after the built-in rules, and it
wins over them. Repositories can bring their own review rules; without them `rules/default.md`
applies.

## Work that has no pull request yet

The board is pull requests, but a session may work for days on something that is not one yet. It says so:

```sh
bantou work set "Move the controllers" --branch feat/controllers --group chain --job 51405:queued
bantou work set --job 51405:running          # later: what is left out stays as it was
bantou work set --pr owner/name#12           # once there is a pull request
bantou work done                             # take it off
```

(`--as <name>` for an agent without hooks; the monitor can do it for any session with `set_work`.) It
shows on the board as a row `⚙ title · branch · job 51405 running · 3h` under its group (or in an
"At work" section when it names no group on the board); the details list the session, branch and
jobs. It disappears by itself when a watched pull request has that branch or number (the pull
request's own row is the work then), when the session ends, and after a day without an update.

## Headless reviewers

When you ask the monitor for a review ("review #12"), it can start a reviewer: a separate Claude Code
run with `-p`, one per pull request, with a fixed session id. It lives on after the first review, so
you can ask follow-ups ("is the fix right?", "re-check on the new head") and it keeps what it
learned. You never talk to it: you ask the monitor, which asks the reviewer (`ask_reviewer`) and tells
you the answer when it arrives (a `reviewer_answer` change; the answer comes in the background, so the
monitor is not blocked).

- **Cheap.** It runs on a cheaper model (`sonnet` by default), gets a short brief (the review rules and
  the list of changed files), and a follow-up carries only the diff of the commits since its last look.
  Each answer is limited in turns and cost.
- **The whole pull request is in reach.** Before its first answer the desk fetches the pull request's
  head from GitHub (no clone, your checkouts are not touched) into a folder of the reviewer's own next
  to the store (`reviewers/<session id>/head/`) and runs the reviewer there, so Read, Grep and Glob can
  open any file. Every changed file's diff is written to `diff/NNN.diff`; the brief lists all files with
  their +/- counts and shows the smaller diffs in full up to `diff_bytes`, so nothing is cut off and
  nothing is lost. When the head moves, `head/` is refreshed and the new commits' diff is written to
  `delta-<sha>/`. The folder is deleted when the reviewer ends.
- **Safe.** It has read-only tools, no shell, none of your MCP servers and no desk hooks: it cannot post
  on GitHub or Slack, merge, or write code. Its open points are recorded as review points by the desk.
- **Visible.** It shows in the Sessions tab as `reviewer-<repo><number>-…`; `reviewers` lists them with
  state (working, queued, idle), turns, cost and the last answer; `end_reviewer` ends one. A reviewer
  ends by itself when its pull request merges or closes. At most `max_alive` live at once.

```toml
[reviewer]
command = "claude"
model = "sonnet"
max_turns = 12
max_budget_cents = 100     # per answer; 0 means no limit
timeout_seconds = 900
diff_bytes = 60000
max_alive = 4
tools = ["Read", "Grep", "Glob"]
```

### Running tests and cluster jobs (off by default)

A reviewer has no shell. If you turn on `[reviewer.exec]`, it can run the repository's tests and time
the branch against its base, but only through two wrappers of the desk that enforce the limits, never
with a raw shell (it runs with `dontAsk`, so any other command is refused, and without your own
settings and hooks):

- `bantou reviewer-exec head|base -- <command>` runs in the snapshot of the head, or of the base
  branch (fetched when this is on), behind your memory guard (by default `systemd-run --user --scope -q
  -p MemoryMax=4G -p MemorySwapMax=0`), with a time limit per command and in all, no GPU (the CUDA and
  ROCm devices are hidden), and without your GitHub, ssh, Slack and Anthropic credentials in its
  environment. A command that mentions `gh`, `ssh`, `curl`, `push`, `sbatch` and the like is refused.
  That word list is a best effort, not a sandbox: a pull request's tests are its own code, so turn this
  on only for code you would run yourself.
- `bantou reviewer-job submit <script>|status <job>|log <job>` is the only way to the cluster, for GPU
  timing: it submits a script from the reviewer's own folder to `cluster_host` over ssh with
  `submit_options` (by default `--export=ALL,PYTHONDONTWRITEBYTECODE=1`), refuses more than `jobs_max`
  jobs, reads status and the job's output only for jobs it submitted, and records every job id as a note
  on the pull request. The reviewer is told to follow the repository's own job rules and to report a
  branch-versus-base timing table.

```toml
[reviewer.exec]
enabled = false
guard = ["systemd-run", "--user", "--scope", "-q", "-p", "MemoryMax=4G", "-p", "MemorySwapMax=0"]
command_seconds = 1800     # one command
total_seconds = 7200       # all commands of one reviewer
cluster_host = ""          # an ssh name; empty means no jobs
jobs_max = 3
submit_options = ["--export=ALL,PYTHONDONTWRITEBYTECODE=1"]
```

Restart the desk after editing `config.toml`. To follow what a reviewer did, resume its session by id
from the folder it works in (`reviewers` shows the id).

## Working hours and rest

Set the hours in `config.toml` (`bantou init` asks): the days, the hours, and an earlier end on some
weekdays, for example weekdays 08:00 to 20:00 and Fridays at 17:00:

```toml
[schedule]
days = [1, 2, 3, 4, 5]
start_hour = 8
end_hour = 20
day_ends = [{ day = 5, end_hour = 17 }]
rest_interval_seconds = 600
```

Outside those hours, and from `bantou rest --until "Mon 08:57"` until that time (also `17:00`,
`tomorrow 08:00` or a full time; `bantou rest --off` ends it; the monitor can do the same with its
`rest` tool), the monitor rests. The desk shows `☾ resting until …` in the footer. While it rests:

- the monitor's stop hook asks nothing: no `bantou wait`, no changes to read, no summaries to renew;
- `bantou wait --as monitor` does not wake it, and it posts, pushes and merges nothing (such actions
  are denied by the Claude Code hooks). Codex receives instructions to respect rest, and the desk
  defers delivery of new changes. External tools in Codex have their own permissions;
- events still go into the store and show on the desk, and the poller reads GitHub every
  `rest_interval_seconds` instead of every `interval_seconds`.

When the rest ends, everything that came in meanwhile is delivered once, as at any other time.
Restart the desk after editing `config.toml`.

## Codex and other agents

`bantou install --codex` adds the same hooks to Codex (trust them in `/hooks`). An agent without
hooks joins by hand: `bantou join <name>`, `BANTOU_SESSION=<name>` in its environment, and
`bantou task list` before and after each piece of work. See the README.

## When something is wrong

- **A conversation box says "thinking" for ever**: the monitor answered in the chat pane instead of
  on the desk. Its answer must go to the same row with `say`. The monitor's stop hook now blocks until
  it does; if it persists, tell the monitor to answer with `say` on that row.
- **An inbox item is still open after you answered on the desk**: the board shows an open item as your
  move. When you write on the desk about a pull request that has open items, the monitor's stop hook
  makes it `answer_item`, `close_item` or `keep_item` each; `set_summary` warns when a summary hands
  the turn to others while an item is open; and in the inbox such an item is marked "may be out of date".
- **A summary looks old**: the monitor is reminded, never stopped, for this. The monitor's stop hook
  holds a stop only for what you must see: a line of yours on the desk with no answer there, an open
  inbox item you wrote about, a task the session answered and nobody closed, and (at most once an hour)
  a missing `bantou wait`. Stale summaries (a PR's, its group's, the desk's `today`), marks made for an
  older commit and tasks nobody answered come as `reminders` in the next `get_changes` (which `bantou
  wait` prints), each once, a summary again only after half an hour, so they cost no extra turn. What
  makes a summary stale: a review, a comment, a failing check, a merge or close, a task reply, an inbox
  answer or a line of yours. A push, a passed check, a resolved conflict, `behind`, a draft made ready, and
  the `merged` of a merge the monitor started (`mark_merging`) do not; on a draft only its merge or close
  counts. Summaries written within ten seconds of each other are one batch, and `set_summary` renews a
  PR's summary, its group's and the desk's `today` in one call.
- **A session does not receive tasks**: it needs the hooks (`bantou install`, then a new session)
  and a running `bantou wait`. `bantou task list` shows what waits for it; a task with no answer
  for 15 minutes is named to the monitor.
- **The monitor role**: the monitor is the agent that `bantou desk --chat` or `bantou up`
  starts. In another shell, pass `--as monitor`, for example `bantou wait --as monitor`.
- **No config**: only the first `bantou up` (when it creates the tmux session) asks the questions.
  Anything else, such as `bantou desk` or a desk restarted in the running session, runs on defaults
  (every day, all hours) and says so. Run `bantou init`, then restart the poller.
- **The board is behind**: the footer shows when GitHub was last read; `bantou poll --once` reads
  now.
