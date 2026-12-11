//! The walkthrough: the means for an agent to teach a new user the desk, step by step.
//!
//! The desk stays a canvas. The agent calls `walkthrough` with a step; the desk shows that step's
//! text as a `tour` mark, selects the row the step is about, and the agent explains in its own words.
//! The key `n` only tells the agent "next". On a desk with no pull requests of the user's own, a demo
//! group of sample pull requests stands for the tour and is removed at its end. Real data is never
//! changed.

use anyhow::{ensure, Result};
use serde_json::{json, Value};

use crate::marks::{Mark, DESK};
use crate::model::{PrRef, PrSnapshot};
use crate::store::{NewItem, Store};

/// The repository of the demo pull requests; the poller never reads it.
pub const DEMO_REPO: &str = "demo/tour";
/// The group that holds them.
pub const DEMO_GROUP: &str = "Demo tour";
/// The mark that carries a step's text.
pub const TOUR_MARK: &str = "tour";
/// The store key of the current step (absent or `0` when no tour runs).
pub const STEP_KEY: &str = "tour_step";
/// The store key of the row the desk should select next, as the board names it; the desk clears it.
pub const SELECT_KEY: &str = "tour_select";

/// What a step selects.
#[derive(Clone, Copy)]
enum On {
    /// The tour mark itself.
    Tour,
    /// A pull request: the first one that has something waiting for the user, else the first.
    Pr,
}

struct Step {
    title: &'static str,
    text: &'static str,
    on: On,
}

const STEPS: &[Step] = &[
    Step {
        title: "The board and its symbols",
        text: "The board lists your pull requests in groups, one coloured light each: green open, yellow checks running, red failed or conflicting, grey draft, purple merged. ▶ means it is your move, · means somebody else's. ◆n counts inbox items that need you, •n events you have not seen. A spinner means a session works on a task for it.",
        on: On::Tour,
    },
    Step {
        title: "Select a pull request: details and summary",
        text: "Move with ↑ ↓. The details on the right show the agent's summary of the selected row: what you need to know or do. Groups have one too. The agent keeps them current; the desk only shows them.",
        on: On::Pr,
    },
    Step {
        title: "The conversation",
        text: "Under the details is a conversation about the selected row. Press t, type, Enter: the agent answers there, about exactly that row. PgUp and PgDn scroll it.",
        on: On::Pr,
    },
    Step {
        title: "The inbox",
        text: "\"Needs you\" lists what waits for your decision: posts to approve, merge questions, choices. Press i to go to it and back; 1, 2… choose an answer, t types one, x drops the item. Your answer goes to the agent word for word.",
        on: On::Pr,
    },
    Step {
        title: "The desk and the agent's window",
        text: "F2 moves the keys between the board and the agent's own window (Claude Code). Use the window for talk that is about no single row; use the conversation for talk about one.",
        on: On::Tour,
    },
    Step {
        title: "Asking the agent things",
        text: "\"This\" and \"it\" mean the selected row: select a pull request and ask \"what is blocking this?\" or \"ask the author to rebase it\". The agent knows your selection.",
        on: On::Pr,
    },
    Step {
        title: "Developer sessions and tasks",
        text: "Your other Claude Code sessions do the code. The one that opened a pull request owns it; when something needs code, the agent sends it a task, and the board shows a spinner until it answers. Sessions never post for you: they hand text back and the agent posts after your go.",
        on: On::Tour,
    },
    Step {
        title: "Standing words",
        text: "By default the agent asks before every post and every merge. You can give more in your own words, for what you name only: one pull request, one group, or a set for a goal. It keeps that as a mark on the board, and it holds until you take it back.",
        on: On::Tour,
    },
];

/// The number of steps.
pub fn steps() -> usize {
    STEPS.len()
}

fn demo_snapshot(number: i64, title: &str, ci: &str) -> PrSnapshot {
    PrSnapshot {
        pr: PrRef { repo: DEMO_REPO.to_string(), number },
        title: title.to_string(),
        url: String::new(),
        author: "you".to_string(),
        state: "OPEN".to_string(),
        is_draft: false,
        review_decision: String::new(),
        mergeable: "MERGEABLE".to_string(),
        merge_state: "CLEAN".to_string(),
        head_sha: format!("{number:07}abc"),
        head_branch: "sample".to_string(),
        base_branch: "main".to_string(),
        updated_at: String::new(),
        additions: 40,
        deletions: 3,
        changed_files: 2,
        ci_state: ci.to_string(),
        checks: Vec::new(),
        reviews: Vec::new(),
        comments: Vec::new(),
        review_comments: Vec::new(),
        unresolved_threads: 0,
        requested_reviewers: Vec::new(),
    }
}

/// Whether the user has pull requests of their own on the desk.
fn has_real_prs(store: &Store) -> Result<bool> {
    Ok(store.list_prs()?.iter().any(|row| row.pr.repo != DEMO_REPO))
}

/// Puts the demo group on an empty desk, with a summary and an inbox item to look at.
fn ensure_demo(store: &mut Store, now: &str) -> Result<()> {
    let first = PrRef { repo: DEMO_REPO.to_string(), number: 1 };
    if has_real_prs(store)? || store.get_pr(&first)?.is_some() {
        return Ok(());
    }
    let snapshots =
        [demo_snapshot(1, "Add a widget cache (sample)", "SUCCESS"), demo_snapshot(2, "Index widgets by name (sample)", "PENDING")];
    crate::poller::apply(store, &snapshots, "you", now)?;
    let group = store.ensure_group(DEMO_GROUP, "mine")?;
    for snapshot in &snapshots {
        store.add_to_group(group, store.require_pr_id(&snapshot.pr)?)?;
    }
    let summary = |text: &str, turn: &str| Mark {
        name: crate::marks::SUMMARY.into(),
        text: text.into(),
        turn: turn.into(),
        at: now.into(),
        by: "tour".into(),
        ..Default::default()
    };
    store.set_mark(&first.to_string(), &summary("A sample. Approved and green: the agent asks you whether to merge it.", "ours"))?;
    store.set_mark(&format!("{DEMO_REPO}#2"), &summary("A sample. Checks are still running; nothing for you to do yet.", "theirs"))?;
    store.set_mark(
        &format!("group:{DEMO_GROUP}"),
        &summary("Two sample pull requests that stand for the tour. They vanish at its end.", ""),
    )?;
    store.add_item(
        &NewItem {
            kind: "merge_go".into(),
            title: "Merge the sample widget cache?".into(),
            body: "A sample question. The agent puts its stance and the reason here. Answer with a key; nothing real happens.".into(),
            options: vec!["go".into(), "hold".into()],
            refs: vec![first.to_string()],
            created_by: "tour".into(),
            ..Default::default()
        },
        now,
    )?;
    Ok(())
}

/// Removes the demo group, its pull requests, marks and items, and the tour's own mark and state.
pub fn end(store: &Store, now: &str) -> Result<()> {
    for item in store.items(Some("open"))?.into_iter().chain(store.items(Some("answered"))?) {
        if item.refs.iter().any(|reference| reference.starts_with(&format!("{DEMO_REPO}#"))) {
            store.close_item(item.id, "dropped", now)?;
        }
    }
    store.delete_groups(Some(DEMO_GROUP))?;
    let empty = |name: &str| Mark { name: name.into(), ..Default::default() };
    for pr in store.list_prs()?.into_iter().filter(|row| row.pr.repo == DEMO_REPO) {
        store.set_mark(&pr.pr.to_string(), &empty(crate::marks::SUMMARY))?;
        store.delete_pr_row(&pr.pr)?;
    }
    store.set_mark(&format!("group:{DEMO_GROUP}"), &empty(crate::marks::SUMMARY))?;
    store.set_mark(DESK, &empty(TOUR_MARK))?;
    store.set_meta(STEP_KEY, "0")?;
    store.set_meta(SELECT_KEY, "")?;
    Ok(())
}

/// Shows step `step` (1 to the last), or ends the tour with 0 or a step past the last.
pub fn walkthrough(store: &mut Store, step: i64, now: &str) -> Result<Value> {
    ensure!(step >= 0, "`step` is 0 to end the tour, or 1 to {}", steps());
    if step == 0 || step as usize > STEPS.len() {
        end(store, now)?;
        return Ok(json!({ "step": 0, "ended": true, "note": "The demo, if there was one, is gone. Nothing real was changed." }));
    }
    ensure_demo(store, now)?;
    let current = &STEPS[step as usize - 1];
    let mark = Mark {
        name: TOUR_MARK.into(),
        text: format!("{}: {}\n\nPress n when ready for the next step.", current.title, current.text),
        colour: "blue".into(),
        at: now.into(),
        by: "tour".into(),
        ..Default::default()
    };
    store.set_mark(DESK, &mark)?;
    store.set_meta(STEP_KEY, &step.to_string())?;
    let target = match current.on {
        On::Tour => format!("mark:{DESK}:{TOUR_MARK}"),
        On::Pr => {
            let waiting: Vec<String> =
                store.items(Some("open"))?.into_iter().flat_map(|item| item.refs).filter(|reference| reference.contains('#')).collect();
            match waiting.first().cloned().or_else(|| store.list_prs().ok()?.into_iter().next().map(|row| row.pr.to_string())) {
                Some(pr) => pr,
                None => format!("mark:{DESK}:{TOUR_MARK}"),
            }
        }
    };
    store.set_meta(SELECT_KEY, &target)?;
    Ok(json!({
        "step": step, "of": STEPS.len(), "title": current.title, "text": current.text, "selected": target,
        "next": if step as usize == STEPS.len() { "call walkthrough with step 0 to end the tour".to_string() } else { format!("the user presses n, or says next: call walkthrough with step {}", step + 1) },
        "demo": !has_real_prs(store)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_desk_gets_a_demo_that_the_end_removes() {
        let mut store = Store::in_memory().unwrap();
        let shown = walkthrough(&mut store, 1, "2030-01-01T00:00:00Z").unwrap();
        assert_eq!((shown["step"].clone(), shown["of"].clone(), shown["demo"].clone()), (json!(1), json!(8), json!(true)));
        assert!(store.group_by_name(DEMO_GROUP).unwrap().is_some());
        assert_eq!(store.list_prs().unwrap().len(), 2);
        assert!(store.marks().unwrap()[DESK].iter().any(|mark| mark.name == TOUR_MARK && mark.text.contains("Press n")));
        assert_eq!(store.meta(STEP_KEY).unwrap().as_deref(), Some("1"));
        // The poller never reads the demo, and the step about a pull request selects one with the inbox item.
        assert!(store.watched().unwrap().is_empty());
        let shown = walkthrough(&mut store, 4, "t").unwrap();
        assert_eq!(shown["selected"], "demo/tour#1");
        assert_eq!(store.items(Some("open")).unwrap().len(), 1, "the demo item is made once");
        // The end takes everything of the tour away.
        let ended = walkthrough(&mut store, 0, "t").unwrap();
        assert_eq!(ended["ended"], true);
        assert!(store.list_prs().unwrap().is_empty() && store.items(Some("open")).unwrap().is_empty());
        assert!(store.group_by_name(DEMO_GROUP).unwrap().is_none());
        assert!(store.marks().unwrap().values().all(|marks| marks.is_empty()));
        assert_eq!(store.meta(SELECT_KEY).unwrap().as_deref(), Some(""));
    }

    #[test]
    fn a_desk_with_real_pull_requests_gets_no_demo_and_loses_nothing() {
        let mut store = crate::view::tests::sample_store();
        let before = store.list_prs().unwrap().len();
        let shown = walkthrough(&mut store, 2, "t").unwrap();
        assert_eq!(shown["demo"], false);
        assert!(store.group_by_name(DEMO_GROUP).unwrap().is_none());
        assert_eq!(store.list_prs().unwrap().len(), before);
        assert!(shown["selected"].as_str().unwrap().starts_with("acme/widgets#"));
        walkthrough(&mut store, 99, "t").unwrap();
        assert_eq!(store.list_prs().unwrap().len(), before);
        assert!(store.marks().unwrap().get(DESK).is_none_or(|marks| marks.iter().all(|mark| mark.name != TOUR_MARK)));
        assert!(walkthrough(&mut store, -1, "t").is_err());
    }
}
