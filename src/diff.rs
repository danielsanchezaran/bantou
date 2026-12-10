//! Compares a fresh snapshot of a pull request with its stored row and names what changed.

use crate::model::{Check, PrSnapshot};
use crate::store::{NewEvent, PrRow};

/// What one poll of one pull request leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub events: Vec<NewEvent>,
    /// The mergeable value to store as confirmed.
    pub mergeable: String,
    /// A value seen once that the next poll must confirm.
    pub mergeable_pending: Option<String>,
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

fn event(kind: &str, actor: &str, summary: String, url: &str, external_id: String, at: &str, me: &str) -> NewEvent {
    NewEvent {
        kind: kind.to_string(),
        actor: actor.to_string(),
        summary,
        url: url.to_string(),
        external_id,
        at: at.to_string(),
        own: actor == me,
    }
}

/// Events of `new` against `old` (the stored row, `None` or never polled on first sight).
///
/// Reviews and comments are always listed; the store keeps each once. State changes are listed
/// only against a polled row. `me` is the user's login, `now` the poll time.
pub fn diff(old: Option<&PrRow>, old_checks: &[Check], new: &PrSnapshot, me: &str, now: &str) -> Outcome {
    let mut events = Vec::new();
    for review in &new.reviews {
        let summary = format!("{} on {}{}", review.state, short(&review.commit), text_after(": ", &review.body));
        events.push(event("review", &review.author, summary, &review.url, review.id.clone(), &review.at, me));
    }
    for comment in &new.comments {
        // An edited comment is news again: bots re-review by editing their comment in place.
        let id = format!("{}@{}", comment.id, comment.updated_at);
        events.push(event("comment", &comment.author, comment.body.clone(), &comment.url, id, &comment.updated_at, me));
    }
    for comment in &new.review_comments {
        let id = format!("{}@{}", comment.id, comment.updated_at);
        let summary = format!("{}: {}", comment.path, comment.body);
        events.push(event("review_comment", &comment.author, summary, &comment.url, id, &comment.updated_at, me));
    }

    let Some(old) = old.filter(|row| !row.polled_at.is_empty()) else {
        return Outcome { events, mergeable: new.mergeable.clone(), mergeable_pending: None };
    };

    if new.head_sha != old.head_sha {
        let summary = format!(
            "{} → {} (+{}/−{} in {} files, was +{}/−{} in {})",
            short(&old.head_sha),
            short(&new.head_sha),
            new.additions,
            new.deletions,
            new.changed_files,
            old.additions,
            old.deletions,
            old.changed_files
        );
        events.push(event("new_head", "", summary, &new.url, new.head_sha.clone(), now, me));
    }
    if new.state != old.state {
        let kind = match new.state.as_str() {
            "MERGED" => "merged",
            "CLOSED" => "closed",
            _ => "reopened",
        };
        events.push(event(kind, "", format!("into {}", new.base_branch), &new.url, format!("{}@{}", new.state, new.updated_at), now, me));
    }
    if new.is_draft != old.is_draft {
        let kind = if new.is_draft { "converted_to_draft" } else { "ready_for_review" };
        events.push(event(kind, "", String::new(), &new.url, format!("{}@{}", new.is_draft, new.updated_at), now, me));
    }
    if new.review_decision != old.review_decision && !new.review_decision.is_empty() {
        let id = format!("{}@{}", new.review_decision, new.updated_at);
        events.push(event("decision", "", new.review_decision.clone(), &new.url, id, now, me));
    }
    if new.merge_state == "BEHIND" && old.merge_state != "BEHIND" {
        let id = format!("{}@{}", new.head_sha, now);
        events.push(event("behind", "", format!("behind {}", new.base_branch), &new.url, id, now, me));
    }
    events.extend(ci_events(old, old_checks, new, me, now));

    let (mergeable, mergeable_pending) = debounce(&old.mergeable, old.mergeable_pending.as_deref(), &new.mergeable);
    if mergeable != old.mergeable {
        match (old.mergeable.as_str(), mergeable.as_str()) {
            (_, "CONFLICTING") => {
                let id = format!("{}@{}", new.head_sha, now);
                events.push(event("conflict", "", format!("conflicts with {}", new.base_branch), &new.url, id, now, me));
            }
            ("CONFLICTING", "MERGEABLE") => {
                let id = format!("{}@{}", new.head_sha, now);
                events.push(event("conflict_resolved", "", String::new(), &new.url, id, now, me));
            }
            _ => {}
        }
    }
    Outcome { events, mergeable, mergeable_pending }
}

fn text_after(separator: &str, text: &str) -> String {
    if text.is_empty() {
        String::new()
    } else {
        format!("{separator}{text}")
    }
}

/// Confirms a mergeable value only when two polls in a row report it.
///
/// GitHub answers `UNKNOWN` while it recomputes after every push to the base, so a single
/// reading is not trusted and `UNKNOWN` never replaces a known value.
fn debounce(stable: &str, pending: Option<&str>, raw: &str) -> (String, Option<String>) {
    if raw == "UNKNOWN" {
        (stable.to_string(), pending.map(str::to_string))
    } else if raw == stable {
        (stable.to_string(), None)
    } else if pending == Some(raw) || stable == "UNKNOWN" {
        (raw.to_string(), None)
    } else {
        (stable.to_string(), Some(raw.to_string()))
    }
}

fn ci_events(old: &PrRow, old_checks: &[Check], new: &PrSnapshot, me: &str, now: &str) -> Vec<NewEvent> {
    let mut events = Vec::new();
    let same_head = new.head_sha == old.head_sha;
    let newly_failed: Vec<&str> = new
        .checks
        .iter()
        .filter(|check| check.failed())
        .filter(|check| !(same_head && old_checks.iter().any(|before| before.name == check.name && before.failed())))
        .map(|check| check.name.as_str())
        .collect();
    if !newly_failed.is_empty() {
        let names = newly_failed.join(", ");
        let url = new.checks.iter().find(|check| check.failed()).map_or(new.url.as_str(), |check| check.url.as_str());
        let id = format!("{}:failed:{names}", new.head_sha);
        events.push(event("ci_failed", "", names, url, id, now, me));
    }
    let was_green = same_head && old.ci_state == "SUCCESS";
    if new.ci_state == "SUCCESS" && !was_green {
        events.push(event("ci_passed", "", String::new(), &new.url, format!("{}:passed", new.head_sha), now, me));
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::tests::snapshot;
    use crate::store::Store;

    const ME: &str = "dev";

    /// Stores `first`, then returns the events of `second` against it.
    fn second_poll(first: &PrSnapshot, second: &PrSnapshot) -> Outcome {
        let mut store = Store::in_memory().unwrap();
        let before = diff(None, &[], first, ME, "t1");
        store.record_poll(first, &before.mergeable, None, &before.events, true, "t1").unwrap();
        let row = store.get_pr(&first.pr).unwrap().unwrap();
        diff(Some(&row), &store.checks(row.id).unwrap(), second, ME, "t2")
    }

    fn kinds(outcome: &Outcome) -> Vec<&str> {
        outcome.events.iter().map(|event| event.kind.as_str()).filter(|kind| !kind.contains("comment") && *kind != "review").collect()
    }

    #[test]
    fn first_sight_lists_history_but_no_state_changes() {
        let outcome = diff(None, &[], &snapshot("abc", "MERGEABLE", "FAILURE"), ME, "t1");
        let all: Vec<_> = outcome.events.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(all, ["review", "comment", "review_comment"]);
        assert_eq!(outcome.mergeable, "MERGEABLE");
    }

    #[test]
    fn an_unchanged_pull_request_has_no_state_events() {
        let first = snapshot("abc", "MERGEABLE", "SUCCESS");
        assert!(kinds(&second_poll(&first, &first)).is_empty());
    }

    #[test]
    fn a_new_head_reports_both_diff_sizes() {
        let first = snapshot("abc", "MERGEABLE", "SUCCESS");
        let mut second = snapshot("def", "MERGEABLE", "PENDING");
        second.additions = 4;
        let outcome = second_poll(&first, &second);
        assert_eq!(kinds(&outcome), ["new_head"]);
        let head = outcome.events.iter().find(|event| event.kind == "new_head").unwrap();
        assert_eq!(head.summary, "abc → def (+4/−2 in 3 files, was +10/−2 in 3)");
    }

    #[test]
    fn green_on_a_new_head_is_reported_again() {
        let first = snapshot("abc", "MERGEABLE", "SUCCESS");
        let second = snapshot("def", "MERGEABLE", "SUCCESS");
        assert_eq!(kinds(&second_poll(&first, &second)), ["new_head", "ci_passed"]);
    }

    #[test]
    fn a_failed_check_is_named_once() {
        let green = snapshot("abc", "MERGEABLE", "SUCCESS");
        let red = snapshot("abc", "MERGEABLE", "FAILURE");
        let outcome = second_poll(&green, &red);
        assert_eq!(kinds(&outcome), ["ci_failed"]);
        assert_eq!(outcome.events.iter().find(|event| event.kind == "ci_failed").unwrap().summary, "tests");
        assert!(kinds(&second_poll(&red, &red)).is_empty());
    }

    #[test]
    fn a_conflict_needs_two_polls_and_unknown_is_ignored() {
        assert_eq!(debounce("MERGEABLE", None, "UNKNOWN"), ("MERGEABLE".to_string(), None));
        assert_eq!(debounce("MERGEABLE", None, "CONFLICTING"), ("MERGEABLE".to_string(), Some("CONFLICTING".to_string())));
        assert_eq!(debounce("MERGEABLE", Some("CONFLICTING"), "UNKNOWN"), ("MERGEABLE".to_string(), Some("CONFLICTING".to_string())));
        assert_eq!(debounce("MERGEABLE", Some("CONFLICTING"), "CONFLICTING"), ("CONFLICTING".to_string(), None));
        assert_eq!(debounce("MERGEABLE", Some("CONFLICTING"), "MERGEABLE"), ("MERGEABLE".to_string(), None));
        assert_eq!(debounce("UNKNOWN", None, "MERGEABLE"), ("MERGEABLE".to_string(), None));
    }

    #[test]
    fn a_confirmed_conflict_is_one_event() {
        let mut store = Store::in_memory().unwrap();
        let clean = snapshot("abc", "MERGEABLE", "SUCCESS");
        let dirty = snapshot("abc", "CONFLICTING", "SUCCESS");
        let unknown = snapshot("abc", "UNKNOWN", "SUCCESS");
        let mut conflicts = 0;
        for (index, poll) in [&clean, &dirty, &unknown, &dirty, &unknown, &dirty, &dirty].into_iter().enumerate() {
            let row = store.get_pr(&poll.pr).unwrap();
            let checks = row.as_ref().map(|row| store.checks(row.id).unwrap()).unwrap_or_default();
            let now = format!("t{index}");
            let outcome = diff(row.as_ref(), &checks, poll, ME, &now);
            conflicts += outcome.events.iter().filter(|event| event.kind == "conflict").count();
            store
                .record_poll(poll, &outcome.mergeable, outcome.mergeable_pending.as_deref(), &outcome.events, row.is_none(), &now)
                .unwrap();
        }
        assert_eq!(conflicts, 1);
    }

    #[test]
    fn merging_and_own_actions_are_marked() {
        let first = snapshot("abc", "MERGEABLE", "SUCCESS");
        let mut second = first.clone();
        second.state = "MERGED".to_string();
        second.comments[0].author = ME.to_string();
        second.comments[0].updated_at = "2030-01-03T00:00:00Z".to_string();
        let outcome = second_poll(&first, &second);
        assert_eq!(kinds(&outcome), ["merged"]);
        let edited = outcome.events.iter().find(|event| event.kind == "comment").unwrap();
        assert!(edited.own);
        assert!(edited.external_id.ends_with("@2030-01-03T00:00:00Z"));
    }
}
