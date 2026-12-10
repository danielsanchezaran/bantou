//! The tools a Claude session uses to read and write the desk. Each takes JSON and returns JSON.

use std::collections::HashSet;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde_json::{json, Value};

use crate::model::PrRef;
use crate::poller::now;
use crate::status::{Light, Turn};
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
            name: "get_overview",
            description: "The whole picture: every group with its pull requests (state, what blocks each, whose turn it is, unseen events), the open inbox items and the time of the last poll.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "get_focus",
            description: "What the user has selected on the board right now. Call it when the user says 'this', 'it' or names no pull request.",
            schema: object(json!({}), &[]),
        },
        Tool {
            name: "get_pr",
            description: "Everything the desk knows about one pull request: state, checks, what blocks it, merge order, whose turn, notes, open inbox items and recent events.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT } }), &["pr"]),
        },
        Tool {
            name: "get_group",
            description: "One group: its pull requests in merge order, its edges and its notes.",
            schema: object(json!({ "name": { "type": "string" } }), &["name"]),
        },
        Tool {
            name: "get_changes",
            description: "What happened since you last asked: events by other people on watched pull requests, and the user's answers to inbox items. Each is returned once. Call it when `bantou wait` returns.",
            schema: object(json!({}), &[]),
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
                    "refs": { "type": "array", "items": { "type": "string" }, "description": "What it is about: owner/name#number or group:<name>" }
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
            name: "add_note",
            description: "Keep a short fact about a pull request or a group, shown with it from now on.",
            schema: object(
                json!({ "target": { "type": "string", "description": "owner/name#number or group:<name>" }, "text": { "type": "string" } }),
                &["target", "text"],
            ),
        },
        Tool {
            name: "watch_pr",
            description: "Start watching a pull request, optionally in a group.",
            schema: object(json!({ "pr": { "type": "string", "description": PR_FORMAT }, "group": { "type": "string" } }), &["pr"]),
        },
        Tool {
            name: "propose_group",
            description: "Propose a group of related pull requests and their merge order. The user confirms it in the inbox; nothing changes before that.",
            schema: object(
                json!({
                    "name": { "type": "string" },
                    "kind": { "type": "string", "enum": crate::store::GROUP_KINDS },
                    "prs": { "type": "array", "items": { "type": "string" }, "description": "Members, in merge order" },
                    "edges": { "type": "array", "items": { "type": "object", "properties": {
                        "from": { "type": "string" }, "kind": { "type": "string", "enum": crate::store::EDGE_KINDS }, "to": { "type": "string" }
                    }, "required": ["from", "kind", "to"] } },
                    "reason": { "type": "string", "description": "One sentence: why these belong together" }
                }),
                &["name", "prs", "reason"],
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
        Light::Pending => "checks running",
        Light::Failing => "failing or blocked",
    }
}

fn pr_json(item: &PrItem) -> Value {
    let waiting = item.waiting.map(|waiting| {
        json!({
            "turn": match waiting.turn { Turn::Ours => "ours", Turn::Theirs => "theirs" },
            "hours": waiting.hours,
            "stale": waiting.is_stale(),
        })
    });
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
    })
}

fn event_json(event: &crate::store::EventRow) -> Value {
    json!({ "pr": event.pr.to_string(), "kind": event.kind, "by": event.actor, "summary": event.summary, "url": event.url, "at": event.at })
}

fn overview(store: &Store) -> Result<Value> {
    let board = Board::load(store, Utc::now())?;
    let mut groups: Vec<Value> = Vec::new();
    for tab in [Tab::Groups, Tab::Review] {
        for row in board.rows(store, tab, &HashSet::new())? {
            match row {
                Row::Group { name, kind, .. } => groups.push(json!({ "group": name, "kind": kind, "prs": [] })),
                Row::Pr(item) => {
                    if let Some(prs) = groups.last_mut().and_then(|group| group["prs"].as_array_mut()) {
                        prs.push(pr_json(&item));
                    }
                }
                Row::Event { .. } => {}
            }
        }
    }
    Ok(json!({ "groups": groups, "open_items": store.items(Some("open"))?, "last_poll": store.meta("last_poll")? }))
}

fn pr_details(store: &Store, pr: &PrRef) -> Result<Value> {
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
    let extra = json!({
        "url": row.url,
        "head": row.head_sha,
        "head_branch": row.head_branch,
        "base_branch": row.base_branch,
        "diff": format!("+{}/−{} in {} files", row.additions, row.deletions, row.changed_files),
        "review_decision": row.review_decision,
        "unresolved_threads": row.unresolved_threads,
        "checks": store.checks(id)?.iter().map(|check| json!({ "name": check.name, "result": check.conclusion, "url": check.url })).collect::<Vec<_>>(),
        "notes": store.notes(&reference)?.into_iter().map(|(at, by, text)| json!({ "at": at, "by": by, "text": text })).collect::<Vec<_>>(),
        "open_items": store.items(Some("open"))?.into_iter().filter(|item| item.refs.contains(&reference)).collect::<Vec<_>>(),
        "recent_events": store.pr_events(id, 30)?.iter().map(event_json).collect::<Vec<_>>(),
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

/// Applies the stored action of an accepted proposal. Today the only action creates a group.
pub fn apply_action(store: &Store, action: &str) -> Result<()> {
    let action: Value = serde_json::from_str(action).context("the item's action is not valid JSON")?;
    match action["do"].as_str() {
        Some("group") => {
            let now = now();
            let kind = match optional_text(&action, "kind") {
                "" => "mine",
                kind => kind,
            };
            let group = store.ensure_group(text(&action, "name")?, kind)?;
            for pr in list(&action, "prs") {
                store.add_to_group(group, store.add_pr(&PrRef::parse(&pr)?, &now)?)?;
            }
            for edge in action["edges"].as_array().cloned().unwrap_or_default() {
                let from = store.add_pr(&PrRef::parse(text(&edge, "from")?)?, &now)?;
                let to = store.add_pr(&PrRef::parse(text(&edge, "to")?)?, &now)?;
                store.add_edge(from, to, text(&edge, "kind")?, "")?;
            }
            Ok(())
        }
        other => bail!("unknown action {other:?}"),
    }
}

/// Runs the tool `name` with `args`; `session` names the caller in what it writes.
pub fn call(store: &mut Store, session: &str, name: &str, args: &Value) -> Result<Value> {
    match name {
        "get_overview" => overview(store),
        "get_focus" => match store.meta("focus")? {
            Some(focus) if focus.starts_with("group:") => {
                Ok(json!({ "focus": focus, "group": group_details(store, focus.trim_start_matches("group:"))? }))
            }
            Some(focus) if !focus.is_empty() => Ok(json!({ "focus": focus, "pr": pr_details(store, &PrRef::parse(&focus)?)? })),
            _ => Ok(json!({ "focus": null })),
        },
        "get_pr" => pr_details(store, &PrRef::parse(text(args, "pr")?)?),
        "get_group" => group_details(store, text(args, "name")?),
        "get_changes" => {
            let events = store.take_events()?;
            let answers = store.take_answers()?;
            Ok(json!({ "events": events.iter().map(event_json).collect::<Vec<_>>(), "answers": answers }))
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
            store.close_item(id, text(args, "status")?)?;
            Ok(json!({ "id": id, "status": text(args, "status")? }))
        }
        "add_note" => {
            let target = text(args, "target")?;
            if let Some(group) = target.strip_prefix("group:") {
                store.group_by_name(group)?.with_context(|| format!("there is no group `{group}`"))?;
            } else {
                store.require_pr_id(&PrRef::parse(target)?)?;
            }
            store.add_note(target, text(args, "text")?, session, &now())?;
            Ok(json!({ "saved": true }))
        }
        "watch_pr" => {
            let pr = PrRef::parse(text(args, "pr")?)?;
            let id = store.add_pr(&pr, &now())?;
            let group = optional_text(args, "group");
            if !group.is_empty() {
                store.add_to_group(store.ensure_group(group, "mine")?, id)?;
            }
            Ok(json!({ "watching": pr.to_string() }))
        }
        "propose_group" => {
            let prs = list(args, "prs");
            anyhow::ensure!(!prs.is_empty(), "a group needs at least one pull request");
            for pr in &prs {
                PrRef::parse(pr)?;
            }
            let name = text(args, "name")?;
            let action = json!({ "do": "group", "name": name, "kind": optional_text(args, "kind"), "prs": prs, "edges": args.get("edges").cloned().unwrap_or(json!([])) });
            let item = NewItem {
                kind: "decide".to_string(),
                title: format!("Group `{name}`: {} pull requests", prs.len()),
                body: format!("{}\n\n{}", text(args, "reason")?, prs.join("\n")),
                options: vec!["accept".to_string(), "reject".to_string()],
                refs: prs,
                action: action.to_string(),
                created_by: session.to_string(),
            };
            Ok(json!({ "id": store.add_item(&item, &now())?, "note": "waiting for the user to accept in the inbox" }))
        }
        _ => bail!("unknown tool `{name}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn run(store: &mut Store, name: &str, args: Value) -> Value {
        call(store, "monitor", name, &args).unwrap()
    }

    #[test]
    fn every_tool_listed_can_be_called() {
        let mut store = sample_store();
        for tool in tools() {
            let result = call(&mut store, "monitor", tool.name, &json!({}));
            if let Err(error) = result {
                assert!(!error.to_string().contains("unknown tool"), "{} is listed but not handled", tool.name);
            }
        }
        assert!(call(&mut store, "monitor", "nope", &json!({})).is_err());
    }

    #[test]
    fn overview_and_pr_details_describe_the_board() {
        let mut store = sample_store();
        let overview = run(&mut store, "get_overview", json!({}));
        assert_eq!(overview["groups"][0]["group"], "chain");
        assert_eq!(overview["groups"][0]["prs"][0]["state"], "ready to merge");
        let pr = run(&mut store, "get_pr", json!({ "pr": "acme/widgets#2" }));
        assert_eq!(pr["must_merge_after"][0], "acme/widgets#1");
        assert_eq!(pr["checks"].as_array().unwrap().len(), 3);
        assert!(call(&mut store, "monitor", "get_pr", &json!({ "pr": "acme/widgets#99" })).is_err());
    }

    #[test]
    fn an_item_goes_from_open_to_answered_to_done_and_the_answer_arrives_once() {
        let mut store = sample_store();
        let id = run(&mut store, "add_item", json!({ "kind": "merge_go", "title": "Merge widgets#1?", "refs": ["acme/widgets#1"] }))["id"].as_i64().unwrap();
        let open = run(&mut store, "list_items", json!({}));
        assert_eq!(open["items"][0]["options"], json!(["go", "hold"]));
        assert_eq!(run(&mut store, "get_pr", json!({ "pr": "acme/widgets#1" }))["open_items"][0]["id"], id);
        // The user answers on the desk.
        store.answer_item(id, "go", "inbox", "t").unwrap();
        let changes = run(&mut store, "get_changes", json!({}));
        assert_eq!(changes["answers"][0]["answer"], "go");
        assert_eq!(run(&mut store, "get_changes", json!({}))["answers"], json!([]));
        run(&mut store, "close_item", json!({ "id": id, "status": "done" }));
        assert!(call(&mut store, "monitor", "close_item", &json!({ "id": id, "status": "done" })).is_err());
    }

    #[test]
    fn an_answer_given_in_chat_closes_the_item_with_the_users_words() {
        let mut store = sample_store();
        let id = run(&mut store, "add_item", json!({ "kind": "decide", "title": "Which first?" }))["id"].as_i64().unwrap();
        run(&mut store, "answer_item", json!({ "id": id, "answer": "widgets#1 first" }));
        let item = store.item(id).unwrap().unwrap();
        assert_eq!((item.answer.as_str(), item.answer_source.as_str()), ("widgets#1 first", "chat"));
        // The monitor recorded it itself, so it is not delivered back as news.
        assert_eq!(run(&mut store, "get_changes", json!({}))["answers"], json!([]));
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
    }

    #[test]
    fn a_proposed_group_exists_only_after_the_user_accepts() {
        let mut store = sample_store();
        let id = run(
            &mut store,
            "propose_group",
            json!({ "name": "new", "prs": ["acme/widgets#5", "acme/gears#9"], "reason": "same feature",
                    "edges": [{ "from": "acme/gears#9", "kind": "merge_before", "to": "acme/widgets#5" }] }),
        )["id"].as_i64().unwrap();
        assert!(store.group_by_name("new").unwrap().is_none());
        let item = store.item(id).unwrap().unwrap();
        apply_action(&store, &item.action).unwrap();
        let group = run(&mut store, "get_group", json!({ "name": "new" }));
        assert_eq!(group["edges"][0]["from"], "acme/gears#9");
        assert_eq!(group["prs"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn notes_need_an_existing_target_and_focus_follows_the_board() {
        let mut store = sample_store();
        run(&mut store, "add_note", json!({ "target": "group:chain", "text": "lands this week" }));
        assert_eq!(run(&mut store, "get_group", json!({ "name": "chain" }))["notes"][0]["text"], "lands this week");
        assert!(call(&mut store, "monitor", "add_note", &json!({ "target": "group:none", "text": "x" })).is_err());
        assert_eq!(run(&mut store, "get_focus", json!({}))["focus"], Value::Null);
        store.set_meta("focus", "acme/widgets#3").unwrap();
        assert_eq!(run(&mut store, "get_focus", json!({}))["pr"]["state"], "failing or blocked");
    }
}
