//! The tools a monitor uses to read and write the desk. Each takes JSON and returns JSON.

use std::collections::HashSet;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};

use crate::config::Config;
use crate::model::PrRef;
use crate::poller::now;
use crate::review;
use crate::sessions::{MsgRow, SessionRow, TaskRow, MONITOR, TASK_KINDS};
use crate::slack::parse_results;
use crate::status::{Light, Turn};
use crate::store::FLAG_MERGING;
use crate::store::{NewItem, Store};
use crate::view::{Board, PrItem, Row, Tab};

/// One tool as the protocol lists it.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema of the arguments.
    pub schema: Value,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": properties, "required": required })
}

const PR_FORMAT: &str = "A pull request as owner/name#number";

pub fn tools() -> Vec<Tool> {
    vec![
        Tool {
            name: "monitor_rules",
            description: "How to run the desk, including the user's own monitor.md. Read at startup when the monitor has no session-start hook.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "get_overview",
            description: "The whole picture: every group with its pull requests (state, what blocks each, who wrote last, your marks, unseen events), the open inbox items and the time of the last poll.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "get_focus",
            description: "What the user has selected on the board right now. Call it when the user says 'this', 'it' or names no pull request.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "get_pr",
            description: "Everything the desk knows about one pull request: state, checks, what blocks it, merge order, who wrote last, your marks, notes from developer sessions, open inbox items and recent events.",
            schema: object(
                json!({ "pr": { "type": "string", "description": PR_FORMAT },
                        "events": { "type": "integer", "description": "How many recent events to return; 10 unless more are needed, at most 50" } }),
                &["pr"],
            ),
        },
        Tool {
            name: "get_group",
            description: "One group: its pull requests in merge order, its edges and its notes.",
            schema: object(json!({ "name": { "type": "string" } }), &["name"]),
        },
        Tool {
            name: "wait_for_changes",
            description: "Watch for up to 45 seconds (0 to check immediately). Returns ready without consuming changes; a scheduled post that is due, or the start of the watch hours, also makes it ready. When ready, call get_changes (it carries them as `clock`). Stop watching if resting.",
            schema: object(json!({ "seconds": { "type": "integer", "minimum": 0, "maximum": 45 } }), &["seconds"]),
        },
        Tool {
            name: "get_changes",
            description: "What happened since you last asked: events by other people on watched pull requests, the user's answers to inbox items, and what the user wrote on the desk about a pull request or group (`user_on_the_desk`, answer each with say). Each is returned once; `answered_items_not_closed` lists the items whose answer you still have to act on and close. Call it after wait_for_changes reports ready. Use `again` to replay the last batch.",
            schema: object(json!({ "again": { "type": "boolean", "description": "Return the last batch once more instead of new changes" } }), &[]),
        },
        Tool {
            name: "list_items",
            description: "Inbox items. Without a status: the open ones.",
            schema: object(json!({ "status": { "type": "string", "enum": ["open", "answered", "done", "dropped", "all"] } }), &[]),
        },
        Tool {
            name: "add_item",
            description: "Put something in the user's inbox. Use it for everything that needs the user: a decision (decide), a Slack post to approve (approve_post), a merge go (merge_go), a question across pull requests (meta), something to know (fyi), or something that stops you (blocked). Keep the title to one line; put the text to approve or the details in the body.",
            schema: object(
                json!({
                    "kind": { "type": "string", "enum": crate::store::ITEM_KINDS },
                    "title": { "type": "string" },
                    "body": { "type": "string" },
                    "options": { "type": "array", "items": { "type": "string" }, "description": "Answers to offer; omit for free text or the defaults of the kind" },
                    "refs": { "type": "array", "items": { "type": "string" }, "description": "What it is about: owner/name#number or group:<name>" },
                    "send_at": { "type": "string", "description": "approve_post only: the exact time to send the post, an absolute date and time with its offset, such as 2030-01-07T09:30:00+09:00. The monitor is woken once at that time; the user sees it on the item." }
                }),
                &["kind", "title"],
            ),
        },
        Tool {
            name: "answer_item",
            description: "Record that the user answered an open inbox item in the chat. `answer` must be the user's own words, quoted, never your summary.",
            schema: object(json!({ "id": { "type": "integer" }, "answer": { "type": "string" } }), &["id", "answer"]),
        },
        Tool {
            name: "close_item",
            description: "Close an inbox item: `done` after you acted on the user's answer, `dropped` when it is no longer needed.",
            schema: object(json!({ "id": { "type": "integer" }, "status": { "type": "string", "enum": ["done", "dropped"] } }), &["id", "status"]),
        },
        Tool {
            name: "set_work",
            description: "Show on the board what a developer session works on that has no pull request yet (the session can do it itself with `bantou work set`). One entry per session: a title, a branch, the group it belongs to, running cluster jobs with their state. What you leave out stays as it was; `clear` takes the entry off. It becomes the pull request's row when a pull request with that branch (or `pr`) is on the board, and goes after a day without an update or when the session ends.",
            schema: object(
                json!({
                    "session": { "type": "string", "description": "The session's name or id, as list_sessions gives it" },
                    "title": { "type": "string", "description": "What it is working on, in a few words (needed the first time)" },
                    "branch": { "type": "string" },
                    "group": { "type": "string", "description": "A group of the board; the entry is shown under it" },
                    "pr": { "type": "string", "description": PR_FORMAT },
                    "jobs": { "type": "array", "items": { "type": "string" }, "description": "`<id>` or `<id>:<state>`, e.g. 51405:running; again with the same id to change its state" },
                    "drop_jobs": { "type": "array", "items": { "type": "string" } },
                    "clear": { "type": "boolean" }
                }),
                &["session"],
            ),
        },
        Tool {
            name: "keep_item",
            description: "Say that an open inbox item still stands although the user wrote on the desk about its pull request since: you read what they wrote and it does not answer or cancel the item. Otherwise answer_item or close_item it.",
            schema: object(json!({ "id": { "type": "integer" } }), &["id"]),
        },
        Tool {
            name: "watch_pr",
            description: "Start watching a pull request, optionally in a group. A review someone asked the user for goes into a group of kind review.",
            schema: object(
                json!({ "pr": { "type": "string", "description": PR_FORMAT }, "group": { "type": "string" },
                        "kind": { "type": "string", "enum": crate::store::GROUP_KINDS, "description": "The kind of a new group; mine when left out" } }),
                &["pr"],
            ),
        },
        Tool {
            name: "send_task",
            description: "Send work or a question to the session that owns a pull request. This is how 'fix it', 'reply to that', 'rebase' and review questions leave your hands: you never do them yourself. The task is a thread: the session can answer or ask back, and its messages arrive in get_changes.",
            schema: object(
                json!({
                    "pr": { "type": "string", "description": PR_FORMAT },
                    "kind": { "type": "string", "enum": TASK_KINDS },
                    "text": { "type": "string", "description": "What is needed, with the user's own words quoted when they gave an instruction" },
                    "to": { "type": "string", "description": "A session name, when the task should not go to the owner of the pull request" }
                }),
                &["kind", "text"],
            ),
        },
        Tool {
            name: "reply_task",
            description: "Add a message to a task thread, close it, or both. On a task that is already closed the text is only recorded in its thread (the task stays closed, nothing is sent). Close as `done` when the result is confirmed, `dropped` when it is no longer needed.",
            schema: object(
                json!({ "id": { "type": "integer" }, "text": { "type": "string" }, "close": { "type": "string", "enum": ["done", "dropped"] },
                        "wait_for": { "type": "string", "description": "Park the task until this pull request (owner/name#number) merges or closes; `none` unparks. A parked task is left out of the stop-hook reminders, shows a pause on the board, and its session is told when the wait is over." },
                        "wait_until": { "type": "string", "description": "Park the task until this time (RFC 3339, e.g. 2030-01-02T15:00:00Z)" } }),
                &["id"],
            ),
        },
        Tool {
            name: "list_tasks",
            description: "Open tasks with their last message; with `id`, one task with its whole thread.",
            schema: object(
                json!({ "id": { "type": "integer" }, "pr": { "type": "string" }, "all": { "type": "boolean", "description": "Include closed tasks" } }),
                &[],
            ),
        },
        Tool {
            name: "list_sessions",
            description: "The Claude sessions the desk knows: name, folder, whether they run, the pull requests they own and their unread messages.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "assign_pr",
            description: "Make a session the owner of a pull request (its tasks go there), or with `follow_only` have the session told when that pull request merges, closes or gets new commits.",
            schema: object(
                json!({ "pr": { "type": "string", "description": PR_FORMAT }, "session": { "type": "string" }, "follow_only": { "type": "boolean" } }),
                &["pr", "session"],
            ),
        },
        Tool {
            name: "rest",
            description: "Rest until a time, for when the user says to stop for the evening or the weekend: until the end, the stop hook asks nothing of you, `bantou wait` does not wake you, you post and merge nothing, and the poller slows down. Events still go into the store and show on the desk; when the rest ends they are delivered once. `until` is 17:00, Mon 08:57, tomorrow 08:00 or an RFC 3339 time (local); `off` ends it now; with neither, it says whether you rest.",
            schema: object(json!({ "until": { "type": "string" }, "off": { "type": "boolean" } }), &[]),
        },
        Tool {
            name: "walkthrough",
            description: "Teach a new user the desk, step by step; offer it when they ask how to start or the desk is empty. `step` 1 to 8 shows that step: the desk selects the row it is about and shows a `tour` mark with its text. Explain the step in the chat in your own words, and skip what the user already knows. The user presses n on the desk, which reaches you as a line about `desk:tour`, or says next: call the next step. Step 0 ends the tour and removes the sample pull requests (made only on a desk with none of the user's own). Nothing real is changed.",
            schema: object(json!({ "step": { "type": "integer", "description": "1 to 8, or 0 to end" } }), &["step"]),
        },
        Tool {
            name: "say",
            description: "Answer the user in the conversation of one pull request or group on the desk, which they see when they select it. Use it for every line the user wrote there (get_changes gives them as `user_on_the_desk`); your chat stays for what is about no single target.",
            schema: object(
                json!({ "about": { "type": "string", "description": "owner/name#number, group:<name> or desk:<mark name>, as the user's line gave it" },
                        "text": { "type": "string", "description": "Short and plain, as you would answer in the chat" } }),
                &["about", "text"],
            ),
        },
        Tool {
            name: "set_mark",
            description: "Show something of your own on a pull request, a group or the whole desk: a named, coloured mark on the board with a text in the details. You choose the name and what it means (hold, waiting, evidence, pin, overlap, risk, anything); the desk only shows it. A mark of the same name is replaced; an empty `text` takes it off. Three switches make the desk act on a mark, all off unless you set them: `holds_merge` (not ready to merge while it stands), `turn` (whose move it is, until somebody else writes on the pull request), `excuses_check` (that failed check does not count). `at_head` ties the mark to the current commit, and it shows as outdated once newer commits exist.",
            schema: object(
                json!({
                    "target": { "type": "string", "description": "owner/name#number, group:<name>, or `desk` for what is about no single pull request (an open question to someone, a promise you made, what was done today, the handoff)" },
                    "name": { "type": "string", "description": "Short; it is the tag on the board" },
                    "text": { "type": "string" },
                    "colour": { "type": "string", "enum": crate::marks::COLOURS },
                    "holds_merge": { "type": "boolean" },
                    "turn": { "type": "string", "enum": crate::marks::TURNS },
                    "excuses_check": { "type": "string", "description": "The check's name as get_pr gives it" },
                    "at_head": { "type": "boolean" }
                }),
                &["target", "name", "text"],
            ),
        },
        Tool {
            name: "ask_reviewer",
            description: "Ask the headless reviewer of a pull request a question; the first question starts it (a cheaper model, a short brief of review_rules and the diff, read-only tools; it cannot post, merge or write code). Later questions resume it with its context, and carry only the diff of new commits if the head moved. Use it when the user asks for a review (`review this pull request`) or a follow-up (`is the fix right?`, `re-check on the new head`). It answers in the background: the answer comes as a `reviewer_answer` change, its points are recorded as review points, and you relay both to the user. Reviewers are reached only through you.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT }, "text": { "type": "string", "description": "The question, or `review this pull request`" } }), &["pr", "text"]),
        },
        Tool {
            name: "reviewers",
            description: "The reviewers alive: pull request, model, state (working, queued, idle), turns, cost so far, and the last answer in full.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "end_reviewer",
            description: "End the reviewer of a pull request now. They also end by themselves when the pull request merges or closes.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT } }), &["pr"]),
        },
        Tool {
            name: "set_summary",
            description: "Renew a pull request's `summary` mark and, in the same call, the `summary` of its group and the desk's `today`, so the three cannot drift apart. `text` is the pull request's summary (tied to its current head; `turn` as in set_mark); `group_text` renews the summary of every group the pull request is in; `today` renews the desk's `today` mark. Leave out what did not change.",
            schema: object(
                json!({
                    "pr": { "type": "string", "description": PR_FORMAT },
                    "text": { "type": "string", "description": "The pull request's summary" },
                    "turn": { "type": "string", "enum": crate::marks::TURNS },
                    "group_text": { "type": "string", "description": "The summary of the group or groups it is in" },
                    "today": { "type": "string", "description": "The desk's `today` mark" }
                }),
                &["pr", "text"],
            ),
        },
        Tool {
            name: "set_merge_mode",
            description: "How a pull request is merged once it is ready: `manual` (the user merges), `ask` (the desk asks the user in the inbox, the default) or `auto` (you are told to merge it). Set `auto` when the user says to merge it once it is ready.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT }, "mode": { "type": "string", "enum": crate::store::MERGE_MODES } }), &["pr", "mode"]),
        },
        Tool {
            name: "mark_merging",
            description: "Call it right after you started the merge of a pull request, so the board shows it as being merged. Merge only on the user's go for that head or a `merge_now` change, and always with the command given there.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT } }), &["pr"]),
        },
        Tool {
            name: "review_rules",
            description: "The rules a review of this pull request must follow: the repository's own rule files at the base branch, or the default rules when it has none. Give the result to whoever reviews.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT } }), &["pr"]),
        },
        Tool {
            name: "review_points",
            description: "The points a review raised on a pull request. `add` records new ones; `set` changes a state: `addressed` when the author says it is fixed, `verified` when the fix was checked on the new commits, `wontfix` when it was decided not to act, `invalid` when the point turned out not to be a problem. Returns the points not settled (`all` for every point).",
            schema: object(
                json!({
                    "pr": { "type": "string", "description": PR_FORMAT },
                    "add": { "type": "array", "items": { "type": "object", "properties": { "text": { "type": "string" }, "place": { "type": "string", "description": "file:line or a link" } }, "required": ["text"] } },
                    "set": { "type": "array", "items": { "type": "object", "properties": { "id": { "type": "integer" }, "status": { "type": "string", "enum": review::POINT_STATES } }, "required": ["id", "status"] } },
                    "all": { "type": "boolean" }
                }),
                &["pr"],
            ),
        },
        Tool {
            name: "slack_due",
            description: "The Slack searches that read what is new, with their exact arguments: the messages that mention the user, anywhere; the replies in threads the user takes part in; and, only if the user asked for one, every watched channel. Call it when `bantou wait` says Slack is due or the user asks about Slack. `force` gives the searches whatever the interval. ",
            schema: object(json!({ "force": { "type": "boolean" } }), &[]),
        },
        Tool {
            name: "watch_slack_channel",
            description: "Read a whole Slack channel too, beyond the user's mentions and threads, only when the user asks for it: every message of a busy channel costs tokens. `stop` stops reading it.",
            schema: object(json!({ "id": { "type": "string", "description": "The channel id, C…" }, "name": { "type": "string" }, "stop": { "type": "boolean" } }), &["id"]),
        },
        Tool {
            name: "slack_record",
            description: "Hand over the result blocks of the Slack search that are worth keeping, as they came; the desk reads the messages out of them and marks Slack as read up to `seen_until`. A thread that contains the link of a watched pull request is tied to it by the desk; the result lists new messages in threads tied to nothing.",
            schema: object(
                json!({ "results": { "type": "string", "description": "Whole result blocks, unchanged; empty when none is worth keeping" },
                        "seen_until": { "type": "string", "description": "The largest Message_ts you read on this page" } }),
                &["results", "seen_until"],
            ),
        },
        Tool {
            name: "link_thread",
            description: "Tie a Slack thread to pull requests or groups: an existing thread, or one you just posted after the user approved it. Its messages then show on those pull requests.",
            schema: object(
                json!({
                    "channel": { "type": "string" }, "thread_ts": { "type": "string" }, "url": { "type": "string" }, "title": { "type": "string" },
                    "targets": { "type": "array", "items": { "type": "string" }, "description": "owner/name#number or group:<name>" }
                }),
                &["channel", "thread_ts", "targets"],
            ),
        },
        Tool {
            name: "record_decision",
            description: "Keep a decision or a piece of information somebody gave, in Slack, on GitHub or in the chat, so it is not lost: `text` is their own words, `source` the link to where they said it. A go with a condition (`merge once X approves`) is kept here too: you watch for the condition and act when it holds, then close_decision.",
            schema: object(
                json!({ "text": { "type": "string" }, "by": { "type": "string" }, "source": { "type": "string" },
                        "refs": { "type": "array", "items": { "type": "string" }, "description": "owner/name#number or group:<name>" } }),
                &["text", "by", "refs"],
            ),
        },
        Tool {
            name: "close_decision",
            description: "Mark a recorded decision as used up or no longer valid, for example a go that was for one merge and is spent.",
            schema: object(json!({ "id": { "type": "integer" } }), &["id"]),
        },
        Tool {
            name: "record_ping",
            description: "Call it before you ask a person again about a pull request: it records the ping, or refuses when that person was pinged too recently.",
            schema: object(
                json!({ "pr": { "type": "string", "description": PR_FORMAT }, "person": { "type": "string" },
                        "place": { "type": "string", "description": "Where: a thread link or `github`" },
                        "force": { "type": "boolean", "description": "Only when the user said to ping again" } }),
                &["pr", "person"],
            ),
        },
        Tool {
            name: "people",
            description: "Who is who: name, GitHub login, Slack id and a note. With `name`, stores or completes one person first. The note holds what to remember: which repositories they review, when not to ping them.",
            schema: object(json!({ "name": { "type": "string" }, "github": { "type": "string" }, "slack": { "type": "string" }, "note": { "type": "string" } }), &[]),
        },
        Tool {
            name: "set_groups",
            description: "Arrange the board: you decide which pull requests belong together, and it takes effect at once. Each group given gets exactly the members listed, in that order; a group with no `prs` is removed. `replace_all` first removes every group, so the board is only what you give (with no groups: every pull request on its own). Regroup whenever the user asks for another arrangement.",
            schema: object(
                json!({
                    "groups": { "type": "array", "items": { "type": "object", "properties": {
                        "name": { "type": "string" },
                        "kind": { "type": "string", "enum": crate::store::GROUP_KINDS, "description": "mine: the user's own work, also when the chain holds a few pull requests of others; review: pull requests the user reviews; depends: others' work the user's work waits for" },
                        "prs": { "type": "array", "items": { "type": "string" }, "description": "Members, in the order to show them" },
                        "edges": { "type": "array", "description": "`from` is always the one that comes first: from merge_before to; from base_of to (to is stacked on from); from pinned_by to (to pins a commit of from)", "items": { "type": "object", "properties": {
                            "from": { "type": "string" }, "kind": { "type": "string", "enum": crate::store::EDGE_KINDS }, "to": { "type": "string" }
                        }, "required": ["from", "kind", "to"] } }
                    }, "required": ["name", "prs"] } },
                    "replace_all": { "type": "boolean" }
                }),
                &["groups"],
            ),
        },
    ]
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key).and_then(Value::as_str).with_context(|| format!("`{key}` is required and must be text"))
}

fn optional_text<'a>(args: &'a Value, key: &str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn list(args: &Value, key: &str) -> Vec<String> {
    args.get(key)
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn light_name(light: Light) -> &'static str {
    match light {
        Light::Merged => "merged",
        Light::Closed => "closed",
        Light::Unknown => "not polled yet",
        Light::Draft => "draft",
        Light::Healthy => "open, checks green",
        Light::Ready => "ready to merge",
        Light::Merging => "being merged",
        Light::Pending => "checks running",
        Light::Failing => "failing or blocked",
    }
}

fn pr_json(item: &PrItem) -> Value {
    let waiting = item.waiting.map(|waiting| {
        match waiting.turn {
            Some(turn) => json!({ "turn_by_your_mark": if turn == Turn::Ours { "ours" } else { "theirs" }, "hours": waiting.hours, "stale": waiting.is_stale() }),
            None => json!({ "last_word": if waiting.last_by_us { "the user's side" } else { "the other side" }, "hours_ago": waiting.hours }),
        }
    });
    let marks: Vec<Value> = item
        .marks
        .iter()
        .map(|mark| json!({ "name": mark.name, "text": mark.text, "outdated_since_new_commits": mark.outdated(&item.head_sha).then_some(true) }))
        .collect();
    json!({
        "pr": item.pr.to_string(),
        "title": item.title,
        "author": item.author,
        "state": light_name(item.light),
        "not_ready_because": item.blockers,
        "must_merge_after": item.after.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "merge_mode": item.merge_mode,
        "unseen_events": item.news,
        "waiting": waiting,
        "marks": marks,
    })
}

fn event_json(event: &crate::store::EventRow) -> Value {
    let summary = match event.summary.char_indices().nth(EVENT_TEXT) {
        Some((cut, _)) => format!("{}…", &event.summary[..cut]),
        None => event.summary.clone(),
    };
    json!({ "pr": event.pr.to_string(), "kind": event.kind, "by": event.actor, "summary": summary, "url": event.url, "at": event.at })
}

fn overview(store: &Store, config: &Config) -> Result<Value> {
    let board = Board::load(store, Utc::now())?;
    let mut groups: Vec<Value> = Vec::new();
    for tab in [Tab::Groups, Tab::Review] {
        for row in board.rows(store, tab, &HashSet::new())? {
            match row {
                Row::Group { name, kind, .. } => groups.push(json!({ "group": name, "kind": kind, "prs": [], "work": [] })),
                Row::Work { work, .. } => {
                    if let Some(list) = groups.last_mut().and_then(|group| group["work"].as_array_mut()) {
                        let jobs: Vec<Value> = work.jobs.iter().map(|job| json!({ "id": job.id, "state": job.state })).collect();
                        list.push(json!({ "session": work.name, "title": work.title, "branch": work.branch, "pr": work.pr, "jobs": jobs, "updated_at": work.updated_at }));
                    }
                }
                Row::Pr(item) => {
                    if let Some(prs) = groups.last_mut().and_then(|group| group["prs"].as_array_mut()) {
                        prs.push(pr_json(&item));
                    }
                }
                Row::Mark { .. } | Row::Event { .. } => {}
            }
        }
    }
    // Titles only: the body of an item is read with list_items when it is needed.
    let items: Vec<Value> = store
        .items(Some("open"))?
        .into_iter()
        .map(|item| json!({ "id": item.id, "kind": item.kind, "title": item.title, "refs": item.refs }))
        .collect();
    // The user's rules for what may be posted or merged without asking them first.
    let ask_before = |needed: bool| if needed { "the user approves each one in the inbox (approve_post)" } else { "post without asking" };
    let policy = json!({
        "github_replies": ask_before(config.reply.approve_github),
        "slack_posts": ask_before(config.reply.approve_slack),
        "merge_method": config.merge.method,
    });
    let all_marks = store.marks()?;
    let shown = |marks: Option<&Vec<crate::marks::Mark>>| {
        marks.into_iter().flatten().map(|mark| json!({ "name": mark.name, "text": mark.text, "by": mark.by })).collect::<Vec<_>>()
    };
    for group in &mut groups {
        let marks = shown(all_marks.get(&format!("group:{}", group["group"].as_str().unwrap_or_default())));
        group["marks"] = json!(marks);
    }
    let old = board
        .old_minutes
        .map(|minutes| format!("GitHub was last read {minutes} minutes ago: states here may be wrong; is `bantou poll` running?"));
    Ok(
        json!({ "warning": old, "desk_marks": shown(all_marks.get(crate::marks::DESK)), "groups": groups, "open_items": items, "policy": policy, "last_poll": store.meta("last_poll")? }),
    )
}

/// Events returned with a pull request unless the caller asks for more.
const DEFAULT_EVENTS: u64 = 10;
/// Characters of an event's text kept in tool results; its link leads to the rest.
const EVENT_TEXT: usize = 240;

/// The session that owns a pull request, with whether it still runs.
fn owner_json(store: &Store, pr: &PrRef) -> Result<Value> {
    let Some(id) = store.owner(pr)? else { return Ok(Value::Null) };
    Ok(match store.session(&id)? {
        Some(session) => {
            json!({ "name": session.name, "running": session.running(&crate::sessions::process_alive), "last_seen": session.last_seen })
        }
        None => json!({ "name": id }),
    })
}

/// A task with its last message, or with the whole thread.
fn task_json(store: &Store, task: &TaskRow, thread: bool) -> Result<Value> {
    let messages = store.messages(task.id)?;
    let line = |message: &MsgRow| -> Result<Value> {
        Ok(json!({ "from": store.address_name(&message.from)?, "text": message.text, "at": message.at, "read": message.read }))
    };
    let mut value = json!({
        "id": task.id,
        "kind": task.kind,
        "pr": task.pr,
        "from": store.address_name(&task.from)?,
        "to": store.address_name(&task.to)?,
        "status": task.status,
        "messages": messages.len(),
    });
    if !task.closed_reason.is_empty() {
        value["closed"] = json!(task.closed_reason);
    }
    if thread {
        value["thread"] = Value::Array(messages.iter().map(line).collect::<Result<Vec<_>>>()?);
        if !task.closed_reason.is_empty() {
            value["thread"]
                .as_array_mut()
                .expect("a thread is a list")
                .push(json!({ "from": "desk", "text": format!("closed: {}", task.closed_reason) }));
        }
    } else if let Some(last) = messages.last() {
        value["last"] = line(last)?;
    }
    Ok(value)
}

/// Where a task of the monitor goes: the named session, or the owner of the pull request.
fn task_target(store: &Store, pr: Option<&PrRef>, to: &str) -> Result<SessionRow> {
    if !to.is_empty() {
        return store.session(to)?.with_context(|| format!("there is no session `{to}`; see list_sessions"));
    }
    let pr = pr.context("give `pr` or `to`")?;
    let owner = store.owner(pr)?.with_context(|| {
        format!("no session owns {pr}. Ask the user which session works on it (list_sessions shows them), then assign_pr.")
    })?;
    store.session(&owner)?.with_context(|| format!("the owner of {pr} is not a known session"))
}

/// Drops what carries no information: nulls, empty texts, empty lists and empty objects.
fn compact(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, compact(value)))
                .filter(|(_, value)| match value {
                    Value::Null => false,
                    Value::String(text) => !text.is_empty(),
                    Value::Array(list) => !list.is_empty(),
                    Value::Object(map) => !map.is_empty(),
                    _ => true,
                })
                .collect(),
        ),
        Value::Array(list) => Value::Array(list.into_iter().map(compact).collect()),
        other => other,
    }
}

fn pr_details(store: &Store, pr: &PrRef, events: u64) -> Result<Value> {
    let id = store.require_pr_id(pr)?;
    let board = Board::load(store, Utc::now())?;
    let rows = board.rows(store, Tab::Groups, &HashSet::new())?.into_iter().chain(board.rows(store, Tab::Review, &HashSet::new())?);
    let item = rows
        .filter_map(|row| if let Row::Pr(item) = row { Some(item) } else { None })
        .find(|item| item.id == id)
        .with_context(|| format!("{pr} is no longer on the board"))?;
    let row = store.get_pr(pr)?.context("pull request row missing")?;
    let mut details = pr_json(&item);
    let reference = pr.to_string();
    // Passed checks are only counted; the ones that need attention are named with their link.
    let checks = store.checks(id)?;
    let passed = checks.iter().filter(|check| matches!(check.conclusion.as_str(), "SUCCESS" | "SKIPPED" | "NEUTRAL")).count();
    let not_passed: Vec<Value> = checks
        .iter()
        .filter(|check| !matches!(check.conclusion.as_str(), "SUCCESS" | "SKIPPED" | "NEUTRAL"))
        .map(|check| {
            let result = if item.marks.iter().any(|mark| mark.excuses_check == check.name) {
                "EXCUSED_BY_A_MARK"
            } else {
                check.conclusion.as_str()
            };
            json!({ "name": check.name, "result": result, "url": check.url })
        })
        .collect();
    let points = store.points(pr)?;
    let count = |state: &str| points.iter().filter(|point| point.status == state).count();
    let extra = json!({
        "url": row.url,
        "head": row.head_sha,
        "head_branch": row.head_branch,
        "base_branch": row.base_branch,
        "diff": format!("+{}/−{} in {} files", row.additions, row.deletions, row.changed_files),
        "review_decision": row.review_decision,
        "unresolved_threads": row.unresolved_threads,
        "checks_passed": passed,
        "checks_not_passed": not_passed,
        "notes": store.notes(&reference)?.into_iter().map(|(at, by, text)| json!({ "at": at, "by": by, "text": text })).collect::<Vec<_>>(),
        "open_items": store.items(Some("open"))?.into_iter().filter(|item| item.refs.contains(&reference) && !item.action.contains("\"do\":\"group\""))
            .map(|item| json!({ "id": item.id, "kind": item.kind, "title": item.title })).collect::<Vec<_>>(),
        "recent_events": store.pr_events(id, events as usize)?.iter().map(event_json).collect::<Vec<_>>(),
        "review_requested_from": store.flags(crate::store::FLAG_REVIEW_REQUESTED)?.remove(&id),
        "owner_session": owner_json(store, pr)?,
        "review_points": json!({ "open": count("open"), "addressed_not_yet_verified": count("addressed") }),
        "slack_threads": store.threads_of(&reference)?.into_iter()
            .map(|(url, title, channel, thread_ts)| json!({ "url": url, "title": title, "channel": channel, "thread_ts": thread_ts })).collect::<Vec<_>>(),
        "decisions": store.decisions(Some(&reference))?,
        "pings": store.pings(&reference)?.into_iter().map(|(person, place, at)| json!({ "person": person, "place": place, "at": at })).collect::<Vec<_>>(),
        "open_tasks": store.tasks(Some(&reference), false)?.iter().map(|task| task_json(store, task, false)).collect::<Result<Vec<_>>>()?,
    });
    if let (Some(details), Some(extra)) = (details.as_object_mut(), extra.as_object()) {
        details.extend(extra.clone());
    }
    Ok(details)
}

fn group_details(store: &Store, name: &str) -> Result<Value> {
    let group = store.group_by_name(name)?.with_context(|| format!("there is no group `{name}`"))?;
    let board = Board::load(store, Utc::now())?;
    let tab = if group.kind == "review" { Tab::Review } else { Tab::Groups };
    let mut members = Vec::new();
    let mut inside = false;
    for row in board.rows(store, tab, &HashSet::new())? {
        match row {
            Row::Group { name: header, .. } => inside = header == name,
            Row::Pr(item) if inside => members.push(pr_json(&item)),
            _ => {}
        }
    }
    let member_names: HashSet<String> = members.iter().filter_map(|member| member["pr"].as_str().map(str::to_string)).collect();
    let edges: Vec<Value> = store
        .edges()?
        .into_iter()
        .filter(|edge| member_names.contains(&edge.from.to_string()) || member_names.contains(&edge.to.to_string()))
        .map(|edge| json!({ "from": edge.from.to_string(), "kind": edge.kind, "to": edge.to.to_string(), "detail": edge.detail }))
        .collect();
    let notes: Vec<Value> =
        store.notes(&format!("group:{name}"))?.into_iter().map(|(at, by, text)| json!({ "at": at, "by": by, "text": text })).collect();
    Ok(json!({ "group": group.name, "kind": group.kind, "prs": members, "edges": edges, "notes": notes }))
}

/// Runs the tool `name` with `args`; `session` names the caller in what it writes.
pub fn call(store: &mut Store, config: &Config, session: &str, name: &str, args: &Value) -> Result<Value> {
    dispatch(store, config, session, name, args).map(compact)
}

/// How the monitor reads Slack: said with every `slack_due` result.
const SLACK_HOW: &str = "Make each Slack search (public and private) in `searches` with exactly its arguments; in the \
searches put your own Slack user id (the search tool's description names it) for USER_ID. Then call \
slack_record once per page with `seen_until` = the largest Message_ts of the page and `results` = only the result blocks \
worth keeping, each whole and unchanged from `### Result` to `---`: those whose permalink has a thread_ts listed in \
`linked_threads`, those with a pull request link, those that mention or answer the user, and those about a watched pull \
request or group. Leave out everything else. The message whose Message_ts equals `latest` was recorded before. When a \
search gives a cursor for a next page, search again with that cursor. When a message asks the user to review a pull \
request, watch_pr it into a group of kind review (unless it is watched already) and tell the user who asked.";

/// Characters of an unlinked message returned to the monitor.
const UNLINKED_TEXT: usize = 160;

fn dispatch(store: &mut Store, config: &Config, session: &str, name: &str, args: &Value) -> Result<Value> {
    let slack = &config.slack;
    match name {
        "rest" => {
            let now = chrono::Utc::now();
            if args.get("off").and_then(Value::as_bool) == Some(true) {
                crate::rest::stop(store)?;
            } else if !optional_text(args, "until").is_empty() {
                let until = crate::rest::parse_until(optional_text(args, "until"), chrono::Local::now())?;
                anyhow::ensure!(until > now, "that time is already past");
                crate::rest::start(store, until)?;
            }
            Ok(json!({ "resting": crate::rest::status(store, &config.schedule, now)? }))
        }
        "walkthrough" => crate::tour::walkthrough(
            store,
            args.get("step").and_then(Value::as_i64).context("`step` is required and must be a number")?,
            &now(),
        ),
        "say" => {
            let about = text(args, "about")?;
            store.add_desk_msg(about, "agent", text(args, "text")?, &now())?;
            Ok(json!({ "said": about }))
        }
        "set_mark" => {
            let target = text(args, "target")?;
            let head = match target.strip_prefix("group:") {
                _ if target == crate::marks::DESK => String::new(),
                Some(group) => {
                    store.group_by_name(group)?.with_context(|| format!("there is no group `{group}`"))?;
                    String::new()
                }
                None => store.get_pr(&PrRef::parse(target)?)?.with_context(|| format!("{target} is not watched"))?.head_sha,
            };
            let flag = |name: &str| args.get(name).and_then(Value::as_bool) == Some(true);
            let mark = crate::marks::Mark {
                name: text(args, "name")?.to_string(),
                text: optional_text(args, "text").to_string(),
                colour: optional_text(args, "colour").to_string(),
                holds_merge: flag("holds_merge"),
                turn: optional_text(args, "turn").to_string(),
                excuses_check: optional_text(args, "excuses_check").to_string(),
                head: if flag("at_head") { head } else { String::new() },
                at: now(),
                by: session.to_string(),
            };
            store.set_mark(target, &mark)?;
            Ok(json!({ "target": target, "mark": mark.name, "shown": !mark.text.trim().is_empty() }))
        }
        "ask_reviewer" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            let (id, fresh) = crate::reviewer::ask(store, config, &pr, text(args, "text")?, &now())?;
            crate::reviewer::spawn_runner(&id)?;
            Ok(
                json!({ "pr": pr.to_string(), "reviewer": id, "started": fresh, "note": "It answers in the background; the answer comes as a reviewer_answer change." }),
            )
        }
        "reviewers" => crate::reviewer::list(store),
        "end_reviewer" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            Ok(json!({ "pr": pr.to_string(), "ended": store.end_reviewer(&pr.to_string(), "ended by the monitor", &now())? }))
        }
        "set_summary" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            let row = store.get_pr(&pr)?.with_context(|| format!("{pr} is not watched"))?;
            let at = now();
            let mark = |name: &str, text: &str, head: &str, turn: &str| crate::marks::Mark {
                name: name.to_string(),
                text: text.to_string(),
                head: head.to_string(),
                turn: turn.to_string(),
                at: at.clone(),
                by: session.to_string(),
                ..Default::default()
            };
            store
                .set_mark(&pr.to_string(), &mark(crate::marks::SUMMARY, text(args, "text")?, &row.head_sha, optional_text(args, "turn")))?;
            let mut renewed = vec![pr.to_string()];
            if !optional_text(args, "group_text").is_empty() {
                for group in store.groups()? {
                    if store.group_members(group.id)?.contains(&row.id) {
                        let target = format!("group:{}", group.name);
                        store.set_mark(&target, &mark(crate::marks::SUMMARY, optional_text(args, "group_text"), "", ""))?;
                        renewed.push(target);
                    }
                }
            }
            if !optional_text(args, "today").is_empty() {
                store.set_mark(crate::marks::DESK, &mark("today", optional_text(args, "today"), "", ""))?;
                renewed.push("desk:today".to_string());
            }
            let mut answer = json!({ "renewed": renewed });
            // `theirs` says somebody else must move, but an open item is the user's move.
            let open = store.open_items_about(&pr.to_string())?;
            if optional_text(args, "turn") == "theirs" && !open.is_empty() {
                let named: Vec<String> = open.iter().map(|(id, title)| format!("#{id} \"{title}\"")).collect();
                answer["warning"] = json!(format!(
                    "{pr} still has open inbox items ({}), so the board shows it as waiting on the user although you set turn=theirs. If the user answered them, answer_item or close_item them; if they still stand, say so in the summary.",
                    named.join(", ")
                ));
            }
            Ok(answer)
        }
        "set_merge_mode" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            store.set_merge_mode(store.require_pr_id(&pr)?, text(args, "mode")?)?;
            Ok(json!({ "pr": pr.to_string(), "merge_mode": text(args, "mode")? }))
        }
        "mark_merging" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            let row = store.get_pr(&pr)?.with_context(|| format!("{pr} is not watched"))?;
            store.set_flag(row.id, FLAG_MERGING, Some(&row.head_sha))?;
            Ok(json!({ "pr": pr.to_string(), "merging_head": row.head_sha }))
        }
        "review_rules" => review::rules(store, &config.gh, &config.review, &PrRef::parse(text(args, "pr")?)?),
        "review_points" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            for point in args.get("add").and_then(Value::as_array).cloned().unwrap_or_default() {
                store.add_point(&pr, text(&point, "text")?, optional_text(&point, "place"), session, &now())?;
            }
            for change in args.get("set").and_then(Value::as_array).cloned().unwrap_or_default() {
                store.set_point(change.get("id").and_then(Value::as_i64).context("`id` is required")?, text(&change, "status")?)?;
            }
            let all = args.get("all").and_then(Value::as_bool) == Some(true);
            let points: Vec<_> =
                store.points(&pr)?.into_iter().filter(|point| all || matches!(point.status.as_str(), "open" | "addressed")).collect();
            Ok(json!({ "points": points }))
        }
        "watch_slack_channel" => {
            if args.get("stop").and_then(Value::as_bool) == Some(true) {
                store.unwatch_channel(text(args, "id")?)?;
                return Ok(json!({ "stopped": text(args, "id")? }));
            }
            store.watch_channel(text(args, "id")?, optional_text(args, "name"))?;
            Ok(json!({ "watched": text(args, "id")? }))
        }
        "slack_due" => {
            let force = args.get("force").and_then(Value::as_bool) == Some(true);
            let Some(due) = store.slack_due(Utc::now(), slack, force)? else {
                return Ok(json!({ "note": "Slack is not due yet; pass force to read it now" }));
            };
            let search = |keywords: Vec<String>, filters: String| {
                json!({
                    "keywords": keywords, "filters": filters, "after": due.after.to_string(), "sort": "timestamp", "sort_dir": "asc",
                    "response_format": "detailed", "include_context": false, "limit": 20, "natural_language_query": "",
                })
            };
            // The user's mentions anywhere, and the replies in threads the user takes part in.
            let mut searches =
                vec![search(vec!["<@USER_ID>".to_string()], String::new()), search(Vec::new(), "with:<@USER_ID> is:thread".to_string())];
            if !due.channels.is_empty() {
                // The same filter repeated means "any of these channels", so one search reads them all.
                searches
                    .push(search(Vec::new(), due.channels.iter().map(|channel| format!("in:<#{channel}>")).collect::<Vec<_>>().join(" ")));
            }
            Ok(json!({ "searches": searches, "latest": due.latest, "linked_threads": store.linked_threads()?, "how": SLACK_HOW }))
        }
        "slack_record" => {
            let recorded =
                store.record_slack(&parse_results(optional_text(args, "results"))?, optional_text(args, "seen_until"), &now())?;
            let unlinked: Vec<Value> = recorded
                .unlinked
                .iter()
                .map(|message| {
                    let brief: String = message.text.chars().take(UNLINKED_TEXT).collect();
                    json!({ "channel": message.channel, "thread_ts": message.thread_ts, "user": message.user, "text": brief })
                })
                .collect();
            Ok(json!({ "new": recorded.new, "not_linked": unlinked,
                       "note": if unlinked.is_empty() { "" } else { "link_thread the ones about a watched pull request or group; ignore the rest" } }))
        }
        "link_thread" => {
            store.link_thread(
                text(args, "channel")?,
                text(args, "thread_ts")?,
                optional_text(args, "url"),
                optional_text(args, "title"),
                &list(args, "targets"),
            )?;
            Ok(json!({ "linked": true }))
        }
        "record_decision" => {
            let id =
                store.add_decision(text(args, "text")?, text(args, "by")?, optional_text(args, "source"), &list(args, "refs"), &now())?;
            Ok(json!({ "decision": id }))
        }
        "close_decision" => {
            store.close_decision(args.get("id").and_then(Value::as_i64).context("`id` is required")?)?;
            Ok(json!({ "closed": true }))
        }
        "record_ping" => {
            let force = args.get("force").and_then(Value::as_bool) == Some(true);
            let pr = PrRef::parse(text(args, "pr")?)?.to_string();
            store.record_ping(&pr, text(args, "person")?, optional_text(args, "place"), slack.ping_cooldown_hours, force, Utc::now())?;
            Ok(json!({ "recorded": true }))
        }
        "people" => {
            let name = optional_text(args, "name");
            if !name.is_empty() {
                store.set_person(name, optional_text(args, "github"), optional_text(args, "slack"))?;
                if !optional_text(args, "note").is_empty() {
                    store.set_person_note(name, optional_text(args, "note"))?;
                }
            }
            let notes = store.person_notes()?;
            let people: Vec<Value> = store
                .people()?
                .into_iter()
                .map(|(name, github, slack)| json!({ "note": notes.get(&name), "name": name, "github": github, "slack": slack }))
                .collect();
            Ok(json!({ "people": people }))
        }
        "monitor_rules" => Ok(json!({ "rules": crate::monitor::Agent::from_env().rules()? })),
        "get_overview" => overview(store, config),
        "get_focus" => match store.meta("focus")? {
            Some(focus) if focus.starts_with("group:") => {
                let name = focus.trim_start_matches("group:");
                let marks = store.marks()?.remove(&focus).unwrap_or_default();
                Ok(json!({ "focus": focus, "group": group_details(store, name)?, "marks": marks }))
            }
            Some(focus) if focus.starts_with("desk:") => {
                let name = focus.trim_start_matches("desk:");
                let mark = store.marks()?.remove(crate::marks::DESK).and_then(|marks| marks.into_iter().find(|mark| mark.name == name));
                Ok(match mark {
                    Some(mark) => json!({ "focus": focus, "target": crate::marks::DESK, "mark": mark }),
                    None => json!({ "focus": focus, "note": "that desk mark is gone" }),
                })
            }
            Some(focus) if !focus.is_empty() => {
                Ok(json!({ "focus": focus, "pr": pr_details(store, &PrRef::parse(&focus)?, DEFAULT_EVENTS)? }))
            }
            _ => Ok(json!({ "focus": "nothing selected" })),
        },
        "get_pr" => {
            let events = args.get("events").and_then(Value::as_u64).unwrap_or(DEFAULT_EVENTS).min(50);
            pr_details(store, &PrRef::parse(text(args, "pr")?)?, events)
        }
        "get_group" => group_details(store, text(args, "name")?),
        "wait_for_changes" => {
            // Keep a synchronous call below the MCP client's timeout. A cancelled wait must
            // never mark a message or an approval as delivered.
            use std::time::{Duration, Instant};
            let seconds = args.get("seconds").and_then(Value::as_u64).filter(|&n| n <= 45).context("seconds must be 0 to 45")?;
            let deadline = Instant::now() + Duration::from_secs(seconds);
            loop {
                if let Some(rest) = crate::rest::status(store, &config.schedule, Utc::now())? {
                    return Ok(json!({ "ready": false, "resting": rest }));
                }
                // The clock counts as news: a scheduled post, the start of the day. It is claimed by get_changes.
                let ready = store.monitor_has_news()? || crate::wake::pending(store, &config.schedule, chrono::Local::now())?;
                let left = deadline.saturating_duration_since(Instant::now());
                if ready || left.is_zero() {
                    return Ok(json!({ "ready": ready }));
                }
                std::thread::sleep(left.min(Duration::from_secs(2)));
            }
        }
        "get_changes" => {
            if args.get("again").and_then(Value::as_bool) == Some(true) {
                let last = store.meta("last_changes")?.unwrap_or_default();
                return Ok(serde_json::from_str(&last).unwrap_or(json!({ "note": "no earlier batch" })));
            }
            // Rest can begin after a successful wait, before the monitor reads its batch.
            if let Some(rest) = crate::rest::status(store, &config.schedule, Utc::now())? {
                return Ok(json!({ "resting": rest }));
            }
            // A monitor without a background `bantou wait` is told what the clock brings here instead.
            let clock = if crate::monitor::Agent::from_env() == crate::monitor::Agent::Codex {
                crate::wake::due(store, &config.schedule, chrono::Local::now())?
            } else {
                None
            };
            let events = store.take_events()?;
            let answers = store.take_answers()?;
            let messages = store.take_messages(MONITOR, &now())?;
            let mut told = Vec::new();
            for message in &messages {
                let pr = store.task(message.task_id)?.map(|task| task.pr).unwrap_or_default();
                told.push(json!({ "task": message.task_id, "pr": pr, "from": store.address_name(&message.from)?, "text": message.text }));
            }
            let from_desk: Vec<Value> =
                store.take_desk_msgs()?.into_iter().map(|(about, text)| json!({ "about": about, "text": text })).collect();
            let mut batch = json!({ "events": events.iter().map(event_json).collect::<Vec<_>>(), "answers": answers, "task_messages": told,
                                "user_on_the_desk": from_desk });
            if let Some(clock) = &clock {
                batch["clock"] = json!(clock);
            }
            if clock.is_some() || !events.is_empty() || !answers.is_empty() || !messages.is_empty() || !from_desk.is_empty() {
                // Kept so that a session that stopped before acting can read the batch again.
                store.set_meta("last_changes", &batch.to_string())?;
            }
            // Answers stay listed until the monitor closes their item, so none is lost.
            let waiting: Vec<i64> = store.items(Some("answered"))?.iter().map(|item| item.id).collect();
            let mut result = batch;
            result["answered_items_not_closed"] = json!(waiting);
            // Things to put right when convenient: they never held a stop, and each comes once.
            let reminders = crate::hook::soft_reminders(store, &now())?;
            if !reminders.is_empty() {
                result["reminders"] = json!(reminders);
            }
            Ok(result)
        }
        "list_items" => {
            let status = match optional_text(args, "status") {
                "" => Some("open"),
                "all" => None,
                status => Some(status),
            };
            Ok(json!({ "items": store.items(status)? }))
        }
        "add_item" => {
            let item = NewItem {
                kind: text(args, "kind")?.to_string(),
                title: text(args, "title")?.to_string(),
                body: optional_text(args, "body").to_string(),
                options: list(args, "options"),
                refs: list(args, "refs"),
                action: String::new(),
                created_by: session.to_string(),
                send_at: optional_text(args, "send_at").to_string(),
            };
            Ok(json!({ "id": store.add_item(&item, &now())? }))
        }
        "answer_item" => {
            let id = args.get("id").and_then(Value::as_i64).context("`id` is required")?;
            store.answer_item(id, text(args, "answer")?, "chat", &now())?;
            Ok(json!({ "id": id, "status": "answered" }))
        }
        "close_item" => {
            let id = args.get("id").and_then(Value::as_i64).context("`id` is required")?;
            store.close_item(id, text(args, "status")?, &now())?;
            Ok(json!({ "id": id, "status": text(args, "status")? }))
        }
        "set_work" => {
            let key = text(args, "session")?;
            let target = store.session(key)?.with_context(|| format!("there is no session `{key}`"))?;
            if args.get("clear").and_then(Value::as_bool) == Some(true) {
                return Ok(json!({ "session": target.name, "cleared": store.clear_work(&target.id)? }));
            }
            let words = |name: &str| -> Vec<String> {
                args.get(name).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
            };
            let some = |name: &str| args.get(name).and_then(Value::as_str).map(str::to_string);
            let change = crate::work::Change {
                title: some("title"),
                branch: some("branch"),
                group: some("group"),
                pr: some("pr"),
                jobs: words("jobs").iter().map(|job| crate::work::parse_job(job)).collect::<Result<_>>()?,
                drop_jobs: words("drop_jobs"),
            };
            store.set_work(&target.id, &change, &now())?;
            Ok(json!({ "session": target.name, "set": true }))
        }
        "keep_item" => {
            let id = args.get("id").and_then(Value::as_i64).context("`id` is required")?;
            store.keep_item(id, &now())?;
            Ok(json!({ "id": id, "kept": true }))
        }
        "send_task" => {
            let pr = match optional_text(args, "pr") {
                "" => None,
                pr => Some(PrRef::parse(pr)?),
            };
            let target = task_target(store, pr.as_ref(), optional_text(args, "to"))?;
            let reference = pr.map(|pr| pr.to_string()).unwrap_or_default();
            let id = store.add_task(text(args, "kind")?, &reference, MONITOR, target.address(), text(args, "text")?, &now())?;
            let note = if target.ended_at.is_empty() {
                "delivered when the session ends its turn or its wait returns"
            } else {
                "this session has ended: ask the user to resume it, or assign the pull request to another session"
            };
            Ok(json!({ "id": id, "to": target.name, "note": note }))
        }
        "reply_task" => {
            let id = args.get("id").and_then(Value::as_i64).context("`id` is required")?;
            let reply = optional_text(args, "text");
            let (wait_for, wait_until) = (optional_text(args, "wait_for"), optional_text(args, "wait_until"));
            // Parked first: a parked task is not closed by the rule of its kind when the reply arrives.
            if !wait_for.is_empty() || !wait_until.is_empty() {
                store.park_task(id, wait_for, wait_until, &now())?;
            }
            let mut recorded_only = false;
            if !reply.is_empty() {
                recorded_only = !store.reply_task(id, MONITOR, reply, &now())?;
            }
            let close = optional_text(args, "close");
            if !close.is_empty() {
                store.close_task(id, close, &now())?;
            }
            anyhow::ensure!(
                !reply.is_empty() || !close.is_empty() || !wait_for.is_empty() || !wait_until.is_empty(),
                "give `text`, `close`, `wait_for`, `wait_until` or more than one"
            );
            if recorded_only {
                return Ok(
                    json!({ "id": id, "note": format!("task {id} is closed: the text was recorded in its thread, nothing was sent and the task stays closed") }),
                );
            }
            Ok(json!({ "id": id }))
        }
        "list_tasks" => {
            if let Some(id) = args.get("id").and_then(Value::as_i64) {
                let task = store.task(id)?.with_context(|| format!("there is no task {id}"))?;
                return task_json(store, &task, true);
            }
            let pr = match optional_text(args, "pr") {
                "" => None,
                pr => Some(pr),
            };
            let all = args.get("all").and_then(Value::as_bool) == Some(true);
            let tasks = store.tasks(pr, all)?;
            Ok(json!({ "tasks": tasks.iter().take(30).map(|task| task_json(store, task, false)).collect::<Result<Vec<_>>>()?,
                       "more": tasks.len().saturating_sub(30) }))
        }
        "list_sessions" => {
            let mut listed = Vec::new();
            for session in store.sessions()? {
                listed.push(json!({
                    "name": session.name, "role": session.role, "folder": session.cwd, "running": session.running(&crate::sessions::process_alive),
                    "last_seen": session.last_seen, "owns": store.owned_by(&session.id)?,
                    "unread": store.unread_count(session.address())?,
                }));
            }
            Ok(json!({ "sessions": listed }))
        }
        "assign_pr" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            let name = text(args, "session")?;
            let target = store.session(name)?.with_context(|| format!("there is no session `{name}`; see list_sessions"))?;
            store.add_pr(&pr, &now())?;
            if args.get("follow_only").and_then(Value::as_bool) == Some(true) {
                store.follow(&pr, &target.id)?;
                return Ok(json!({ "pr": pr.to_string(), "followed_by": target.name }));
            }
            store.set_owner(&pr, &target.id)?;
            Ok(json!({ "pr": pr.to_string(), "owner": target.name }))
        }
        "watch_pr" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            let id = store.add_pr(&pr, &now())?;
            let group = optional_text(args, "group");
            if !group.is_empty() {
                let kind = match optional_text(args, "kind") {
                    "" => "mine",
                    kind => kind,
                };
                store.add_to_group(store.ensure_group(group, kind)?, id)?;
            }
            // Read it at once, so it does not stand blank until the next poll.
            let read = if cfg!(test) { Ok(0) } else { crate::poller::read_now(store, config, std::slice::from_ref(&pr)) };
            Ok(json!({ "watching": pr.to_string(), "read_failed": read.err().map(|error| format!("{error:#}")) }))
        }
        "set_groups" => {
            let now = now();
            if args.get("replace_all").and_then(Value::as_bool) == Some(true) {
                store.delete_groups(None)?;
            }
            let groups = args["groups"].as_array().context("`groups` is a list")?;
            for group in groups {
                let name = text(group, "name")?;
                store.delete_groups(Some(name))?;
                let prs = list(group, "prs");
                if prs.is_empty() {
                    continue;
                }
                let kind = match optional_text(group, "kind") {
                    "" => "mine",
                    kind => kind,
                };
                let id = store.ensure_group(name, kind)?;
                for pr in prs {
                    store.add_to_group(id, store.add_pr(&PrRef::parse(&pr)?, &now)?)?;
                }
                for edge in group["edges"].as_array().cloned().unwrap_or_default() {
                    let from = store.add_pr(&PrRef::parse(text(&edge, "from")?)?, &now)?;
                    let to = store.add_pr(&PrRef::parse(text(&edge, "to")?)?, &now)?;
                    store.add_edge(from, to, text(&edge, "kind")?, "")?;
                }
            }
            Ok(json!({ "groups": store.groups()?.into_iter().map(|group| group.name).collect::<Vec<_>>() }))
        }
        _ => bail!("unknown tool `{name}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn run(store: &mut Store, name: &str, args: Value) -> Value {
        call(store, &Config::default(), "monitor", name, &args).unwrap()
    }

    #[test]
    fn the_monitor_asks_lists_and_ends_a_reviewer_through_tools() {
        let mut store = sample_store();
        let config = Config::default();
        let asked =
            call(&mut store, &config, "monitor", "ask_reviewer", &json!({ "pr": "acme/widgets#1", "text": "review this pull request" }))
                .unwrap();
        assert_eq!(asked["started"], true);
        let listed = call(&mut store, &config, "monitor", "reviewers", &json!({})).unwrap();
        assert_eq!(
            (listed["reviewers"][0]["pr"].as_str(), listed["reviewers"][0]["state"].as_str()),
            (Some("acme/widgets#1"), Some("queued"))
        );
        assert_eq!(call(&mut store, &config, "monitor", "end_reviewer", &json!({ "pr": "acme/widgets#1" })).unwrap()["ended"], true);
        let none = call(&mut store, &config, "monitor", "reviewers", &json!({})).unwrap();
        assert!(none["reviewers"].is_null() || none["reviewers"] == json!([]), "{none}");
        assert!(call(&mut store, &config, "monitor", "ask_reviewer", &json!({ "pr": "acme/widgets#1", "text": " " })).is_err());
    }

    #[test]
    fn a_summary_that_hands_the_turn_to_others_warns_about_the_open_items_on_that_pull_request() {
        let mut store = sample_store();
        let config = Config::default();
        let item = crate::store::NewItem {
            kind: "decide".into(),
            title: "Merge now or wait?".into(),
            refs: vec!["acme/widgets#1".into()],
            ..Default::default()
        };
        let id = store.add_item(&item, "2030-01-01T00:00:00Z").unwrap();
        let theirs = json!({ "pr": "acme/widgets#1", "text": "waits on CI", "turn": "theirs" });
        let out = call(&mut store, &config, "monitor", "set_summary", &theirs).unwrap();
        let warning = out["warning"].as_str().unwrap();
        assert!(
            warning.contains(&format!("#{id}")) && warning.contains("Merge now or wait?") && warning.contains("answer_item"),
            "{warning}"
        );
        // No warning for `ours`, nor once the item is closed.
        let ours = json!({ "pr": "acme/widgets#1", "text": "needs you", "turn": "ours" });
        assert!(call(&mut store, &config, "monitor", "set_summary", &ours).unwrap().get("warning").is_none());
        call(&mut store, &config, "monitor", "close_item", &json!({ "id": id, "status": "done" })).unwrap();
        assert!(call(&mut store, &config, "monitor", "set_summary", &theirs).unwrap().get("warning").is_none());
    }

    #[test]
    fn the_monitor_sets_and_clears_the_work_of_a_session_and_the_overview_shows_it_under_its_group() {
        let mut store = sample_store();
        let config = Config::default();
        store.register_session("dev-1", "developer", "/w/gears", "", "2030-01-01T00:00:00Z").unwrap();
        let name = store.session("dev-1").unwrap().unwrap().name;
        let set =
            json!({ "session": name, "title": "Move the controllers", "branch": "feat/x", "group": "chain", "jobs": ["51405:running"] });
        assert_eq!(call(&mut store, &config, "monitor", "set_work", &set).unwrap()["set"], true);
        let overview = call(&mut store, &config, "monitor", "get_overview", &json!({})).unwrap();
        let chain = overview["groups"].as_array().unwrap().iter().find(|group| group["group"] == "chain").unwrap();
        assert_eq!(chain["work"][0]["title"], "Move the controllers");
        assert_eq!(chain["work"][0]["jobs"][0]["state"], "running");
        assert!(call(&mut store, &config, "monitor", "set_work", &json!({ "session": "nobody", "title": "x" })).is_err());
        assert_eq!(call(&mut store, &config, "monitor", "set_work", &json!({ "session": name, "clear": true })).unwrap()["cleared"], true);
    }

    #[test]
    fn one_call_renews_the_summary_of_a_pull_request_its_group_and_the_desks_today() {
        let mut store = sample_store();
        let config = Config::default();
        let out = call(
            &mut store,
            &config,
            "monitor",
            "set_summary",
            &json!({ "pr": "acme/widgets#1", "text": "waits on CI", "turn": "theirs", "group_text": "the chain moves", "today": "reviewed #1" }),
        )
        .unwrap();
        assert_eq!(out["renewed"], json!(["acme/widgets#1", "group:chain", "desk:today"]));
        let marks = store.marks().unwrap();
        let find = |target: &str, name: &str| marks[target].iter().find(|mark| mark.name == name).unwrap().clone();
        let (own, group, today) = (find("acme/widgets#1", "summary"), find("group:chain", "summary"), find("desk", "today"));
        assert_eq!((own.text.as_str(), own.turn.as_str()), ("waits on CI", "theirs"));
        assert!(!own.head.is_empty(), "tied to the head");
        assert_eq!((group.text.as_str(), today.text.as_str()), ("the chain moves", "reviewed #1"));
        assert!(own.at == group.at && group.at == today.at, "written together");
        // What is left out is left alone.
        call(&mut store, &config, "monitor", "set_summary", &json!({ "pr": "acme/widgets#1", "text": "done" })).unwrap();
        assert_eq!(store.marks().unwrap()["group:chain"][0].text, "the chain moves");
        assert!(call(&mut store, &config, "monitor", "set_summary", &json!({ "pr": "acme/widgets#99", "text": "x" })).is_err());
    }

    #[test]
    fn a_hold_keeps_a_ready_pull_request_back_and_the_monitor_can_say_who_is_awaited() {
        let mut store = sample_store();
        let pr = json!({ "pr": "acme/widgets#1" });
        assert_eq!(run(&mut store, "get_pr", pr.clone())["state"], "ready to merge");
        let hold = json!({ "target": "acme/widgets#1", "name": "rules", "text": "exception not decided", "colour": "red", "holds_merge": true, "at_head": true });
        run(&mut store, "set_mark", hold);
        let held = run(&mut store, "get_pr", pr.clone());
        assert_eq!(
            (held["state"].as_str(), held["not_ready_because"][0].as_str()),
            (Some("open, checks green"), Some("rules: exception not decided"))
        );
        assert_eq!(held["marks"][0], json!({ "name": "rules", "text": "exception not decided" }));
        // A mark that only shows something changes nothing else; an empty text takes a mark off.
        run(&mut store, "set_mark", json!({ "target": "acme/widgets#1", "name": "rules", "text": "" }));
        run(
            &mut store,
            "set_mark",
            json!({ "target": "acme/widgets#1", "name": "evidence", "text": "same results as before, 40 % faster" }),
        );
        assert_eq!(run(&mut store, "get_pr", pr)["state"], "ready to merge");
        // Set after the last comment of the sample, whose dates lie in 2030.
        let turn = crate::marks::Mark {
            name: "waiting".into(),
            text: "the reviewer's second look".into(),
            turn: "theirs".into(),
            at: "2031-01-01T00:00:00Z".into(),
            ..Default::default()
        };
        store.set_mark("acme/widgets#3", &turn).unwrap();
        let waiting = run(&mut store, "get_pr", json!({ "pr": "acme/widgets#3" }))["waiting"].clone();
        assert_eq!(waiting["turn_by_your_mark"], "theirs");
        let pink = json!({ "target": "acme/widgets#3", "name": "x", "text": "y", "colour": "pink" });
        assert!(call(&mut store, &Config::default(), "monitor", "set_mark", &pink).is_err());
    }

    #[test]
    fn slack_is_read_per_channel_and_what_was_said_stays_with_the_pull_request() {
        let mut store = sample_store();
        run(&mut store, "watch_slack_channel", json!({ "id": "C1", "name": "team" }));
        run(&mut store, "watch_slack_channel", json!({ "id": "C2" }));
        run(&mut store, "people", json!({ "name": "Lead", "github": "lead", "note": "reviews widgets; not on Fridays" }));
        assert_eq!(run(&mut store, "people", json!({}))["people"][0]["note"], "reviews widgets; not on Fridays");
        let due = run(&mut store, "slack_due", json!({}));
        assert_eq!(due["searches"][0]["keywords"][0], "<@USER_ID>");
        assert_eq!(due["searches"][1]["filters"], "with:<@USER_ID> is:thread");
        assert_eq!(due["searches"][2]["filters"], "in:<#C1> in:<#C2>");
        assert_eq!(
            (due["searches"][2]["response_format"].as_str(), due["searches"][2]["sort_dir"].as_str()),
            (Some("detailed"), Some("asc"))
        );
        let results = "### Result 1 of 2\nChannel: #team (ID: C1)\nFrom: Lead (ID: U9) \nMessage_ts: 4070908800.000100\n\
Permalink: [link](https://slack.example/archives/C1/p4070908800000100)\nText: \n> https://github.com/acme/widgets/pull/1 merge it after the release\n\n---\n\n\
### Result 2 of 2\nChannel: #team (ID: C1)\nFrom: Lead (ID: U9) \nMessage_ts: 4070908900.000100\n\
Permalink: [link](https://slack.example/archives/C1/p4070908900000100)\nText: \n> anyone for lunch\n\n---\n";
        let recorded = run(&mut store, "slack_record", json!({ "results": results }));
        assert_eq!((recorded["new"].as_i64(), recorded["not_linked"][0]["text"].as_str()), (Some(2), Some("anyone for lunch")));
        // A result the desk cannot read is refused, not counted as "nothing new".
        assert!(call(
            &mut store,
            &Config::default(),
            "monitor",
            "slack_record",
            &json!({ "results": "### Result 1 of 1\n1. #team - Lead: hi" })
        )
        .is_err());
        // Just read, so nothing is due; the user asking overrides the interval.
        assert!(run(&mut store, "slack_due", json!({}))["search"].is_null());
        assert_eq!(run(&mut store, "slack_due", json!({ "force": true }))["latest"], "4070908900.000100");
        run(&mut store, "record_decision", json!({ "text": "merge it after the release", "by": "lead", "refs": ["acme/widgets#1"] }));
        run(&mut store, "record_ping", json!({ "pr": "acme/widgets#1", "person": "reviewer", "place": "github" }));
        let refused =
            call(&mut store, &Config::default(), "monitor", "record_ping", &json!({ "pr": "acme/widgets#1", "person": "reviewer" }));
        assert!(refused.unwrap_err().to_string().contains("Do not ping again"));
        let pr = run(&mut store, "get_pr", json!({ "pr": "acme/widgets#1" }));
        assert_eq!(pr["decisions"][0]["text"], "merge it after the release");
        assert_eq!(pr["slack_threads"][0]["thread_ts"], "4070908800.000100");
        assert_eq!(pr["pings"][0]["person"], "reviewer");
        assert_eq!(run(&mut store, "people", json!({ "name": "Lead", "slack": "U1" }))["people"][0]["slack"], "U1");
    }

    #[test]
    fn every_tool_listed_can_be_called() {
        let mut store = sample_store();
        for tool in tools() {
            let result = call(&mut store, &Config::default(), "monitor", tool.name, &json!({}));
            if let Err(error) = result {
                assert!(!error.to_string().contains("unknown tool"), "{} is listed but not handled", tool.name);
            }
        }
        assert!(call(&mut store, &Config::default(), "monitor", "nope", &json!({})).is_err());
    }

    #[test]
    fn overview_and_pr_details_describe_the_board() {
        let mut store = sample_store();
        let overview = run(&mut store, "get_overview", json!({}));
        assert_eq!(overview["groups"][0]["group"], "chain");
        assert_eq!(overview["groups"][0]["prs"][0]["state"], "ready to merge");
        let pr = run(&mut store, "get_pr", json!({ "pr": "acme/widgets#2" }));
        assert_eq!(pr["must_merge_after"][0], "acme/widgets#1");
        // Two checks passed; the one still running is the only one named.
        assert_eq!(pr["checks_passed"], 2);
        assert_eq!(pr["checks_not_passed"], json!([{ "name": "lint", "result": "PENDING" }]));
        assert!(call(&mut store, &Config::default(), "monitor", "get_pr", &json!({ "pr": "acme/widgets#99" })).is_err());
    }

    #[test]
    fn an_item_goes_from_open_to_answered_to_done_and_the_answer_arrives_once() {
        let mut store = sample_store();
        let id = run(&mut store, "add_item", json!({ "kind": "merge_go", "title": "Merge widgets#1?", "refs": ["acme/widgets#1"] }))["id"]
            .as_i64()
            .unwrap();
        let open = run(&mut store, "list_items", json!({}));
        assert_eq!(open["items"][0]["options"], json!(["go", "hold"]));
        assert_eq!(run(&mut store, "get_pr", json!({ "pr": "acme/widgets#1" }))["open_items"][0]["id"], id);
        // The user answers on the desk.
        store.answer_item(id, "go", "inbox", "t").unwrap();
        let changes = run(&mut store, "get_changes", json!({}));
        assert_eq!(changes["answers"][0]["answer"], "go");
        assert_eq!(changes["answered_items_not_closed"], json!([id]));
        assert!(run(&mut store, "get_changes", json!({}))["answers"].is_null());
        run(&mut store, "close_item", json!({ "id": id, "status": "done" }));
        assert!(call(&mut store, &Config::default(), "monitor", "close_item", &json!({ "id": id, "status": "done" })).is_err());
    }

    #[test]
    fn an_answer_given_in_chat_closes_the_item_with_the_users_words() {
        let mut store = sample_store();
        let id = run(&mut store, "add_item", json!({ "kind": "decide", "title": "Which first?" }))["id"].as_i64().unwrap();
        run(&mut store, "answer_item", json!({ "id": id, "answer": "widgets#1 first" }));
        let item = store.item(id).unwrap().unwrap();
        assert_eq!((item.answer.as_str(), item.answer_source.as_str()), ("widgets#1 first", "chat"));
        // The monitor recorded it itself, so it is not delivered back as news.
        assert!(run(&mut store, "get_changes", json!({}))["answers"].is_null());
    }

    #[test]
    fn changes_are_events_by_others_and_come_once() {
        let mut store = sample_store();
        assert!(!store.monitor_has_news().unwrap());
        let mut newer = crate::github::tests::snapshot("def", "MERGEABLE", "SUCCESS");
        newer.pr.number = 5;
        crate::poller::apply(&mut store, &[newer], "dev", "2030-01-02T05:00:00Z").unwrap();
        assert!(store.monitor_has_news().unwrap());
        let changes = run(&mut store, "get_changes", json!({}));
        assert_eq!(changes["events"].as_array().unwrap().len(), 2);
        assert!(!store.monitor_has_news().unwrap());
        // A session that stopped before acting reads the same batch again.
        assert!(run(&mut store, "get_changes", json!({}))["events"].is_null());
        assert_eq!(run(&mut store, "get_changes", json!({ "again": true }))["events"], changes["events"]);
    }

    #[test]
    fn fix_it_goes_to_the_owner_and_the_answer_comes_back_as_a_change() {
        let mut store = sample_store();
        // Nobody owns the pull request yet: the monitor is told to ask, not to act.
        let refused = call(
            &mut store,
            &Config::default(),
            "monitor",
            "send_task",
            &json!({ "pr": "acme/widgets#3", "kind": "fix", "text": "Fix the lint check." }),
        );
        assert!(refused.unwrap_err().to_string().contains("no session owns acme/widgets#3"));
        store.register_session("dev-id", "developer", "/work/widgets", "", "t").unwrap();
        run(&mut store, "assign_pr", json!({ "pr": "acme/widgets#3", "session": "widgets-dev" }));
        let sent = run(&mut store, "send_task", json!({ "pr": "acme/widgets#3", "kind": "fix", "text": "Fix the lint check." }));
        assert_eq!(sent["to"], "widgets-dev-");
        let id = sent["id"].as_i64().unwrap();
        assert_eq!(run(&mut store, "get_pr", json!({ "pr": "acme/widgets#3" }))["open_tasks"][0]["last"]["read"], false);
        // The developer asks back; the monitor reads it as a change and answers in the same thread.
        store.take_messages("dev-id", "t").unwrap();
        store.reply_task(id, "dev-id", "Which lint rule?", "t").unwrap();
        let changes = run(&mut store, "get_changes", json!({}));
        assert_eq!(
            changes["task_messages"][0],
            json!({ "task": id, "pr": "acme/widgets#3", "from": "widgets-dev-", "text": "Which lint rule?" })
        );
        run(&mut store, "reply_task", json!({ "id": id, "text": "The unused import." }));
        assert_eq!(run(&mut store, "list_tasks", json!({ "id": id }))["thread"].as_array().unwrap().len(), 3);
        run(&mut store, "reply_task", json!({ "id": id, "close": "done" }));
        assert!(run(&mut store, "list_tasks", json!({}))["tasks"].is_null());
        assert_eq!(run(&mut store, "list_sessions", json!({}))["sessions"][0]["owns"], json!(["acme/widgets#3"]));
    }

    #[test]
    fn a_merge_is_told_to_the_session_that_depends_on_it() {
        let mut store = sample_store();
        store.register_session("dev-id", "developer", "/work/widgets", "", "t").unwrap();
        // In the sample, widgets#2 must merge after widgets#1.
        run(&mut store, "assign_pr", json!({ "pr": "acme/widgets#2", "session": "dev-id" }));
        let mut merged = crate::github::tests::snapshot("abc", "MERGEABLE", "SUCCESS");
        merged.pr.number = 1;
        merged.state = "MERGED".to_string();
        crate::poller::apply(&mut store, &[merged.clone()], "dev", "2030-01-02T05:00:00Z").unwrap();
        let told = store.take_messages("dev-id", "t").unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].text, "acme/widgets#1 merged. Your acme/widgets#2 depends on it (merge_before).");
        // The same state polled again tells nobody a second time.
        crate::poller::apply(&mut store, &[merged], "dev", "2030-01-02T05:05:00Z").unwrap();
        assert_eq!(store.unread_count("dev-id").unwrap(), 0);
    }

    #[test]
    fn the_agent_arranges_the_groups_and_can_take_them_all_apart() {
        let mut store = sample_store();
        let new = json!({ "name": "new", "prs": ["acme/widgets#5", "acme/gears#9"],
                          "edges": [{ "from": "acme/gears#9", "kind": "merge_before", "to": "acme/widgets#5" }] });
        run(&mut store, "set_groups", json!({ "groups": [new] }));
        let group = run(&mut store, "get_group", json!({ "name": "new" }));
        assert_eq!(group["edges"][0]["from"], "acme/gears#9");
        assert_eq!(group["prs"].as_array().unwrap().len(), 2);
        // The same name again sets the members anew; no groups with `replace_all` leaves every pull request alone.
        run(&mut store, "set_groups", json!({ "groups": [{ "name": "new", "prs": ["acme/widgets#5"] }] }));
        assert_eq!(run(&mut store, "get_group", json!({ "name": "new" }))["prs"].as_array().unwrap().len(), 1);
        run(&mut store, "set_groups", json!({ "groups": [], "replace_all": true }));
        assert!(store.groups().unwrap().is_empty());
    }

    #[test]
    fn notes_need_an_existing_target_and_focus_follows_the_board() {
        let mut store = sample_store();
        store.add_note("group:chain", "lands this week", "dev", "2030-01-02T00:00:00Z").unwrap();
        assert_eq!(run(&mut store, "get_group", json!({ "name": "chain" }))["notes"][0]["text"], "lands this week");
        assert!(call(&mut store, &Config::default(), "monitor", "set_mark", &json!({ "target": "group:none", "name": "n", "text": "x" }))
            .is_err());
        assert_eq!(run(&mut store, "get_focus", json!({}))["focus"], "nothing selected");
        store.set_meta("focus", "acme/widgets#3").unwrap();
        assert_eq!(run(&mut store, "get_focus", json!({}))["pr"]["state"], "failing or blocked");
        // A desk mark and a group's marks are returned, not refused as a malformed pull request name.
        let mark = |target: &str, name: &str, text: &str| json!({ "target": target, "name": name, "text": text });
        run(&mut store, "set_mark", mark("desk", "posting", "waiting for the go-ahead"));
        store.set_meta("focus", "desk:posting").unwrap();
        let desk = run(&mut store, "get_focus", json!({}));
        assert_eq!((desk["mark"]["text"].as_str(), desk["mark"]["by"].as_str()), (Some("waiting for the go-ahead"), Some("monitor")));
        store.set_meta("focus", "desk:gone").unwrap();
        assert!(run(&mut store, "get_focus", json!({}))["note"].as_str().unwrap().contains("gone"));
        run(&mut store, "set_mark", mark("group:chain", "risk", "lands late"));
        store.set_meta("focus", "group:chain").unwrap();
        let group = run(&mut store, "get_focus", json!({}));
        assert_eq!((group["group"]["group"].as_str(), group["marks"][0]["text"].as_str()), (Some("chain"), Some("lands late")));
    }

    #[test]
    fn a_reply_on_a_closed_task_is_recorded_and_says_so() {
        let mut store = sample_store();
        store.register_session("dev-id", "developer", "/work/widgets", "", "t").unwrap();
        run(&mut store, "assign_pr", json!({ "pr": "acme/widgets#3", "session": "widgets-dev" }));
        let id = run(&mut store, "send_task", json!({ "pr": "acme/widgets#3", "kind": "fix", "text": "Fix the lint check." }))["id"]
            .as_i64()
            .unwrap();
        let open = run(&mut store, "reply_task", json!({ "id": id, "text": "Also the format check." }));
        assert!(open["note"].is_null());
        run(&mut store, "reply_task", json!({ "id": id, "close": "dropped" }));
        let closed = run(&mut store, "reply_task", json!({ "id": id, "text": "Never mind, a note for the record." }));
        assert!(closed["note"].as_str().unwrap().contains("is closed"));
        let thread = run(&mut store, "list_tasks", json!({ "id": id }))["thread"].as_array().unwrap().len();
        assert_eq!(thread, 3);
    }
}
