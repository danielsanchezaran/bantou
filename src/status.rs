//! The one overall state the board shows for a pull request.

use chrono::{DateTime, Utc};

use crate::store::{Activity, PrRow};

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
    /// The monitor is merging it: purple, half filled.
    Merging,
    /// Checks running: yellow.
    Pending,
    /// A check failed, it conflicts, or changes are requested: red.
    Failing,
}

/// Why an open pull request is not ready to merge, in the order a reader should fix them.
///
/// `approved_by_comment` says that a comment after the last push counts as the approval.
pub fn blockers(row: &PrRow, open_predecessors: &[String], approved_by_comment: bool) -> Vec<String> {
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
    if row.review_decision != "APPROVED" && row.review_decision != "CHANGES_REQUESTED" && !approved_by_comment {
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
    // GitHub calls a pull request blocked while its own approval is missing; a counted comment stands in for it.
    let waived = approved_by_comment && row.merge_state == "BLOCKED";
    if reasons.is_empty() && row.merge_state != "CLEAN" && !waived {
        reasons.push(format!("GitHub: {}", row.merge_state.to_lowercase()));
    }
    reasons
}

/// The light of `row`; `open_predecessors` are pull requests that must merge before it and have not.
pub fn light(row: &PrRow, open_predecessors: &[String], approved_by_comment: bool) -> Light {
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
    } else if blockers(row, open_predecessors, approved_by_comment).is_empty() {
        Light::Ready
    } else if row.ci_state == "PENDING" {
        Light::Pending
    } else {
        Light::Healthy
    }
}

/// Whose move it is on an open pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Someone answered or pushed and the user's side has not reacted.
    Ours,
    /// The user's side acted last and waits for the others.
    Theirs,
}

/// Whose turn it is and for how long.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Waiting {
    pub turn: Turn,
    pub hours: i64,
}

/// Hours after which an unanswered pull request is marked stale when it is our turn.
pub const STALE_OURS_HOURS: i64 = 4;
/// Hours after which it is marked stale when it is the others' turn.
pub const STALE_THEIRS_HOURS: i64 = 48;

impl Waiting {
    pub fn is_stale(&self) -> bool {
        match self.turn {
            Turn::Ours => self.hours >= STALE_OURS_HOURS,
            Turn::Theirs => self.hours >= STALE_THEIRS_HOURS,
        }
    }

    /// `5h` below two days, `3d` from there.
    pub fn age(&self) -> String {
        if self.hours < 48 {
            format!("{}h", self.hours)
        } else {
            format!("{}d", self.hours / 24)
        }
    }
}

fn parse(time: &Option<String>) -> Option<DateTime<Utc>> {
    time.as_deref().and_then(|text| DateTime::parse_from_rfc3339(text).ok()).map(|time| time.with_timezone(&Utc))
}

/// Whose turn it is on `row`, from the last activity of each side.
///
/// A push counts for the author's side: ours on the user's own pull request, theirs on one the
/// user reviews. Closed, merged and draft pull requests wait for nobody.
pub fn waiting(row: &PrRow, activity: &Activity, me: &str, now: DateTime<Utc>) -> Option<Waiting> {
    if row.state != "OPEN" || row.is_draft {
        return None;
    }
    let (own, others, head) = (parse(&activity.own), parse(&activity.others), parse(&activity.head));
    let (ours, theirs) = if row.author == me { (own.max(head), others) } else { (own, others.max(head)) };
    let (turn, since) = match (ours, theirs) {
        // Nobody has written yet: the author moved last, by opening or pushing, so the other side is awaited.
        (None, None) => (if row.author == me { Turn::Theirs } else { Turn::Ours }, parse(&Some(row.updated_at.clone()))?),
        (ours, Some(theirs)) if ours.map_or(true, |ours| theirs > ours) => (Turn::Ours, theirs),
        (Some(ours), _) => (Turn::Theirs, ours),
        (None, Some(theirs)) => (Turn::Ours, theirs),
    };
    // A pull request whose checks fail or that conflicts is its author's to repair, whoever wrote last.
    let broken = row.ci_state == "FAILURE" || row.mergeable == "CONFLICTING";
    let turn = match broken {
        true if row.author == me => Turn::Ours,
        true => Turn::Theirs,
        false => turn,
    };
    Some(Waiting { turn, hours: (now - since).num_hours().max(0) })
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
        assert_eq!(light(&row, &[], false), Light::Healthy);
        assert_eq!(blockers(&row, &[], false), ["not approved"]);
    }

    #[test]
    fn approved_and_clean_is_ready_unless_a_predecessor_is_open() {
        let row = row(|row| {
            row.review_decision = "APPROVED".into();
            row.merge_state = "CLEAN".into();
        });
        assert_eq!(light(&row, &[], false), Light::Ready);
        assert_eq!(light(&row, &["acme/gears#2".to_string()], false), Light::Healthy);
    }

    #[test]
    fn failing_wins_over_everything_open() {
        assert_eq!(light(&row(|row| row.ci_state = "FAILURE".into()), &[], false), Light::Failing);
        assert_eq!(light(&row(|row| row.mergeable = "CONFLICTING".into()), &[], false), Light::Failing);
        assert_eq!(light(&row(|row| row.review_decision = "CHANGES_REQUESTED".into()), &[], false), Light::Failing);
        assert_eq!(light(&row(|row| row.ci_state = "PENDING".into()), &[], false), Light::Pending);
        assert_eq!(light(&row(|row| row.is_draft = true), &[], false), Light::Draft);
        assert_eq!(light(&row(|row| row.state = "MERGED".into()), &[], false), Light::Merged);
    }

    fn at(hour: u32) -> Option<String> {
        Some(format!("2030-01-02T{hour:02}:00:00Z"))
    }

    fn noon_next_day() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2030-01-03T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    #[test]
    fn a_review_after_our_push_makes_it_our_turn() {
        let mine = row(|row| row.author = "dev".into());
        let activity = Activity { own: None, others: at(10), head: at(8) };
        let waiting = waiting(&mine, &activity, "dev", noon_next_day()).unwrap();
        assert_eq!((waiting.turn, waiting.hours), (Turn::Ours, 26));
        assert!(waiting.is_stale());
        assert_eq!(waiting.age(), "26h");
    }

    #[test]
    fn our_push_after_a_review_hands_the_turn_back() {
        let mine = row(|row| row.author = "dev".into());
        let activity = Activity { own: None, others: at(10), head: at(11) };
        let waiting = waiting(&mine, &activity, "dev", noon_next_day()).unwrap();
        assert_eq!(waiting.turn, Turn::Theirs);
        assert!(!waiting.is_stale());
    }

    #[test]
    fn on_a_reviewed_pull_request_their_push_is_our_turn() {
        let theirs = row(|row| row.author = "colleague".into());
        let activity = Activity { own: at(9), others: None, head: at(11) };
        assert_eq!(waiting(&theirs, &activity, "dev", noon_next_day()).unwrap().turn, Turn::Ours);
        let merged = row(|row| row.state = "MERGED".into());
        assert_eq!(waiting(&merged, &activity, "dev", noon_next_day()), None);
    }

    #[test]
    fn approved_but_blocked_by_github_says_so() {
        let row = row(|row| row.review_decision = "APPROVED".into());
        assert_eq!(blockers(&row, &[], false), ["GitHub: blocked"]);
    }

    #[test]
    fn a_counted_comment_stands_in_for_the_approval() {
        // No GitHub approval, so GitHub reports the pull request as blocked.
        let row = row(|_| {});
        assert_eq!(blockers(&row, &[], false), ["not approved"]);
        assert_eq!(light(&row, &[], true), Light::Ready);
        // It stands in for the approval only: a requested change still blocks.
        let refused = super::tests::row(|row| row.review_decision = "CHANGES_REQUESTED".into());
        assert_eq!(light(&refused, &[], true), Light::Failing);
    }
}
