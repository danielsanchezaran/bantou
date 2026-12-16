//! Turns the store into the rows the board shows. No drawing here.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};

use crate::marks::{Mark, DESK, SUMMARY};
use crate::model::PrRef;
use crate::sessions::TaskMark;
use crate::status::{self, Light, Turn, Waiting};
use crate::store::{Activity, EdgeRow, PrRow, Store, FLAG_APPROVED_BY_COMMENT, FLAG_MERGING};

/// Days a merged or closed pull request stays on the board.
const KEEP_FINISHED_DAYS: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The user's own groups and the ones they depend on.
    Groups,
    /// Pull requests the user is asked to review.
    Review,
    /// Everything waiting too long, oldest first.
    Stale,
    /// All events in time order.
    Activity,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Groups, Tab::Review, Tab::Stale, Tab::Activity];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Groups => "Groups",
            Tab::Review => "To review",
            Tab::Stale => "Stale",
            Tab::Activity => "Activity",
        }
    }
}

/// One pull request as the board shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrItem {
    pub id: i64,
    pub pr: PrRef,
    pub title: String,
    pub url: String,
    pub author: String,
    pub light: Light,
    /// `manual`, `ask` or `auto`.
    pub merge_mode: String,
    /// Events the user has not seen.
    pub news: i64,
    /// Open inbox items about this pull request.
    pub needs_you: usize,
    /// Whether a task about it is with a session, and whether that session has read it.
    pub task: Option<TaskMark>,
    pub waiting: Option<Waiting>,
    /// What the agent wants shown on it.
    pub marks: Vec<Mark>,
    pub blockers: Vec<String>,
    pub head_sha: String,
    /// Review points not yet addressed, or addressed but not checked again on the current head.
    pub open_points: usize,
    /// Pull requests that must merge first and are still open.
    pub after: Vec<PrRef>,
}

impl PrItem {
    pub fn is_stale(&self) -> bool {
        self.waiting.is_some_and(|waiting| waiting.is_stale())
    }

    /// The user's move: an inbox item about it is open, or the agent's mark says the turn is ours.
    pub fn is_yours(&self) -> bool {
        self.needs_you > 0 || self.waiting.and_then(|waiting| waiting.turn) == Some(Turn::Ours)
    }

    /// Somebody else's move, by the agent's mark, and nothing in the inbox.
    pub fn is_theirs(&self) -> bool {
        !self.is_yours() && self.waiting.and_then(|waiting| waiting.turn) == Some(Turn::Theirs)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Group {
        name: String,
        kind: String,
        /// The worst light among the open members.
        light: Light,
        members: usize,
        news: i64,
        /// Open inbox items about the group or its members.
        needs_you: usize,
        stale: usize,
        collapsed: bool,
    },
    Pr(PrItem),
    /// What a session works on that is not a pull request yet.
    Work {
        work: crate::work::WorkRow,
        now: DateTime<Utc>,
    },
    /// A mark of the agent on the whole desk (`target` is `desk`) or on a group (`group:<name>`).
    Mark {
        target: String,
        mark: Mark,
    },
    Event {
        pr: PrRef,
        kind: String,
        actor: String,
        summary: String,
        at: String,
        seen: bool,
    },
}

/// Everything about the pull requests that the rows are built from.
pub struct Board {
    items: HashMap<i64, PrItem>,
    order: HashMap<i64, usize>,
    /// Open inbox items per reference (`owner/name#number` or `group:<name>`).
    needs: HashMap<String, usize>,
    /// Minutes since GitHub was last read, when that is too long ago to trust what is shown.
    pub old_minutes: Option<i64>,
    /// Work of sessions that is not a pull request yet.
    work: Vec<crate::work::WorkRow>,
    now: DateTime<Utc>,
}

/// Minutes without a poll after which the desk says its picture of GitHub is old.
pub const OLD_AFTER_MINUTES: i64 = 10;

impl Board {
    pub fn load(store: &Store, now: DateTime<Utc>) -> Result<Self> {
        let me = store.meta("login")?.unwrap_or_default();
        let rows = store.list_prs()?;
        let edges = store.edges()?;
        let unseen = store.unseen_counts()?;
        let activity = store.activity()?;
        let open: HashSet<&PrRef> = rows.iter().filter(|row| row.state != "MERGED").map(|row| &row.pr).collect();
        let no_activity = Activity::default();
        let old_minutes = store
            .meta("last_poll")?
            .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
            .map(|at| (now - at.with_timezone(&Utc)).num_minutes())
            .filter(|minutes| *minutes >= OLD_AFTER_MINUTES);
        let old = old_minutes.map(|minutes| format!("GitHub not read for {minutes} min"));
        let tasks = store.task_marks()?;
        let approved_by_comment = store.flags(FLAG_APPROVED_BY_COMMENT)?;
        let merging = store.flags(FLAG_MERGING)?;
        let points = store.open_point_counts()?;
        let all_marks = store.marks()?;
        let mut needs: HashMap<String, usize> = HashMap::new();
        for item in store.items(Some("open"))? {
            for reference in item.refs {
                *needs.entry(reference).or_default() += 1;
            }
        }
        let mut items = HashMap::new();
        for row in rows.iter().filter(|row| keep(row, now)) {
            let after: Vec<PrRef> = edges
                .iter()
                .filter(|edge| edge.to == row.pr && edge.kind != "pinned_by" && open.contains(&edge.from))
                .map(|edge| edge.from.clone())
                .collect();
            let names: Vec<String> = after.iter().map(short).collect();
            let by_comment = approved_by_comment.contains_key(&row.id);
            // The monitor's merge counts only for the head it started on.
            let merging_now = row.state == "OPEN" && merging.get(&row.id).is_some_and(|head| *head == row.head_sha);
            let marks: Vec<Mark> = all_marks.get(&row.pr.to_string()).cloned().unwrap_or_default();
            let hold = marks.iter().find(|mark| mark.holds_merge);
            // Failed checks a mark excuses leave the pull request judged by its other checks.
            let judged;
            let row = match marks.iter().any(|mark| !mark.excuses_check.is_empty()) {
                true if row.ci_state == "FAILURE" => {
                    let checks = store.checks(row.id)?;
                    let counts = |check: &&crate::model::Check| !marks.iter().any(|mark| mark.excuses_check == check.name);
                    let state = if checks.iter().filter(counts).any(|check| check.failed()) {
                        "FAILURE"
                    } else if checks.iter().filter(counts).any(|check| check.conclusion == "PENDING") {
                        "PENDING"
                    } else {
                        "SUCCESS"
                    };
                    judged = PrRow { ci_state: state.to_string(), ..row.clone() };
                    &judged
                }
                _ => row,
            };
            let light = match status::light(row, &names, by_comment) {
                _ if merging_now => Light::Merging,
                // A hold keeps an otherwise ready pull request from being merged.
                Light::Ready if hold.is_some() => Light::Healthy,
                // An old picture of GitHub proves nothing about readiness.
                Light::Ready if old.is_some() => Light::Healthy,
                light => light,
            };
            let mut waiting = status::waiting(row, activity.get(&row.id).unwrap_or(&no_activity), &me, now);
            // A mark that says whose move it is stands until somebody else writes on the pull request.
            let turn_mark = marks.iter().rev().filter(|mark| !mark.turn.is_empty()).find_map(|mark| {
                let set_at = DateTime::parse_from_rfc3339(&mark.at).ok()?.with_timezone(&Utc);
                let answered = activity
                    .get(&row.id)
                    .and_then(|activity| activity.others.as_deref())
                    .is_some_and(|others| DateTime::parse_from_rfc3339(others).is_ok_and(|others| others.with_timezone(&Utc) > set_at));
                (!answered).then_some((set_at, mark))
            });
            if let (Some((set_at, mark)), Some(waiting)) = (&turn_mark, waiting.as_mut()) {
                waiting.turn = Some(if mark.turn == "ours" { status::Turn::Ours } else { status::Turn::Theirs });
                waiting.hours = (now - *set_at).num_hours().max(0);
            }
            items.insert(
                row.id,
                PrItem {
                    id: row.id,
                    pr: row.pr.clone(),
                    title: row.title.clone(),
                    url: row.url.clone(),
                    author: row.author.clone(),
                    light,
                    merge_mode: row.merge_mode.clone(),
                    news: unseen.get(&row.id).copied().unwrap_or(0),
                    needs_you: needs.get(&row.pr.to_string()).copied().unwrap_or(0),
                    task: tasks.get(&row.pr.to_string()).copied().filter(|_| row.state == "OPEN"),
                    waiting,
                    blockers: match light {
                        Light::Merged | Light::Closed | Light::Unknown | Light::Ready | Light::Merging => Vec::new(),
                        _ => old
                            .clone()
                            .into_iter()
                            .chain(hold.map(|mark| format!("{}: {}", mark.name, mark.text)))
                            .chain(status::blockers(row, &names, by_comment))
                            .collect(),
                    },
                    head_sha: row.head_sha.clone(),
                    open_points: points.get(&row.id).copied().unwrap_or(0),
                    marks,
                    after,
                },
            );
        }
        Ok(Self { items, order: chain_depths(&rows, &edges), needs, old_minutes, work: store.work_rows(now)?, now })
    }

    #[cfg(test)]
    pub fn item(&self, id: i64) -> Option<&PrItem> {
        self.items.get(&id)
    }

    /// Every pull request on the board, in no particular order.
    pub fn items(&self) -> impl Iterator<Item = &PrItem> {
        self.items.values()
    }

    /// The rows of `tab`; groups named in `collapsed` show only their header.
    pub fn rows(&self, store: &Store, tab: Tab, collapsed: &HashSet<String>) -> Result<Vec<Row>> {
        match tab {
            Tab::Groups | Tab::Review => self.group_rows(store, tab, collapsed),
            Tab::Stale => {
                let mut stale: Vec<&PrItem> = self.items.values().filter(|item| item.is_stale()).collect();
                stale.sort_by_key(|item| (std::cmp::Reverse(item.waiting.map_or(0, |waiting| waiting.hours)), item.id));
                Ok(stale.into_iter().cloned().map(Row::Pr).collect())
            }
            Tab::Activity => Ok(store
                .events(false, 200)?
                .into_iter()
                .map(|event| Row::Event {
                    pr: event.pr,
                    kind: event.kind,
                    actor: event.actor,
                    summary: event.summary,
                    at: event.at,
                    seen: event.seen_by_user || event.own,
                })
                .collect()),
        }
    }

    fn group_rows(&self, store: &Store, tab: Tab, collapsed: &HashSet<String>) -> Result<Vec<Row>> {
        let mut sections: Vec<(String, String, Vec<i64>)> = Vec::new();
        for group in store.groups()? {
            if (group.kind == "review") == (tab == Tab::Review) {
                sections.push((group.name, group.kind, store.group_members(group.id)?));
            }
        }
        if tab == Tab::Groups {
            sections.push(("Ungrouped".to_string(), "mine".to_string(), store.ungrouped()?));
        }
        let marks = store.marks()?;
        // The summary is the details of its target, not a row of its own.
        let marks_of = |target: &str| -> Vec<Row> {
            let own = marks.get(target).cloned().unwrap_or_default().into_iter().filter(|mark| mark.name != SUMMARY);
            own.map(|mark| Row::Mark { target: target.to_string(), mark }).collect()
        };
        let mut rows: Vec<Row> = if tab == Tab::Groups { marks_of(DESK) } else { Vec::new() };
        let work_rows = |name: &str| -> Vec<Row> {
            if tab != Tab::Groups {
                return Vec::new();
            }
            let wanted = |row: &crate::work::WorkRow| row.group == name;
            self.work.iter().filter(|row| wanted(row)).cloned().map(|work| Row::Work { work, now: self.now }).collect()
        };
        let known: HashSet<String> = sections.iter().map(|(name, _, _)| name.clone()).collect();
        for (name, kind, ids) in sections {
            let mut members: Vec<&PrItem> = ids.iter().filter_map(|id| self.items.get(id)).collect();
            let work = work_rows(&name);
            if members.is_empty() && work.is_empty() {
                continue;
            }
            // Merge order first; members without an order keep the order they were added in.
            members.sort_by_key(|item| self.order.get(&item.id).copied().unwrap_or(0));
            let is_collapsed = collapsed.contains(&name);
            let group_marks: Vec<Row> = marks_of(&format!("group:{name}"));
            rows.push(Row::Group {
                light: members.iter().map(|item| item.light).max().unwrap_or(Light::Unknown),
                members: members.len(),
                news: members.iter().map(|item| item.news).sum(),
                needs_you: members.iter().map(|item| item.needs_you).sum::<usize>()
                    + self.needs.get(&format!("group:{name}")).copied().unwrap_or(0),
                stale: members.iter().filter(|item| item.is_stale()).count(),
                collapsed: is_collapsed,
                name,
                kind,
            });
            if !is_collapsed {
                rows.extend(group_marks);
                rows.extend(members.into_iter().cloned().map(Row::Pr));
                rows.extend(work);
            }
        }
        // Work that names no group on the board is in a section of its own.
        let loose: Vec<Row> = if tab == Tab::Groups {
            self.work
                .iter()
                .filter(|row| !known.contains(&row.group) || row.group.is_empty())
                .cloned()
                .map(|work| Row::Work { work, now: self.now })
                .collect()
        } else {
            Vec::new()
        };
        if !loose.is_empty() {
            let is_collapsed = collapsed.contains(AT_WORK);
            rows.push(Row::Group {
                name: AT_WORK.to_string(),
                kind: "work".to_string(),
                light: Light::Unknown,
                members: loose.len(),
                news: 0,
                needs_you: 0,
                stale: 0,
                collapsed: is_collapsed,
            });
            if !is_collapsed {
                rows.extend(loose);
            }
        }
        Ok(rows)
    }
}

/// The section of work that belongs to no group on the board.
pub const AT_WORK: &str = "At work";

/// Longest repository name shown in full on a row.
const SHORT_NAME: usize = 12;

/// `widgets#7`: the repository name without its owner; a long name becomes the initials of its words.
pub fn short(pr: &PrRef) -> String {
    let name = pr.name();
    if name.chars().count() <= SHORT_NAME {
        return format!("{name}#{}", pr.number);
    }
    let words: Vec<&str> = name.split(['-', '_', '.']).filter(|word| !word.is_empty()).collect();
    let brief: String = if words.len() > 1 {
        words.iter().filter_map(|word| word.chars().next()).flat_map(char::to_uppercase).collect()
    } else {
        name.chars().take(SHORT_NAME).collect()
    };
    format!("{brief}#{}", pr.number)
}

/// `01-02 03:04` in local time, from an RFC 3339 time; the text itself when it does not parse.
pub fn local_time(time: &str) -> String {
    DateTime::parse_from_rfc3339(time)
        .map_or_else(|_| time.to_string(), |time| time.with_timezone(&chrono::Local).format("%m-%d %H:%M").to_string())
}

fn keep(row: &PrRow, now: DateTime<Utc>) -> bool {
    if row.state == "OPEN" || row.polled_at.is_empty() {
        return true;
    }
    DateTime::parse_from_rfc3339(&row.updated_at)
        .map_or(true, |updated| now - updated.with_timezone(&Utc) < Duration::days(KEEP_FINISHED_DAYS))
}

/// For each pull request, how many others must merge before it along `merge_before` and `base_of` edges.
fn chain_depths(rows: &[PrRow], edges: &[EdgeRow]) -> HashMap<i64, usize> {
    let id_of: HashMap<&PrRef, i64> = rows.iter().map(|row| (&row.pr, row.id)).collect();
    let before: Vec<(i64, i64)> = edges
        .iter()
        .filter(|edge| edge.kind != "pinned_by")
        .filter_map(|edge| Some((*id_of.get(&edge.from)?, *id_of.get(&edge.to)?)))
        .collect();
    let mut depth: HashMap<i64, usize> = rows.iter().map(|row| (row.id, 0)).collect();
    // A chain is at most as long as the number of pull requests; a cycle stops there too.
    for _ in 0..rows.len() {
        let mut changed = false;
        for (from, to) in &before {
            let wanted = depth[from] + 1;
            if depth[to] < wanted && wanted <= rows.len() {
                depth.insert(*to, wanted);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    depth
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::github::tests::snapshot;
    use crate::poller::apply;

    pub fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2030-01-03T12:00:00Z").unwrap().with_timezone(&Utc)
    }

    /// A store with a chain of three pull requests in one group, one to review, and one ungrouped.
    pub fn sample_store() -> Store {
        let mut store = Store::in_memory().unwrap();
        store.set_meta("login", "dev").unwrap();
        let mut snapshots = Vec::new();
        for (number, author) in [(1, "dev"), (2, "dev"), (3, "dev"), (4, "colleague"), (5, "dev")] {
            let mut snapshot = snapshot("abc", "MERGEABLE", "SUCCESS");
            snapshot.pr.number = number;
            snapshot.author = author.to_string();
            snapshot.title = format!("Change {number}");
            snapshots.push(snapshot);
        }
        snapshots[0].review_decision = "APPROVED".to_string();
        snapshots[0].merge_state = "CLEAN".to_string();
        snapshots[0].unresolved_threads = 0;
        snapshots[2].ci_state = "FAILURE".to_string();
        apply(&mut store, &snapshots, "dev", "2030-01-02T03:00:00Z").unwrap();
        let ids: Vec<i64> = snapshots.iter().map(|snapshot| store.pr_id(&snapshot.pr).unwrap().unwrap()).collect();
        let chain = store.ensure_group("chain", "mine").unwrap();
        // Added out of merge order on purpose.
        for id in [ids[2], ids[0], ids[1]] {
            store.add_to_group(chain, id).unwrap();
        }
        store.add_edge(ids[0], ids[1], "merge_before", "").unwrap();
        store.add_edge(ids[1], ids[2], "base_of", "").unwrap();
        let review = store.ensure_group("To review", "review").unwrap();
        store.add_to_group(review, ids[3]).unwrap();
        store
    }

    fn numbers(rows: &[Row]) -> Vec<i64> {
        rows.iter().filter_map(|row| if let Row::Pr(item) = row { Some(item.pr.number) } else { None }).collect()
    }

    #[test]
    fn a_group_lists_its_members_in_merge_order_with_the_worst_light() {
        let store = sample_store();
        let board = Board::load(&store, now()).unwrap();
        let rows = board.rows(&store, Tab::Groups, &HashSet::new()).unwrap();
        assert_eq!(numbers(&rows), [1, 2, 3, 5]);
        let Row::Group { name, light, members, .. } = &rows[0] else { panic!("expected a group header") };
        assert_eq!((name.as_str(), *light, *members), ("chain", Light::Failing, 3));
        let Row::Pr(first) = &rows[1] else { panic!("expected a pull request") };
        assert_eq!(first.light, Light::Ready);
        let Row::Pr(second) = &rows[2] else { panic!("expected a pull request") };
        assert_eq!(second.after, [PrRef::parse("acme/widgets#1").unwrap()]);
        assert!(second.blockers.contains(&"after widgets#1".to_string()));
    }

    #[test]
    fn review_groups_have_their_own_tab_and_collapse_hides_members() {
        let store = sample_store();
        let board = Board::load(&store, now()).unwrap();
        assert_eq!(numbers(&board.rows(&store, Tab::Review, &HashSet::new()).unwrap()), [4]);
        let collapsed = HashSet::from(["chain".to_string()]);
        assert_eq!(numbers(&board.rows(&store, Tab::Groups, &collapsed).unwrap()), [5]);
    }

    #[test]
    fn stale_tab_lists_what_the_agent_said_waits_too_long() {
        let store = sample_store();
        let stale = |store: &Store| Board::load(store, now()).unwrap().rows(store, Tab::Stale, &HashSet::new()).unwrap();
        // The sample reviews of 2030-01-02 are unanswered, but nobody said whose move it is.
        assert!(stale(&store).is_empty());
        let mark = Mark {
            name: "waiting".into(),
            text: "our answer".into(),
            turn: "ours".into(),
            at: "2030-01-02T12:00:00Z".into(),
            ..Default::default()
        };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        let rows = stale(&store);
        let Row::Pr(item) = &rows[0] else { panic!("expected a pull request") };
        assert_eq!((rows.len(), item.waiting.unwrap().turn), (1, Some(status::Turn::Ours)));
    }

    #[test]
    fn long_merged_pull_requests_leave_the_board() {
        let mut store = sample_store();
        let mut merged = snapshot("abc", "MERGEABLE", "SUCCESS");
        merged.pr.number = 5;
        merged.author = "dev".to_string();
        merged.state = "MERGED".to_string();
        apply(&mut store, &[merged.clone()], "dev", "2030-01-02T04:00:00Z").unwrap();
        let board = Board::load(&store, now()).unwrap();
        assert_eq!(board.item(store.pr_id(&merged.pr).unwrap().unwrap()).unwrap().light, Light::Merged);
        let later = now() + Duration::days(KEEP_FINISHED_DAYS);
        assert!(Board::load(&store, later).unwrap().item(store.pr_id(&merged.pr).unwrap().unwrap()).is_none());
    }

    #[test]
    fn a_merged_pull_request_closes_its_tasks_and_shows_no_spinner() {
        let mut store = sample_store();
        store.register_session("dev-id", "developer", "/w", "", "t").unwrap();
        store.add_task("fix", "acme/widgets#1", crate::sessions::MONITOR, "dev-id", "Fix it.", "t").unwrap();
        let id = store.pr_id(&PrRef::parse("acme/widgets#1").unwrap()).unwrap().unwrap();
        let spinner = |store: &Store| Board::load(store, now()).unwrap().item(id).unwrap().task;
        assert!(spinner(&store).is_some());
        let mut merged = snapshot("abc", "MERGEABLE", "SUCCESS");
        merged.pr.number = 1;
        merged.author = "dev".to_string();
        merged.state = "MERGED".to_string();
        apply(&mut store, &[merged], "dev", "2030-01-02T04:00:00Z").unwrap();
        assert!(store.tasks(Some("acme/widgets#1"), false).unwrap().iter().all(|task| task.kind == "notice"));
        assert_eq!(spinner(&store), None);
        let told = store.take_messages("dev-id", "t").unwrap();
        assert!(told.iter().any(|message| message.from == "desk" && message.text.contains("merged; task 1 closed")), "{told:?}");
    }

    #[test]
    fn a_spinner_is_never_shown_on_a_pull_request_that_is_not_open() {
        let store = sample_store();
        store.register_session("dev-id", "developer", "/w", "", "t").unwrap();
        store.add_task("fix", "acme/widgets#2", crate::sessions::MONITOR, "dev-id", "Fix it.", "t").unwrap();
        // The task is still open, as when the merge was seen before this fix.
        store.conn.execute("UPDATE pr SET state = 'MERGED' WHERE number = 2", []).unwrap();
        let id = store.pr_id(&PrRef::parse("acme/widgets#2").unwrap()).unwrap().unwrap();
        assert_eq!(Board::load(&store, now()).unwrap().item(id).unwrap().task, None);
    }

    #[test]
    fn long_repository_names_are_shortened_to_initials() {
        assert_eq!(short(&PrRef::parse("acme/widgets#7").unwrap()), "widgets#7");
        assert_eq!(short(&PrRef::parse("acme/big-data_pipeline.tools#7").unwrap()), "BDPT#7");
        assert_eq!(short(&PrRef::parse("acme/supercalifragilistic#7").unwrap()), "supercalifra#7");
    }

    #[test]
    fn work_without_a_pull_request_is_a_row_under_its_group_or_in_a_section_of_its_own() {
        let store = sample_store();
        let at_work = |title: &str, group: &str| crate::work::Change {
            title: Some(title.into()),
            group: Some(group.into()),
            branch: Some(format!("feat/{title}")),
            ..Default::default()
        };
        store.set_work("s1", &at_work("controllers", "chain"), "2030-01-03T11:00:00Z").unwrap();
        store.set_work("s2", &at_work("jira answers", ""), "2030-01-03T11:00:00Z").unwrap();
        store.set_work("s3", &at_work("elsewhere", "no such group"), "2030-01-03T11:00:00Z").unwrap();
        let board = Board::load(&store, now()).unwrap();
        let rows = board.rows(&store, Tab::Groups, &HashSet::new()).unwrap();
        let names: Vec<String> = rows
            .iter()
            .map(|row| match row {
                Row::Group { name, .. } => format!("group {name}"),
                Row::Pr(item) => format!("pr {}", item.pr),
                Row::Work { work, .. } => format!("work {}", work.title),
                _ => String::new(),
            })
            .collect();
        let at = |what: &str| names.iter().position(|name| name == what).unwrap_or_else(|| panic!("{what} in {names:?}"));
        // Under its group, after the group's pull requests; the others in "At work".
        assert!(at("group chain") < at("work controllers") && at("work controllers") < at("group Ungrouped"), "{names:?}");
        assert!(
            at("group At work") < at("work jira answers") && at("work jira answers") < at("work elsewhere")
                || at("group At work") < at("work elsewhere"),
            "{names:?}"
        );
        // Folding the section hides them; the review tab has none.
        let folded: HashSet<String> = [AT_WORK.to_string()].into();
        assert!(!board
            .rows(&store, Tab::Groups, &folded)
            .unwrap()
            .iter()
            .any(|row| matches!(row, Row::Work { work, .. } if work.title == "jira answers")));
        assert!(!board.rows(&store, Tab::Review, &HashSet::new()).unwrap().iter().any(|row| matches!(row, Row::Work { .. })));
    }

    #[test]
    fn a_cycle_of_edges_does_not_hang() {
        let store = sample_store();
        let (a, c) = (
            store.pr_id(&PrRef::parse("acme/widgets#1").unwrap()).unwrap().unwrap(),
            store.pr_id(&PrRef::parse("acme/widgets#3").unwrap()).unwrap().unwrap(),
        );
        store.add_edge(c, a, "merge_before", "").unwrap();
        assert!(Board::load(&store, now()).is_ok());
    }
}
