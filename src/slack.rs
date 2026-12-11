//! Slack as the desk knows it. The desk never talks to Slack: the monitor reads and posts through
//! its own connector and records here what it found, so the board, the pull requests and later
//! sessions see it without reading Slack again.
//!
//! Reading is kept cheap. One search covers every watched channel and asks only for what is newer
//! than the newest message recorded; the monitor hands the search result over as it came and the
//! desk parses it; the interval between reads grows when the channels are quiet.

use anyhow::{Context, Result};
use chrono::{DateTime, Duration, Utc};
use rusqlite::{params, OptionalExtension};

use crate::config;
use crate::model::PrRef;
use crate::store::Store;

/// Characters of a Slack message the desk keeps; the link leads to the rest.
const KEPT_TEXT: usize = 500;
/// The channels count as active for this long after their last message.
const ACTIVE_HOURS: i64 = 2;
/// How far back the first read of Slack goes.
const FIRST_READ_HOURS: i64 = 2;

/// One Slack message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlackMsg {
    pub channel: String,
    /// Slack's timestamp, which is also the message id (`1765339200.123456`).
    pub ts: String,
    /// The timestamp of the thread's first message; empty for a message outside a thread.
    pub thread_ts: String,
    pub user: String,
    /// The user's Slack id.
    pub user_id: String,
    pub text: String,
    pub url: String,
}

/// The one search that reads every watched channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    /// Channel ids.
    pub channels: Vec<String>,
    /// Unix seconds: only messages from this time on are wanted.
    pub after: i64,
    /// The newest message already recorded; a search that returns only this one found nothing new.
    pub latest: String,
}

/// What recording a batch of messages did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    pub new: usize,
    /// New messages in threads linked to no pull request or group.
    pub unlinked: Vec<SlackMsg>,
}

/// A stored decision.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Decision {
    pub id: i64,
    /// The words of the decision, as they were said.
    pub text: String,
    pub by: String,
    /// Where it was said: a link.
    pub source: String,
    pub refs: Vec<String>,
    pub at: String,
}

fn seconds(ts: &str) -> f64 {
    ts.parse().unwrap_or(0.0)
}

/// A Slack timestamp as an RFC 3339 time.
fn time_of(ts: &str) -> String {
    DateTime::<Utc>::from_timestamp(seconds(ts) as i64, 0).unwrap_or_default().format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn cut(text: &str) -> String {
    match text.char_indices().nth(KEPT_TEXT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_string(),
    }
}

/// Every pull request link in `text`.
pub fn prs_in(text: &str) -> Vec<PrRef> {
    const HOST: &str = "https://github.com/";
    let mut found: Vec<PrRef> = Vec::new();
    for (start, _) in text.match_indices(HOST) {
        let mut parts = text[start + HOST.len()..].splitn(4, '/');
        let (Some(owner), Some(name), Some("pull"), Some(rest)) = (parts.next(), parts.next(), parts.next(), parts.next()) else { continue };
        let number: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let Ok(number) = number.parse() else { continue };
        let pr = PrRef { repo: format!("{owner}/{name}"), number };
        if !owner.is_empty() && !name.is_empty() && !found.contains(&pr) {
            found.push(pr);
        }
    }
    found
}

/// Slack's mention markup `<@U123|Name>` as `@Name`.
fn plain_mentions(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("<@") {
        let Some(end) = rest[start..].find('>').map(|end| end + start) else { break };
        let inside = &rest[start + 2..end];
        out.push_str(&rest[..start]);
        out.push('@');
        out.push_str(inside.split_once('|').map_or(inside, |(_, name)| name));
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

/// The text between `start` and `end` in `line`, when both are there.
fn between<'a>(line: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = line.find(start)? + start.len();
    let to = line[from..].find(end)? + from;
    Some(&line[from..to])
}

/// Reads the messages out of a Slack search result in the connector's detailed format.
///
/// Each result is a block of `Channel:`, `From:`, `Message_ts:`, `Permalink:` and `Text:` lines;
/// the text lines are quoted with `> `.
pub fn parse_results(results: &str) -> Result<Vec<SlackMsg>> {
    let mut messages = Vec::new();
    let mut current: Option<SlackMsg> = None;
    let mut in_text = false;
    for line in results.lines() {
        if line.starts_with("### Result") {
            messages.extend(current.take());
            current = Some(SlackMsg::default());
            in_text = false;
            continue;
        }
        let Some(message) = current.as_mut() else { continue };
        if in_text {
            if let Some(quoted) = line.strip_prefix('>') {
                if !message.text.is_empty() {
                    message.text.push('\n');
                }
                message.text.push_str(quoted.strip_prefix(' ').unwrap_or(quoted));
                continue;
            }
            in_text = false;
        }
        if let Some(rest) = line.strip_prefix("Channel:") {
            message.channel = between(rest, "(ID: ", ")").unwrap_or_default().to_string();
        } else if let Some(rest) = line.strip_prefix("From:") {
            // `Name <mail> (ID: U123)`: the name ends at the address or at the id.
            let name_end = rest.find(" <").or_else(|| rest.find(" (ID:")).unwrap_or(rest.len());
            message.user = rest[..name_end].trim().to_string();
            message.user_id = between(rest, "(ID: ", ")").unwrap_or_default().to_string();
        } else if let Some(rest) = line.strip_prefix("Message_ts:") {
            message.ts = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("Permalink:") {
            message.url = between(rest, "](", ")").unwrap_or_default().to_string();
            let thread = message.url.split(['?', '&']).find_map(|part| part.strip_prefix("thread_ts="));
            message.thread_ts = thread.unwrap_or_default().to_string();
        } else if line.starts_with("Text:") {
            in_text = true;
        }
    }
    messages.extend(current);
    for message in &mut messages {
        message.text = plain_mentions(&message.text);
    }
    for message in &messages {
        anyhow::ensure!(
            seconds(&message.ts) > 0.0 && !message.channel.is_empty(),
            "a result has no `Message_ts` or channel id: search with response_format `detailed` and pass the result text unchanged"
        );
    }
    Ok(messages)
}

impl Store {
    /// Starts reading a channel.
    pub fn watch_channel(&self, id: &str, name: &str) -> Result<()> {
        anyhow::ensure!(!id.is_empty(), "a channel needs its Slack id");
        self.conn.execute(
            "INSERT INTO slack_channel (id, name) VALUES (?1, ?2) \
             ON CONFLICT (id) DO UPDATE SET name = CASE WHEN ?2 = '' THEN name ELSE ?2 END",
            params![id, name],
        )?;
        Ok(())
    }

    fn channels(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare("SELECT id FROM slack_channel ORDER BY id")?;
        let rows = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// The search to make now, if one is due. After a recent message the channels are read every
    /// `active_minutes`, otherwise every `idle_minutes` (never, when that is zero); `force` asks regardless.
    pub fn slack_due(&self, now: DateTime<Utc>, slack: &config::Slack, force: bool) -> Result<Option<Due>> {
        let channels = self.channels()?;
        if channels.is_empty() {
            return Ok(None);
        }
        let time = |key: &str| -> Result<Option<DateTime<Utc>>> {
            Ok(self.meta(key)?.and_then(|text| DateTime::parse_from_rfc3339(&text).ok()).map(|time| time.with_timezone(&Utc)))
        };
        let active = time("slack_last_message_at")?.is_some_and(|at| now - at < Duration::hours(ACTIVE_HOURS));
        let minutes = if active { slack.active_minutes } else { slack.idle_minutes };
        let is_due = match time("slack_checked_at")? {
            None => true,
            Some(checked) => minutes > 0 && now - checked >= Duration::minutes(minutes),
        };
        if !force && !is_due {
            return Ok(None);
        }
        let latest = self.meta("slack_latest_ts")?.unwrap_or_default();
        let after = if latest.is_empty() { (now - Duration::hours(FIRST_READ_HOURS)).timestamp() } else { seconds(&latest) as i64 };
        Ok(Some(Due { channels, after, latest }))
    }

    /// The thread timestamps tied to a pull request or group, newest first.
    pub fn linked_threads(&self) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare(
            "SELECT DISTINCT t.thread_ts FROM slack_thread t JOIN slack_link l ON l.thread_id = t.id ORDER BY t.thread_ts DESC LIMIT 40",
        )?;
        let rows = statement.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn thread_id(&self, channel: &str, thread_ts: &str) -> Result<i64> {
        self.conn.execute("INSERT OR IGNORE INTO slack_thread (channel, thread_ts) VALUES (?1, ?2)", params![channel, thread_ts])?;
        Ok(self.conn.query_row("SELECT id FROM slack_thread WHERE channel = ?1 AND thread_ts = ?2", params![channel, thread_ts], |row| {
            row.get(0)
        })?)
    }

    fn thread_targets(&self, thread: i64) -> Result<Vec<String>> {
        let mut statement = self.conn.prepare("SELECT target FROM slack_link WHERE thread_id = ?1 ORDER BY target")?;
        let rows = statement.query_map(params![thread], |row| row.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Shows a stored message on the pull request `target` names, as an event the user has not seen.
    fn message_event(&self, target: &str, message: &SlackMsg) -> Result<()> {
        let Ok(pr) = PrRef::parse(target) else { return Ok(()) };
        let Some(pr_id) = self.pr_id(&pr)? else { return Ok(()) };
        // The monitor recorded the message itself, so it is not delivered back to it as a change.
        self.conn.execute(
            "INSERT OR IGNORE INTO pr_event (pr_id, kind, actor, summary, url, external_id, at, own, seen_by_user, seen_by_monitor) \
             VALUES (?1, 'slack', ?2, ?3, ?4, ?5, ?6, 0, 0, 1)",
            params![pr_id, message.user, message.text, message.url, message.ts, time_of(&message.ts)],
        )?;
        Ok(())
    }

    /// Stores the messages of one search and marks Slack as read now.
    ///
    /// A thread that names a watched pull request by its link is linked to it, and a person seen
    /// with a Slack id is remembered.
    ///
    /// `seen_until` is the newest message the monitor read, recorded or not: the next read starts there.
    pub fn record_slack(&self, messages: &[SlackMsg], seen_until: &str, now: &str) -> Result<Recorded> {
        let mut recorded = Recorded::default();
        let before = self.meta("slack_latest_ts")?.unwrap_or_default();
        let mut latest = if seconds(seen_until) > seconds(&before) { seen_until.to_string() } else { before.clone() };
        for message in messages {
            let thread_ts = if message.thread_ts.is_empty() { &message.ts } else { &message.thread_ts };
            let thread = self.thread_id(&message.channel, thread_ts)?;
            let kept = SlackMsg { text: cut(&message.text), thread_ts: thread_ts.clone(), ..message.clone() };
            let inserted = self.conn.execute(
                "INSERT OR IGNORE INTO slack_msg (thread_id, ts, user, text, url) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![thread, kept.ts, kept.user, kept.text, kept.url],
            )?;
            if seconds(&message.ts) > seconds(&latest) {
                latest = message.ts.clone();
            }
            for pr in prs_in(&message.text) {
                if self.pr_id(&pr)?.is_some() {
                    self.link(thread, &pr.to_string())?;
                }
            }
            if inserted == 0 {
                continue;
            }
            recorded.new += 1;
            if !kept.user.is_empty() && !kept.user_id.is_empty() {
                self.set_person(&kept.user, "", &kept.user_id)?;
            }
            let targets = self.thread_targets(thread)?;
            for target in &targets {
                self.message_event(target, &kept)?;
            }
            if targets.is_empty() {
                recorded.unlinked.push(kept);
            }
        }
        self.set_meta("slack_checked_at", now)?;
        if seconds(&latest) > seconds(&before) {
            self.set_meta("slack_latest_ts", &latest)?;
            self.set_meta("slack_last_message_at", &time_of(&latest))?;
        }
        Ok(recorded)
    }

    /// Links a thread row to a target and shows the thread's stored messages on it.
    fn link(&self, thread: i64, target: &str) -> Result<()> {
        if self.conn.execute("INSERT OR IGNORE INTO slack_link (thread_id, target) VALUES (?1, ?2)", params![thread, target])? == 0 {
            return Ok(());
        }
        let mut statement = self.conn.prepare("SELECT ts, user, text, url FROM slack_msg WHERE thread_id = ?1 ORDER BY ts")?;
        let stored = statement
            .query_map(params![thread], |row| {
                Ok(SlackMsg { ts: row.get(0)?, user: row.get(1)?, text: row.get(2)?, url: row.get(3)?, ..SlackMsg::default() })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for message in stored {
            self.message_event(target, &message)?;
        }
        Ok(())
    }

    /// Ties a Slack thread to pull requests (`owner/name#number`) or groups (`group:<name>`).
    pub fn link_thread(&self, channel: &str, thread_ts: &str, url: &str, title: &str, targets: &[String]) -> Result<()> {
        anyhow::ensure!(!targets.is_empty(), "say what the thread is about");
        for target in targets {
            match target.strip_prefix("group:") {
                Some(group) => {
                    self.group_by_name(group)?.with_context(|| format!("there is no group `{group}`"))?;
                }
                None => {
                    self.require_pr_id(&PrRef::parse(target)?)?;
                }
            }
        }
        self.watch_channel(channel, "")?;
        let thread = self.thread_id(channel, thread_ts)?;
        self.conn.execute(
            "UPDATE slack_thread SET url = CASE WHEN ?2 = '' THEN url ELSE ?2 END, title = CASE WHEN ?3 = '' THEN title ELSE ?3 END WHERE id = ?1",
            params![thread, url, title],
        )?;
        for target in targets {
            self.link(thread, target)?;
        }
        Ok(())
    }

    /// The threads tied to a target, as (link, title, channel, thread timestamp).
    pub fn threads_of(&self, target: &str) -> Result<Vec<(String, String, String, String)>> {
        let mut statement = self.conn.prepare(
            "SELECT t.url, t.title, t.channel, t.thread_ts FROM slack_thread t JOIN slack_link l ON l.thread_id = t.id \
             WHERE l.target = ?1 ORDER BY t.thread_ts",
        )?;
        let rows = statement
            .query_map(params![target], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Keeps a decision with the words it was made in.
    pub fn add_decision(&self, text: &str, by: &str, source: &str, refs: &[String], now: &str) -> Result<i64> {
        anyhow::ensure!(!text.trim().is_empty() && !by.trim().is_empty(), "a decision needs its words and who made it");
        self.conn.execute(
            "INSERT INTO decision (text, by, source, refs, at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![text, by, source, serde_json::to_string(refs)?, now],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Decisions, newest first; with a target, only those about it.
    pub fn decisions(&self, target: Option<&str>) -> Result<Vec<Decision>> {
        let mut statement = self.conn.prepare("SELECT id, text, by, source, refs, at FROM decision WHERE done = 0 ORDER BY at DESC, id DESC")?;
        let rows = statement
            .query_map([], |row| {
                Ok(Decision {
                    id: row.get(0)?,
                    text: row.get(1)?,
                    by: row.get(2)?,
                    source: row.get(3)?,
                    refs: serde_json::from_str(&row.get::<_, String>(4)?).unwrap_or_default(),
                    at: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows.into_iter().filter(|decision| target.is_none_or(|target| decision.refs.iter().any(|reference| reference == target))).collect())
    }

    /// Records how a person is called on GitHub and on Slack; an empty value keeps what is stored.
    pub fn set_person(&self, name: &str, github: &str, slack: &str) -> Result<()> {
        anyhow::ensure!(!name.trim().is_empty(), "a person needs a name");
        self.conn.execute(
            "INSERT INTO person (name, github, slack) VALUES (?1, ?2, ?3) ON CONFLICT (name) DO UPDATE SET \
             github = CASE WHEN ?2 = '' THEN github ELSE ?2 END, slack = CASE WHEN ?3 = '' THEN slack ELSE ?3 END",
            params![name, github, slack],
        )?;
        Ok(())
    }

    /// Marks a decision as used up or no longer valid, so it is not shown as standing.
    pub fn close_decision(&self, id: i64) -> Result<()> {
        let changed = self.conn.execute("UPDATE decision SET done = 1 WHERE id = ?1", params![id])?;
        anyhow::ensure!(changed == 1, "there is no decision {id}");
        Ok(())
    }

    /// Records what to remember about a person: what they review, when not to ping them.
    pub fn set_person_note(&self, name: &str, note: &str) -> Result<()> {
        let changed = self.conn.execute("UPDATE person SET note = ?2 WHERE name = ?1", params![name, note])?;
        anyhow::ensure!(changed == 1, "nobody is called `{name}`");
        Ok(())
    }

    /// The notes about people, by name.
    pub fn person_notes(&self) -> Result<std::collections::HashMap<String, String>> {
        let mut statement = self.conn.prepare("SELECT name, note FROM person WHERE note != ''")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    }

    /// Everybody known, as (name, GitHub login, Slack id).
    pub fn people(&self) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.conn.prepare("SELECT name, github, slack FROM person ORDER BY name")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// When `person` was last pinged about `pr`.
    pub fn last_ping(&self, pr: &str, person: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT at FROM ping WHERE pr = ?1 AND person = ?2 ORDER BY at DESC LIMIT 1", params![pr, person], |row| row.get(0))
            .optional()?)
    }

    /// Records a ping. Without `force`, a ping inside the cooldown is refused with the time of the last one.
    pub fn record_ping(&self, pr: &str, person: &str, place: &str, cooldown_hours: i64, force: bool, now: DateTime<Utc>) -> Result<()> {
        if let Some(last) = self.last_ping(pr, person)?.filter(|_| !force) {
            let at = DateTime::parse_from_rfc3339(&last).map(|at| at.with_timezone(&Utc)).unwrap_or(now);
            anyhow::ensure!(
                now - at >= Duration::hours(cooldown_hours),
                "{person} was pinged about {pr} at {last}, less than {cooldown_hours} h ago. Do not ping again unless the user says so (then pass force)."
            );
        }
        self.conn.execute(
            "INSERT INTO ping (pr, person, place, at) VALUES (?1, ?2, ?3, ?4)",
            params![pr, person, place, now.format("%Y-%m-%dT%H:%M:%SZ").to_string()],
        )?;
        Ok(())
    }

    /// The last ping of each person about a pull request, as (person, place, time).
    pub fn pings(&self, pr: &str) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.conn.prepare("SELECT person, place, MAX(at) FROM ping WHERE pr = ?1 GROUP BY person ORDER BY person")?;
        let rows = statement.query_map(params![pr], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn message(ts: &str, thread_ts: &str, text: &str) -> SlackMsg {
        SlackMsg {
            channel: "C1".to_string(),
            ts: ts.to_string(),
            thread_ts: thread_ts.to_string(),
            user: "reviewer".to_string(),
            user_id: "U1".to_string(),
            text: text.to_string(),
            url: format!("https://slack.example/p{ts}"),
        }
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text).unwrap().with_timezone(&Utc)
    }

    /// Two results in the connector's detailed format: a reply in a thread, and a message of several lines.
    const RESULTS: &str = "# Search Results for: \n\n## Messages (2 results)\n### Result 1 of 2\n\
Channel: #team (ID: C1)\nFrom: reviewer <reviewer@example.com> (ID: U1) \nTime: 2030-01-02 12:00:00 JST\n\
Message_ts: 1893553260.000200\n\
Permalink: [link](https://slack.example/archives/C1/p1893553260000200?thread_ts=1893553200.000100&cid=C1)\n\
Text: \n> Looks fine, merge after the release.\n\n---\n\n### Result 2 of 2\n\
Channel: #other (ID: C2)\nFrom: Bo (ID: U2) \nTime: 2030-01-02 12:01:00 JST\nMessage_ts: 1893553300.000300\n\
Permalink: [link](https://slack.example/archives/C2/p1893553300000300)\nText: \n> first line\n> second line <@U1|reviewer> and <@U7>\n\n---\n\n";

    #[test]
    fn a_search_result_is_parsed_into_messages() {
        let parsed = parse_results(RESULTS).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(
            parsed[0],
            SlackMsg {
                channel: "C1".to_string(),
                ts: "1893553260.000200".to_string(),
                thread_ts: "1893553200.000100".to_string(),
                user: "reviewer".to_string(),
                user_id: "U1".to_string(),
                text: "Looks fine, merge after the release.".to_string(),
                url: "https://slack.example/archives/C1/p1893553260000200?thread_ts=1893553200.000100&cid=C1".to_string(),
            }
        );
        assert_eq!((parsed[1].channel.as_str(), parsed[1].user.as_str(), parsed[1].thread_ts.as_str()), ("C2", "Bo", ""));
        assert_eq!(parsed[1].text, "first line\nsecond line @reviewer and @U7");
        assert!(parse_results("# Search Results for: \n\n## Messages (0 results)\n").unwrap().is_empty());
        // The concise format has no message ids: it is refused, not stored as nothing.
        let concise = "### Result 1 of 1\n1. #team - reviewer (ID: U1): hello 2030-01-02 12:00:00 JST\n";
        assert!(parse_results(concise).unwrap_err().to_string().contains("detailed"));
    }

    #[test]
    fn pull_request_links_are_found_also_in_slack_markup() {
        let found = prs_in("see <https://github.com/acme/widgets/pull/1|the fix> and https://github.com/acme/gears/pull/22/files, again https://github.com/acme/widgets/pull/1");
        assert_eq!(found.iter().map(ToString::to_string).collect::<Vec<_>>(), ["acme/widgets#1", "acme/gears#22"]);
    }

    #[test]
    fn a_thread_that_names_a_pull_request_shows_its_messages_there() {
        let store = sample_store();
        let pr = PrRef::parse("acme/widgets#1").unwrap();
        let id = store.pr_id(&pr).unwrap().unwrap();
        let before = store.pr_events(id, 50).unwrap().len();
        let recorded = store
            .record_slack(
                &[
                    message("1893553200.000100", "", "Please review https://github.com/acme/widgets/pull/1"),
                    message("1893553260.000200", "1893553200.000100", "Looks fine, merge after the release."),
                    message("1893553300.000300", "", "Lunch?"),
                ],
                "",
                "2030-01-02T07:00:00Z",
            )
            .unwrap();
        assert_eq!(recorded.new, 3);
        assert_eq!(recorded.unlinked.iter().map(|message| message.text.as_str()).collect::<Vec<_>>(), ["Lunch?"]);
        let events = store.pr_events(id, 50).unwrap();
        assert_eq!(events.len(), before + 2);
        assert!(events.iter().any(|event| event.kind == "slack" && event.summary == "Looks fine, merge after the release."));
        assert_eq!(store.unseen_counts().unwrap()[&id], 2);
        // The monitor recorded them itself: they are not handed back to it as changes.
        assert!(!store.monitor_has_news().unwrap());
        assert_eq!(store.threads_of("acme/widgets#1").unwrap()[0].3, "1893553200.000100");
        assert_eq!(store.people().unwrap(), [("reviewer".to_string(), String::new(), "U1".to_string())]);
        // Reading the same messages again adds nothing.
        let again = store.record_slack(&[message("1893553260.000200", "1893553200.000100", "Looks fine, merge after the release.")], "", "t").unwrap();
        assert_eq!(again.new, 0);
        assert_eq!(store.pr_events(id, 50).unwrap().len(), before + 2);
    }

    #[test]
    fn linking_a_thread_later_brings_its_stored_messages() {
        let store = sample_store();
        store.record_slack(&[message("1893553300.000300", "", "Can this wait for the pin?")], "", "2030-01-02T07:00:00Z").unwrap();
        store.link_thread("C1", "1893553300.000300", "https://slack.example/t", "pin question", &["acme/widgets#2".to_string(), "group:chain".to_string()]).unwrap();
        let id = store.pr_id(&PrRef::parse("acme/widgets#2").unwrap()).unwrap().unwrap();
        assert!(store.pr_events(id, 50).unwrap().iter().any(|event| event.summary == "Can this wait for the pin?"));
        assert_eq!(store.threads_of("group:chain").unwrap()[0].1, "pin question");
        assert!(store.link_thread("C1", "1", "", "", &["group:none".to_string()]).is_err());
        assert!(store.link_thread("C1", "1", "", "", &["acme/widgets#99".to_string()]).is_err());
    }

    #[test]
    fn slack_is_read_often_after_a_message_and_rarely_when_quiet() {
        let store = sample_store();
        let slack = config::Slack { active_minutes: 10, idle_minutes: 60, ping_cooldown_hours: 24 };
        // No channel is watched: nothing to read.
        assert!(store.slack_due(at("2030-01-02T07:00:00Z"), &slack, true).unwrap().is_none());
        store.watch_channel("C1", "team").unwrap();
        store.watch_channel("C2", "").unwrap();
        // Never read: due, starting two hours back, one search for both channels.
        let due = store.slack_due(at("2030-01-02T07:00:00Z"), &slack, false).unwrap().unwrap();
        assert_eq!(due, Due { channels: vec!["C1".to_string(), "C2".to_string()], after: at("2030-01-02T05:00:00Z").timestamp(), latest: String::new() });
        // Messages that concern nothing are read but not recorded: the next read still starts after them.
        store.record_slack(&[], "1893567000.000100", "2030-01-02T06:50:00Z").unwrap();
        assert_eq!(store.slack_due(at("2030-01-02T07:00:00Z"), &slack, false).unwrap().unwrap().after, 1893567000);
        store.record_slack(&[message("1893567600.000100", "", "hello")], "", "2030-01-02T07:00:00Z").unwrap();
        // The message is from 07:00, so Slack is active: not due after 5 minutes, due after 10.
        assert!(store.slack_due(at("2030-01-02T07:05:00Z"), &slack, false).unwrap().is_none());
        let due = store.slack_due(at("2030-01-02T07:10:00Z"), &slack, false).unwrap().unwrap();
        assert_eq!((due.after, due.latest.as_str()), (1893567600, "1893567600.000100"));
        // Read again with nothing new: three hours later Slack is quiet and waits the long interval.
        store.record_slack(&[], "", "2030-01-02T10:00:00Z").unwrap();
        assert!(store.slack_due(at("2030-01-02T10:30:00Z"), &slack, false).unwrap().is_none());
        assert!(store.slack_due(at("2030-01-02T11:00:00Z"), &slack, false).unwrap().is_some());
        let never = config::Slack { idle_minutes: 0, ..slack };
        assert!(store.slack_due(at("2030-01-03T11:00:00Z"), &never, false).unwrap().is_none());
        assert!(store.slack_due(at("2030-01-03T11:00:00Z"), &never, true).unwrap().is_some());
    }

    #[test]
    fn decisions_keep_their_words_and_a_second_ping_is_refused() {
        let store = sample_store();
        store.add_decision("merge #1 before the release, #2 after", "lead", "https://slack.example/t", &["acme/widgets#1".to_string(), "group:chain".to_string()], "t1").unwrap();
        assert_eq!(store.decisions(Some("group:chain")).unwrap()[0].text, "merge #1 before the release, #2 after");
        assert!(store.decisions(Some("acme/widgets#3")).unwrap().is_empty());
        assert_eq!(store.decisions(None).unwrap().len(), 1);
        store.set_person("reviewer", "reviewer", "").unwrap();
        store.set_person("reviewer", "", "U123").unwrap();
        assert_eq!(store.people().unwrap(), [("reviewer".to_string(), "reviewer".to_string(), "U123".to_string())]);
        store.record_ping("acme/widgets#1", "reviewer", "thread", 24, false, at("2030-01-02T07:00:00Z")).unwrap();
        let refused = store.record_ping("acme/widgets#1", "reviewer", "thread", 24, false, at("2030-01-02T20:00:00Z"));
        assert!(refused.unwrap_err().to_string().contains("less than 24 h ago"));
        store.record_ping("acme/widgets#1", "reviewer", "thread", 24, true, at("2030-01-02T20:00:00Z")).unwrap();
        store.record_ping("acme/widgets#1", "reviewer", "thread", 24, false, at("2030-01-03T21:00:00Z")).unwrap();
        assert_eq!(store.pings("acme/widgets#1").unwrap()[0].2, "2030-01-03T21:00:00Z");
    }
}
