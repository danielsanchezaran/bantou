//! The one overall state the board shows for a pull request.

use crate::store::PrRow;

/// The colour of a pull request's row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Light {
    /// Merged: purple.
    Merged,
    /// Closed without a merge: dim red.
    Closed,
    /// Added but not polled yet.
    Unknown,
    /// Draft: grey.
    Draft,
    /// Open, checks green, nothing blocking: green.
    Healthy,
    /// GitHub reports it mergeable and it is approved: bright green.
    Ready,
    /// Checks running: yellow.
    Pending,
    /// A check failed, it conflicts, or changes are requested: red.
    Failing,
}

/// Why an open pull request is not ready to merge, in the order a reader should fix them.
pub fn blockers(row: &PrRow, open_predecessors: &[String]) -> Vec<String> {
    let mut reasons = Vec::new();
    if row.is_draft {
        reasons.push("draft".to_string());
    }
    if row.ci_state == "FAILURE" {
        reasons.push("checks failed".to_string());
    }
    if row.mergeable == "CONFLICTING" {
        reasons.push("conflicts".to_string());
    }
    if row.review_decision == "CHANGES_REQUESTED" {
        reasons.push("changes requested".to_string());
    }
    if row.ci_state == "PENDING" {
        reasons.push("checks running".to_string());
    }
    if row.review_decision != "APPROVED" && row.review_decision != "CHANGES_REQUESTED" {
        reasons.push("not approved".to_string());
    }
    if row.merge_state == "BEHIND" {
        reasons.push("behind base".to_string());
    }
    if row.unresolved_threads > 0 {
        reasons.push(format!("{} open threads", row.unresolved_threads));
    }
    for predecessor in open_predecessors {
        reasons.push(format!("after {predecessor}"));
    }
    if reasons.is_empty() && row.merge_state != "CLEAN" {
        reasons.push(format!("GitHub: {}", row.merge_state.to_lowercase()));
    }
    reasons
}

/// The light of `row`; `open_predecessors` are pull requests that must merge before it and have not.
pub fn light(row: &PrRow, open_predecessors: &[String]) -> Light {
    match row.state.as_str() {
        "MERGED" => return Light::Merged,
        "CLOSED" => return Light::Closed,
        _ => {}
    }
    if row.polled_at.is_empty() {
        Light::Unknown
    } else if row.is_draft {
        Light::Draft
    } else if row.ci_state == "FAILURE" || row.mergeable == "CONFLICTING" || row.review_decision == "CHANGES_REQUESTED" {
        Light::Failing
    } else if blockers(row, open_predecessors).is_empty() {
        Light::Ready
    } else if row.ci_state == "PENDING" {
        Light::Pending
    } else {
        Light::Healthy
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::diff;
    use crate::github::tests::snapshot;
    use crate::store::Store;

    fn row(change: impl FnOnce(&mut PrRow)) -> PrRow {
        let mut store = Store::in_memory().unwrap();
        let snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
        let outcome = diff(None, &[], &snapshot, "dev", "t1");
        store.record_poll(&snapshot, &outcome.mergeable, None, &outcome.events, true, "t1").unwrap();
        let mut row = store.get_pr(&snapshot.pr).unwrap().unwrap();
        row.unresolved_threads = 0;
        change(&mut row);
        row
    }

    #[test]
    fn green_checks_without_approval_are_healthy_not_ready() {
        let row = row(|_| {});
        assert_eq!(light(&row, &[]), Light::Healthy);
        assert_eq!(blockers(&row, &[]), ["not approved"]);
    }

    #[test]
    fn approved_and_clean_is_ready_unless_a_predecessor_is_open() {
        let row = row(|row| {
            row.review_decision = "APPROVED".into();
            row.merge_state = "CLEAN".into();
        });
        assert_eq!(light(&row, &[]), Light::Ready);
        assert_eq!(light(&row, &["acme/gears#2".to_string()]), Light::Healthy);
    }

    #[test]
    fn failing_wins_over_everything_open() {
        assert_eq!(light(&row(|row| row.ci_state = "FAILURE".into()), &[]), Light::Failing);
        assert_eq!(light(&row(|row| row.mergeable = "CONFLICTING".into()), &[]), Light::Failing);
        assert_eq!(light(&row(|row| row.review_decision = "CHANGES_REQUESTED".into()), &[]), Light::Failing);
        assert_eq!(light(&row(|row| row.ci_state = "PENDING".into()), &[]), Light::Pending);
        assert_eq!(light(&row(|row| row.is_draft = true), &[]), Light::Draft);
        assert_eq!(light(&row(|row| row.state = "MERGED".into()), &[]), Light::Merged);
    }

    #[test]
    fn approved_but_blocked_by_github_says_so() {
        let row = row(|row| row.review_decision = "APPROVED".into());
        assert_eq!(blockers(&row, &[]), ["GitHub: blocked"]);
    }
}
