//! What the desk does, without a model, when a pull request becomes ready to merge.
//!
//! Each pull request has a merge mode. In `manual` the board only shows the ready mark. In `ask`
//! the desk puts a question into the user's inbox, once per head. In `auto` it tells the monitor
//! to merge. A question or an instruction belongs to one head: new commits withdraw it.

use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde_json::json;

use crate::config;
use crate::status::Light;
use crate::store::{NewItem, Store, FLAG_APPROVED_BY_COMMENT, FLAG_MERGING, FLAG_READY};
use crate::view::{short, Board};

/// The stored action of a merge question: the pull request and the head the answer is for.
pub fn merge_action(pr: &str, head: &str) -> String {
    json!({ "do": "merge", "pr": pr, "head": head }).to_string()
}

/// The command the monitor runs to merge exactly the head that was judged ready.
pub fn merge_command(pr: &crate::model::PrRef, method: &str, head: &str) -> String {
    format!("gh pr merge {} --repo {} --{method} --match-head-commit {head}", pr.number, pr.repo)
}

/// Brings the flags, the merge questions and the merge instructions in line with the polled state.
pub fn after_poll(store: &Store, merge: &config::Merge, now: DateTime<Utc>, local: DateTime<Local>) -> Result<()> {
    let counted = if merge.lgtm_counts { store.lgtm_after_head()? } else { Default::default() };
    store.replace_flags(FLAG_APPROVED_BY_COMMENT, &counted)?;
    let ready_since = store.flags(FLAG_READY)?;
    let stamp = now.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let board = Board::load(store, now)?;
    for item in board.items() {
        let reference = item.pr.to_string();
        if matches!(item.light, Light::Merged | Light::Closed) {
            store.set_flag(item.id, FLAG_MERGING, None)?;
        }
        if item.light != Light::Ready {
            store.set_flag(item.id, FLAG_READY, None)?;
            store.drop_merge_questions(&reference, None)?;
            continue;
        }
        let action = merge_action(&reference, &item.head_sha);
        store.drop_merge_questions(&reference, Some(&action))?;
        // The flag holds the head and the time it was first seen ready.
        let since = match ready_since.get(&item.id).and_then(|value| value.split_once(' ')).filter(|(head, _)| *head == item.head_sha) {
            Some((_, time)) => DateTime::parse_from_rfc3339(time).map_or(now, |time| time.with_timezone(&Utc)),
            None => {
                store.set_flag(item.id, FLAG_READY, Some(&format!("{} {stamp}", item.head_sha)))?;
                store.add_desk_event(item.id, "ready", "ready to merge", &item.head_sha, &stamp, false)?;
                now
            }
        };
        if (now - since).num_minutes() < merge.wait_minutes || !merge.window.is_open(local) {
            continue;
        }
        match item.merge_mode.as_str() {
            "ask" if !store.has_item_with_action(&action)? => {
                let body = format!(
                    "Approved, checks green, nothing open. Head {}.\n\n{}",
                    &item.head_sha[..item.head_sha.len().min(8)],
                    merge_command(&item.pr, &merge.method, &item.head_sha)
                );
                let question = NewItem {
                    kind: "merge_go".to_string(),
                    title: format!("Merge {}? {}", short(&item.pr), item.title),
                    body,
                    refs: vec![reference],
                    action,
                    created_by: "desk".to_string(),
                    send_at: String::new(),
                    ..NewItem::default()
                };
                store.add_item(&question, &stamp)?;
            }
            "auto" => {
                let summary = format!(
                    "ready and in merge mode auto: run `{}`, then call mark_merging",
                    merge_command(&item.pr, &merge.method, &item.head_sha)
                );
                store.add_desk_event(item.id, "merge_now", &summary, &item.head_sha, &stamp, true)?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::tests::snapshot;
    use crate::model::PrRef;
    use crate::poller::apply;
    use crate::view::tests::sample_store;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    fn run(store: &Store, merge: &config::Merge, time: &str) {
        after_poll(store, merge, at(time), at(time).with_timezone(&Local)).unwrap();
    }

    fn open_questions(store: &Store) -> Vec<String> {
        store.items(Some("open")).unwrap().into_iter().filter(|item| item.kind == "merge_go").map(|item| item.title).collect()
    }

    #[test]
    fn a_ready_pull_request_is_asked_about_once_per_head() {
        let mut store = sample_store();
        let merge = config::Merge::default();
        // In the sample, widgets#1 is approved and clean; its mode is `ask`.
        run(&store, &merge, "2030-01-02T04:00:00Z");
        assert_eq!(open_questions(&store), ["Merge widgets#1? Change 1"]);
        run(&store, &merge, "2030-01-02T04:02:00Z");
        assert_eq!(open_questions(&store).len(), 1);
        // "hold" closes the question; it is not asked again for the same head.
        let id = store.items(Some("open")).unwrap()[0].id;
        store.answer_item(id, "hold", "inbox", "t").unwrap();
        store.close_item(id, "done", "t").unwrap();
        run(&store, &merge, "2030-01-02T04:04:00Z");
        assert!(open_questions(&store).is_empty());
        // New commits that are ready again are a new question.
        let mut pushed = snapshot("def", "MERGEABLE", "SUCCESS");
        pushed.pr.number = 1;
        pushed.review_decision = "APPROVED".to_string();
        pushed.merge_state = "CLEAN".to_string();
        pushed.unresolved_threads = 0;
        apply(&mut store, &[pushed.clone()], "dev", "2030-01-02T05:00:00Z").unwrap();
        run(&store, &merge, "2030-01-02T05:00:00Z");
        assert_eq!(open_questions(&store).len(), 1);
        // A pull request that stops being ready withdraws its question.
        pushed.ci_state = "FAILURE".to_string();
        apply(&mut store, &[pushed], "dev", "2030-01-02T05:10:00Z").unwrap();
        run(&store, &merge, "2030-01-02T05:10:00Z");
        assert!(open_questions(&store).is_empty());
    }

    #[test]
    fn auto_mode_tells_the_monitor_after_the_wait_and_inside_the_window() {
        let mut store = sample_store();
        store.set_merge_mode(store.require_pr_id(&PrRef::parse("acme/widgets#1").unwrap()).unwrap(), "auto").unwrap();
        let merge = config::Merge { wait_minutes: 10, ..config::Merge::default() };
        run(&store, &merge, "2030-01-02T04:00:00Z");
        assert!(!store.monitor_has_news().unwrap(), "the wait has not passed");
        run(&store, &merge, "2030-01-02T04:10:00Z");
        let events = store.take_events().unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].summary.contains("gh pr merge 1 --repo acme/widgets --squash --match-head-commit abc"), "{}", events[0].summary);
        // Told once per head.
        run(&store, &merge, "2030-01-02T04:12:00Z");
        assert!(!store.monitor_has_news().unwrap());
        assert!(open_questions(&store).is_empty());
        // A closed window holds everything back.
        let mut other = sample_store();
        let closed = config::Merge {
            window: config::Schedule { start_hour: 0, end_hour: 0, ..config::Schedule::default() },
            ..config::Merge::default()
        };
        run(&other, &closed, "2030-01-02T04:00:00Z");
        assert!(open_questions(&other).is_empty());
        let _ = &mut other;
    }

    #[test]
    fn a_counted_comment_makes_an_unapproved_pull_request_ready() {
        let mut store = sample_store();
        // widgets#2 is green but nobody approved it on GitHub.
        let mut commented = snapshot("abc", "MERGEABLE", "SUCCESS");
        commented.pr.number = 2;
        commented.unresolved_threads = 0;
        commented.comments.push(crate::model::Comment {
            id: "c9".to_string(),
            author: "reviewer".to_string(),
            at: "2030-01-02T04:30:00Z".to_string(),
            updated_at: "2030-01-02T04:30:00Z".to_string(),
            url: String::new(),
            path: String::new(),
            body: "LGTM, thanks".to_string(),
        });
        apply(&mut store, &[commented], "dev", "2030-01-02T05:00:00Z").unwrap();
        // widgets#1 merges first, so mark it merged to leave #2 without an open predecessor.
        let mut merged = snapshot("abc", "MERGEABLE", "SUCCESS");
        merged.pr.number = 1;
        merged.state = "MERGED".to_string();
        apply(&mut store, &[merged], "dev", "2030-01-02T05:00:00Z").unwrap();
        run(&store, &config::Merge::default(), "2030-01-02T05:00:00Z");
        assert!(open_questions(&store).is_empty(), "the default policy needs a GitHub approval");
        run(&store, &config::Merge { lgtm_counts: true, ..config::Merge::default() }, "2030-01-02T05:01:00Z");
        assert_eq!(open_questions(&store), ["Merge widgets#2? Add the thing"]);
    }
}
