//! Reads pull requests from GitHub through the user's `gh`, one GraphQL request for all of them.

use std::collections::HashSet;
use std::process::Command;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::model::{Check, Comment, PrRef, PrSnapshot, Review};

const FIELDS: &str = r#"
fragment F on PullRequest {
  number title url state isDraft reviewDecision mergeable mergeStateStatus
  headRefOid headRefName baseRefName updatedAt additions deletions changedFiles
  author { __typename login }
  reviewRequests(first: 20) { nodes { requestedReviewer { __typename ... on User { login } ... on Bot { login } ... on Team { slug } } } }
  commits(last: 1) { nodes { commit { statusCheckRollup { state contexts(first: 100) { nodes {
    __typename
    ... on CheckRun { name status conclusion detailsUrl }
    ... on StatusContext { context state targetUrl }
  } } } } } }
  baseRef { target { ... on Commit { statusCheckRollup { state contexts(first: 100) { nodes {
    __typename
    ... on CheckRun { name status conclusion }
    ... on StatusContext { context state }
  } } } } } }
  reviews(last: 60) { nodes { id state submittedAt url body author { __typename login } commit { oid } } }
  comments(last: 60) { nodes { id createdAt updatedAt url body author { __typename login } } }
  reviewThreads(last: 100) { nodes { isResolved comments(last: 30) { nodes {
    id createdAt updatedAt url path body author { __typename login }
  } } } }
}"#;

/// Longest comment or review text kept; the link leads to the rest.
const BODY_LIMIT: usize = 600;

/// The GraphQL document that reads every pull request of `prs`, aliased `p0`, `p1`, ...
pub fn build_query(prs: &[PrRef]) -> String {
    let mut query = String::from("query {\n");
    for (index, pr) in prs.iter().enumerate() {
        query.push_str(&format!(
            // Whether a check is required depends on the pull request, so this part cannot sit in the shared fragment.
            "  p{index}: repository(owner: {owner}, name: {name}) {{ pullRequest(number: {number}) {{ ...F \
             required: commits(last: 1) {{ nodes {{ commit {{ statusCheckRollup {{ contexts(first: 100) {{ nodes {{ \
             ... on CheckRun {{ name isRequired(pullRequestNumber: {number}) }} \
             ... on StatusContext {{ context isRequired(pullRequestNumber: {number}) }} }} }} }} }} }} }} }} }}\n",
            owner = Value::from(pr.owner()),
            name = Value::from(pr.name()),
            number = pr.number,
        ));
    }
    query.push_str("}\n");
    query.push_str(FIELDS);
    query
}

/// Runs `gh api graphql` with `query` and returns the parsed response.
pub fn run_graphql(gh: &str, query: &str) -> Result<Value> {
    let output = Command::new(gh)
        .args(["api", "graphql", "-f", &format!("query={query}")])
        .output()
        .with_context(|| format!("could not run `{gh}`"))?;
    // gh exits non-zero when some aliases fail but still prints the data of the others.
    let response: Value = serde_json::from_slice(&output.stdout).with_context(|| {
        format!("gh returned no JSON: {}", String::from_utf8_lossy(&output.stderr).trim())
    })?;
    if response.get("data").map_or(true, Value::is_null) {
        bail!("GitHub returned no data: {}", response.get("errors").unwrap_or(&Value::Null));
    }
    Ok(response)
}

/// The login `gh` is signed in with.
pub fn current_login(gh: &str) -> Result<String> {
    let output = Command::new(gh)
        .args(["api", "user", "--jq", ".login"])
        .output()
        .with_context(|| format!("could not run `{gh}`"))?;
    if !output.status.success() {
        bail!("gh api user failed: {}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Reads all of `prs` in one request. A pull request GitHub cannot return comes back as an error text.
pub fn fetch(gh: &str, prs: &[PrRef]) -> Result<Vec<Result<PrSnapshot, String>>> {
    if prs.is_empty() {
        return Ok(Vec::new());
    }
    let response = run_graphql(gh, &build_query(prs))?;
    Ok(parse_response(prs, &response))
}

/// Open pull requests found by a GitHub search such as `is:pr is:open author:@me org:acme`.
pub fn search(gh: &str, search_query: &str) -> Result<Vec<PrRef>> {
    let query = format!(
        "query {{ search(query: {}, type: ISSUE, first: 100) {{ nodes {{ ... on PullRequest {{ number repository {{ nameWithOwner }} }} }} }} }}",
        Value::from(search_query)
    );
    let response = run_graphql(gh, &query)?;
    let nodes = response["data"]["search"]["nodes"].as_array().cloned().unwrap_or_default();
    Ok(nodes
        .iter()
        .filter_map(|node| {
            Some(PrRef {
                repo: node["repository"]["nameWithOwner"].as_str()?.to_string(),
                number: node["number"].as_i64()?,
            })
        })
        .collect())
}

/// Turns the response of [`build_query`] into one snapshot per requested pull request, in order.
pub fn parse_response(prs: &[PrRef], response: &Value) -> Vec<Result<PrSnapshot, String>> {
    prs.iter()
        .enumerate()
        .map(|(index, pr)| {
            let node = &response["data"][format!("p{index}")]["pullRequest"];
            if node.is_null() {
                return Err(format!("{pr}: not returned by GitHub (missing, or no access)"));
            }
            let raw: RawPr = serde_json::from_value(node.clone()).map_err(|error| format!("{pr}: {error}"))?;
            let contexts = &node["required"]["nodes"][0]["commit"]["statusCheckRollup"]["contexts"]["nodes"];
            let required = contexts
                .as_array()
                .into_iter()
                .flatten()
                .filter(|context| context["isRequired"] == true)
                .filter_map(|context| context["name"].as_str().or(context["context"].as_str()).map(str::to_string))
                .collect();
            Ok(raw.into_snapshot(pr.clone(), &required))
        })
        .collect()
}

#[derive(Deserialize)]
struct Actor {
    #[serde(rename = "__typename", default)]
    kind: String,
    /// A team has a slug instead of a login.
    #[serde(alias = "slug", default)]
    login: String,
}

/// The suffix of an automated account's name, as GitHub's REST API writes it.
pub const BOT_SUFFIX: &str = "[bot]";

fn login(actor: Option<Actor>) -> String {
    match actor {
        // A deleted account has no author.
        None => "ghost".to_string(),
        // Marked, so that a bot's comment is not taken for a person's answer.
        Some(actor) if actor.kind == "Bot" => format!("{}{BOT_SUFFIX}", actor.login),
        Some(actor) => actor.login,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRequest {
    requested_reviewer: Option<Actor>,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPr {
    title: String,
    url: String,
    state: String,
    is_draft: bool,
    review_decision: Option<String>,
    mergeable: String,
    merge_state_status: String,
    head_ref_oid: String,
    head_ref_name: String,
    base_ref_name: String,
    updated_at: String,
    additions: i64,
    deletions: i64,
    changed_files: i64,
    author: Option<Actor>,
    review_requests: Nodes<RawRequest>,
    /// Missing in a response once the base branch was deleted.
    #[serde(default)]
    base_ref: Option<RawBase>,
    commits: Nodes<RawCommitNode>,
    reviews: Nodes<RawReview>,
    comments: Nodes<RawComment>,
    review_threads: Nodes<RawThread>,
}

#[derive(Deserialize)]
struct RawCommitNode {
    commit: RawCommit,
}

#[derive(Deserialize)]
struct RawBase {
    target: Option<RawCommit>,
}

/// The conclusion given to a failed check that fails on the base branch too: not this pull request's doing.
pub const FAILS_ON_BASE: &str = "FAILS_ON_BASE";

/// The conclusion given to a failed check that the repository does not require for a merge, when it requires others.
pub const FAILED_NOT_REQUIRED: &str = "FAILED_NOT_REQUIRED";

/// Marks the failed checks that do not count against the pull request, and gives the state of what is left.
///
/// A failure does not count when the check fails on the base too, or when the repository requires
/// some checks for a merge and this one is not among them.
fn excuse_failures(ci_state: String, checks: &mut [Check], base: Vec<Check>, required: &HashSet<String>) -> String {
    let failing_on_base: HashSet<String> = base.into_iter().filter(Check::failed).map(|check| check.name).collect();
    let mut excused = false;
    for check in checks.iter_mut().filter(|check| check.failed()) {
        if failing_on_base.contains(&check.name) {
            check.conclusion = FAILS_ON_BASE.to_string();
        } else if !required.is_empty() && !required.contains(&check.name) {
            check.conclusion = FAILED_NOT_REQUIRED.to_string();
        } else {
            continue;
        }
        excused = true;
    }
    if !excused || ci_state != "FAILURE" || checks.iter().any(Check::failed) {
        return ci_state;
    }
    if checks.iter().any(|check| check.conclusion == "PENDING") { "PENDING" } else { "SUCCESS" }.to_string()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCommit {
    status_check_rollup: Option<RawRollup>,
}

#[derive(Deserialize)]
struct RawRollup {
    state: String,
    contexts: Nodes<RawContext>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawContext {
    name: Option<String>,
    status: Option<String>,
    conclusion: Option<String>,
    details_url: Option<String>,
    context: Option<String>,
    state: Option<String>,
    target_url: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReview {
    id: String,
    state: String,
    submitted_at: Option<String>,
    url: String,
    body: String,
    author: Option<Actor>,
    commit: Option<RawOid>,
}

#[derive(Deserialize)]
struct RawOid {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawComment {
    id: String,
    created_at: String,
    updated_at: String,
    url: String,
    body: String,
    path: Option<String>,
    author: Option<Actor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawThread {
    is_resolved: bool,
    comments: Nodes<RawComment>,
}

fn shorten(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(BODY_LIMIT) {
        Some((cut, _)) => format!("{}…", &flat[..cut]),
        None => flat,
    }
}

impl RawContext {
    fn into_check(self) -> Check {
        match self.name {
            // A check run reports a conclusion only once it has completed.
            Some(name) => Check {
                name,
                conclusion: match (self.status.as_deref(), self.conclusion) {
                    (Some("COMPLETED"), Some(conclusion)) => conclusion,
                    _ => "PENDING".to_string(),
                },
                url: self.details_url.unwrap_or_default(),
            },
            None => Check {
                name: self.context.unwrap_or_default(),
                conclusion: match self.state.as_deref() {
                    Some("EXPECTED") | None => "PENDING".to_string(),
                    Some(state) => state.to_string(),
                },
                url: self.target_url.unwrap_or_default(),
            },
        }
    }
}

impl RawComment {
    fn into_comment(self) -> Comment {
        Comment {
            id: self.id,
            author: login(self.author),
            at: self.created_at,
            updated_at: self.updated_at,
            url: self.url,
            path: self.path.unwrap_or_default(),
            body: shorten(&self.body),
        }
    }
}

impl RawPr {
    fn into_snapshot(self, pr: PrRef, required: &HashSet<String>) -> PrSnapshot {
        let rollup = self.commits.nodes.into_iter().next().and_then(|node| node.commit.status_check_rollup);
        let (ci_state, mut checks): (String, Vec<Check>) = match rollup {
            Some(rollup) => (
                match rollup.state.as_str() {
                    "EXPECTED" => "PENDING".to_string(),
                    "ERROR" => "FAILURE".to_string(),
                    state => state.to_string(),
                },
                rollup.contexts.nodes.into_iter().map(RawContext::into_check).collect(),
            ),
            None => (String::new(), Vec::new()),
        };
        let base_rollup = self.base_ref.and_then(|base| base.target).and_then(|commit| commit.status_check_rollup);
        let base_checks = base_rollup.map(|rollup| rollup.contexts.nodes.into_iter().map(RawContext::into_check).collect()).unwrap_or_default();
        let ci_state = excuse_failures(ci_state, &mut checks, base_checks, required);
        let unresolved_threads = self.review_threads.nodes.iter().filter(|thread| !thread.is_resolved).count() as i64;
        // An open thread whose last word is not the author's still waits for the author's answer.
        let author_login = self.author.as_ref().map(|author| author.login.as_str());
        let unanswered_threads = self
            .review_threads
            .nodes
            .iter()
            .filter(|thread| !thread.is_resolved)
            .filter(|thread| thread.comments.nodes.last().and_then(|comment| comment.author.as_ref()).map(|author| author.login.as_str()) != author_login)
            .count() as i64;
        PrSnapshot {
            pr,
            title: self.title,
            url: self.url,
            author: login(self.author),
            state: self.state,
            is_draft: self.is_draft,
            review_decision: self.review_decision.unwrap_or_default(),
            mergeable: self.mergeable,
            merge_state: self.merge_state_status,
            head_sha: self.head_ref_oid,
            head_branch: self.head_ref_name,
            base_branch: self.base_ref_name,
            updated_at: self.updated_at,
            additions: self.additions,
            deletions: self.deletions,
            changed_files: self.changed_files,
            ci_state,
            checks,
            reviews: self
                .reviews
                .nodes
                .into_iter()
                // A review still being written has no submission time and is visible only to its author.
                .filter_map(|review| {
                    Some(Review {
                        at: review.submitted_at?,
                        id: review.id,
                        author: login(review.author),
                        state: review.state,
                        commit: review.commit.map(|commit| commit.oid).unwrap_or_default(),
                        url: review.url,
                        body: shorten(&review.body),
                    })
                })
                .collect(),
            comments: self.comments.nodes.into_iter().map(RawComment::into_comment).collect(),
            review_comments: self
                .review_threads
                .nodes
                .into_iter()
                .flat_map(|thread| thread.comments.nodes)
                .map(RawComment::into_comment)
                .collect(),
            unresolved_threads,
            unanswered_threads,
            requested_reviewers: self.review_requests.nodes.into_iter().filter_map(|request| request.requested_reviewer).map(|who| login(Some(who))).collect(),
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A response for one pull request, with the fields tests change exposed as arguments.
    pub fn response_json(head: &str, mergeable: &str, ci: &str) -> Value {
        let requests = serde_json::json!({ "nodes": [
            { "requestedReviewer": { "__typename": "User", "login": "rev2" } },
            { "requestedReviewer": { "__typename": "Team", "slug": "core" } },
            { "requestedReviewer": null }
        ] });
        serde_json::json!({ "data": { "p0": { "pullRequest": {
            "number": 7, "title": "Add the thing", "url": "https://example.test/acme/widgets/pull/7",
            "state": "OPEN", "isDraft": false, "reviewDecision": "REVIEW_REQUIRED",
            "mergeable": mergeable, "mergeStateStatus": "BLOCKED",
            "headRefOid": head, "headRefName": "feat/thing", "baseRefName": "main",
            "updatedAt": "2030-01-02T03:04:05Z", "additions": 10, "deletions": 2, "changedFiles": 3,
            "author": { "__typename": "User", "login": "dev" },
            "reviewRequests": requests,
            "commits": { "nodes": [ { "commit": { "statusCheckRollup": { "state": ci, "contexts": { "nodes": [
                { "__typename": "CheckRun", "name": "tests", "status": "COMPLETED", "conclusion": ci, "detailsUrl": "https://example.test/run/1" },
                { "__typename": "CheckRun", "name": "lint", "status": "IN_PROGRESS", "conclusion": null, "detailsUrl": "" },
                { "__typename": "StatusContext", "context": "license", "state": "SUCCESS", "targetUrl": "" }
            ] } } } } ] },
            "reviews": { "nodes": [
                { "id": "R1", "state": "COMMENTED", "submittedAt": "2030-01-02T01:00:00Z", "url": "u", "body": "looks  fine\nto me", "author": { "login": "reviewer" }, "commit": { "oid": head } },
                { "id": "R2", "state": "PENDING", "submittedAt": null, "url": "u", "body": "", "author": { "login": "dev" }, "commit": null }
            ] },
            "comments": { "nodes": [
                { "id": "C1", "createdAt": "2030-01-02T02:00:00Z", "updatedAt": "2030-01-02T02:00:00Z", "url": "u", "body": "please rebase", "author": null }
            ] },
            "reviewThreads": { "nodes": [
                { "isResolved": false, "comments": { "nodes": [
                    { "id": "T1", "createdAt": "2030-01-02T02:30:00Z", "updatedAt": "2030-01-02T02:30:00Z", "url": "u", "path": "src/lib.rs", "body": "off by one", "author": { "__typename": "Bot", "login": "linter" } }
                ] } },
                { "isResolved": true, "comments": { "nodes": [] } }
            ] }
        } } } })
    }

    pub fn snapshot(head: &str, mergeable: &str, ci: &str) -> PrSnapshot {
        let pr = PrRef::parse("acme/widgets#7").unwrap();
        parse_response(&[pr], &response_json(head, mergeable, ci)).remove(0).unwrap()
    }

    #[test]
    fn query_names_every_pull_request_once() {
        let prs = [PrRef::parse("acme/widgets#7").unwrap(), PrRef::parse("acme/gears#9").unwrap()];
        let query = build_query(&prs);
        assert!(query.contains(r#"p0: repository(owner: "acme", name: "widgets") { pullRequest(number: 7)"#));
        assert!(query.contains(r#"p1: repository(owner: "acme", name: "gears") { pullRequest(number: 9)"#));
    }

    #[test]
    fn parses_checks_reviews_and_comments() {
        let snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
        assert_eq!(snapshot.ci_state, "SUCCESS");
        let conclusions: Vec<_> = snapshot.checks.iter().map(|check| (check.name.as_str(), check.conclusion.as_str())).collect();
        assert_eq!(conclusions, [("tests", "SUCCESS"), ("lint", "PENDING"), ("license", "SUCCESS")]);
        // The unsubmitted review is dropped, and whitespace in bodies is flattened.
        assert_eq!(snapshot.reviews.len(), 1);
        assert_eq!(snapshot.reviews[0].body, "looks fine to me");
        assert_eq!(snapshot.comments[0].author, "ghost");
        assert_eq!(snapshot.review_comments[0].path, "src/lib.rs");
        assert_eq!(snapshot.unresolved_threads, 1);
        // A bot is marked as one; people and teams still asked for a review are listed.
        assert_eq!(snapshot.review_comments[0].author, "linter[bot]");
        assert_eq!(snapshot.requested_reviewers, ["rev2", "core"]);
    }

    #[test]
    fn a_check_that_fails_on_the_base_too_does_not_fail_the_pull_request() {
        let check = |name: &str, conclusion: &str| Check { name: name.to_string(), conclusion: conclusion.to_string(), url: String::new() };
        let none = HashSet::new();
        let mut checks = vec![check("config", "FAILURE"), check("tests", "SUCCESS")];
        let state = excuse_failures("FAILURE".to_string(), &mut checks, vec![check("config", "FAILURE"), check("tests", "SUCCESS")], &none);
        assert_eq!((state.as_str(), checks[0].conclusion.as_str()), ("SUCCESS", FAILS_ON_BASE));
        // A failure of its own still fails it, and a green base excuses nothing.
        let mut own = vec![check("config", "FAILURE"), check("tests", "FAILURE")];
        assert_eq!(excuse_failures("FAILURE".to_string(), &mut own, vec![check("config", "FAILURE")], &none), "FAILURE");
        let mut green_base = vec![check("config", "FAILURE")];
        assert_eq!(excuse_failures("FAILURE".to_string(), &mut green_base, vec![check("config", "SUCCESS")], &none), "FAILURE");
        assert_eq!(green_base[0].conclusion, "FAILURE");
        // Where the repository requires some checks, a failed check outside them does not count; a required one does.
        let required = HashSet::from(["tests".to_string()]);
        let mut optional = vec![check("config", "FAILURE"), check("tests", "SUCCESS")];
        assert_eq!(excuse_failures("FAILURE".to_string(), &mut optional, Vec::new(), &required), "SUCCESS");
        assert_eq!(optional[0].conclusion, FAILED_NOT_REQUIRED);
        let mut needed = vec![check("tests", "FAILURE")];
        assert_eq!(excuse_failures("FAILURE".to_string(), &mut needed, Vec::new(), &required), "FAILURE");
    }

    #[test]
    fn a_missing_pull_request_is_an_error_for_that_entry_only() {
        let prs = [PrRef::parse("acme/widgets#7").unwrap(), PrRef::parse("acme/widgets#8").unwrap()];
        let parsed = parse_response(&prs, &response_json("abc", "MERGEABLE", "SUCCESS"));
        assert!(parsed[0].is_ok());
        assert!(parsed[1].as_ref().unwrap_err().contains("acme/widgets#8"));
    }

    #[test]
    fn long_bodies_are_cut_on_a_character_boundary() {
        let text = "é".repeat(BODY_LIMIT + 5);
        let short = shorten(&text);
        assert_eq!(short.chars().count(), BODY_LIMIT + 1);
        assert!(short.ends_with('…'));
    }
}
