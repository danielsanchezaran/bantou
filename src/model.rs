//! Data read from GitHub for one pull request, in the shape the rest of the desk uses.

use serde::{Deserialize, Serialize};

/// `owner/name#number`, the way a pull request is named on the command line and in tools.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PrRef {
    pub repo: String,
    pub number: i64,
}

impl PrRef {
    /// Parses `owner/name#12`.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let (repo, number) = text
            .rsplit_once('#')
            .ok_or_else(|| anyhow::anyhow!("expected owner/name#number, got `{text}`"))?;
        if repo.split('/').filter(|part| !part.is_empty()).count() != 2 {
            anyhow::bail!("expected owner/name#number, got `{text}`");
        }
        Ok(Self { repo: repo.to_string(), number: number.parse()? })
    }

    pub fn owner(&self) -> &str {
        self.repo.split('/').next().unwrap_or_default()
    }

    pub fn name(&self) -> &str {
        self.repo.split('/').nth(1).unwrap_or_default()
    }
}

impl std::fmt::Display for PrRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}#{}", self.repo, self.number)
    }
}

/// One check run or commit status on the head commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    /// `SUCCESS`, `FAILURE`, `PENDING`, `NEUTRAL`, `SKIPPED`, `CANCELLED`, `TIMED_OUT`, `ERROR`.
    pub conclusion: String,
    pub url: String,
}

impl Check {
    pub fn failed(&self) -> bool {
        matches!(
            self.conclusion.as_str(),
            "FAILURE" | "ERROR" | "CANCELLED" | "TIMED_OUT" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
        )
    }
}

/// A submitted review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub id: String,
    pub author: String,
    /// `APPROVED`, `CHANGES_REQUESTED`, `COMMENTED`, `DISMISSED`.
    pub state: String,
    pub commit: String,
    pub at: String,
    pub url: String,
    pub body: String,
}

/// A conversation comment or an inline review comment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub author: String,
    pub at: String,
    pub updated_at: String,
    pub url: String,
    /// File the comment is on; empty for conversation comments.
    pub path: String,
    pub body: String,
}

/// Everything one poll reads about a pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrSnapshot {
    pub pr: PrRef,
    pub title: String,
    pub url: String,
    pub author: String,
    /// `OPEN`, `MERGED`, `CLOSED`.
    pub state: String,
    pub is_draft: bool,
    /// `APPROVED`, `CHANGES_REQUESTED`, `REVIEW_REQUIRED` or empty.
    pub review_decision: String,
    /// `MERGEABLE`, `CONFLICTING`, `UNKNOWN`.
    pub mergeable: String,
    /// GitHub's merge state: `CLEAN`, `BLOCKED`, `BEHIND`, `DIRTY`, `UNSTABLE`, `DRAFT`, `UNKNOWN`.
    pub merge_state: String,
    pub head_sha: String,
    pub head_branch: String,
    pub base_branch: String,
    pub updated_at: String,
    pub additions: i64,
    pub deletions: i64,
    pub changed_files: i64,
    /// Rollup of the head commit: `SUCCESS`, `FAILURE`, `PENDING`, or empty without checks.
    pub ci_state: String,
    pub checks: Vec<Check>,
    pub reviews: Vec<Review>,
    pub comments: Vec<Comment>,
    pub review_comments: Vec<Comment>,
    /// Review threads not yet resolved.
    pub unresolved_threads: i64,
    /// Of those, the threads whose last comment is not the author's: they wait for the author's answer.
    pub unanswered_threads: i64,
    /// People and teams asked for a review who have not given one yet.
    pub requested_reviewers: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_reference() {
        let pr = PrRef::parse("acme/widgets#42").unwrap();
        assert_eq!((pr.owner(), pr.name(), pr.number), ("acme", "widgets", 42));
        assert_eq!(pr.to_string(), "acme/widgets#42");
    }

    #[test]
    fn rejects_a_reference_without_owner_or_number() {
        assert!(PrRef::parse("widgets#42").is_err());
        assert!(PrRef::parse("acme/widgets").is_err());
        assert!(PrRef::parse("acme/widgets#x").is_err());
    }
}
