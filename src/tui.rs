//! The desk on screen: tabs of pull requests on the left, details of the selection on the right.

use std::cell::Cell;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use ratatui::crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use tui_term::widget::{Cursor, PseudoTerminal};

use crate::chat::Chat;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Tabs, Wrap};
use ratatui::Frame;

use crate::marks::{Mark, SUMMARY};
use crate::poller::now;
use crate::sessions::TaskMark;
use crate::status::{Light, Turn, Waiting};
use crate::store::{ItemRow, Store, MERGE_MODES};
use crate::view::{local_time, short, Board, PrItem, Row, Tab};

const ORANGE: Color = Color::Rgb(255, 140, 0);
const PURPLE: Color = Color::Rgb(163, 113, 247);
/// How often the screen re-reads the store.
const REFRESH: Duration = Duration::from_secs(2);
/// How long a pull request stays selected before its news counts as seen.
const SEEN_AFTER: Duration = Duration::from_secs(2);

/// The symbol and colour of a light.
pub fn light_span(light: Light) -> Span<'static> {
    let (symbol, style) = match light {
        Light::Merged => ("●", Style::new().fg(PURPLE)),
        Light::Closed => ("✖", Style::new().fg(Color::Red).add_modifier(Modifier::DIM)),
        Light::Unknown => ("?", Style::new().fg(Color::DarkGray)),
        Light::Draft => ("○", Style::new().fg(Color::Gray)),
        Light::Healthy => ("●", Style::new().fg(Color::Green)),
        Light::Ready => ("✔", Style::new().fg(Color::LightGreen).add_modifier(Modifier::BOLD)),
        Light::Merging => ("◐", Style::new().fg(PURPLE).add_modifier(Modifier::BOLD)),
        Light::Pending => ("●", Style::new().fg(Color::Yellow)),
        Light::Failing => ("●", Style::new().fg(Color::Red)),
    };
    Span::styled(symbol, style)
}

fn waiting_span(waiting: Waiting) -> Span<'static> {
    let arrow = match waiting.turn {
        Some(Turn::Ours) => "←",
        Some(Turn::Theirs) => "→",
        None => "",
    };
    let style = match (waiting.is_stale(), waiting.turn) {
        (true, Some(Turn::Ours)) => Style::new().fg(Color::Red),
        (true, Some(Turn::Theirs)) => Style::new().fg(Color::Yellow),
        _ => Style::new().fg(Color::DarkGray),
    };
    Span::styled(format!(" ◷{arrow}{}", waiting.age()), style)
}

fn mode_span(mode: &str) -> Span<'static> {
    let (letter, color) = match mode {
        "auto" => ("A", Color::LightGreen),
        "manual" => ("M", Color::DarkGray),
        _ => ("?", Color::Cyan),
    };
    Span::styled(letter, Style::new().fg(color))
}

fn news_span(news: i64) -> Span<'static> {
    if news > 0 {
        Span::styled(format!(" •{news}"), Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD))
    } else {
        Span::raw("")
    }
}

/// The orange mark of something waiting for the user.
fn needs_span(count: usize) -> Span<'static> {
    if count > 0 {
        Span::styled(format!(" ◆{count}"), Style::new().fg(ORANGE).add_modifier(Modifier::BOLD))
    } else {
        Span::raw("")
    }
}

/// The frames of the symbol of a pull request a session is working on.
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

fn pr_line(item: &PrItem) -> Line<'static> {
    // Whose move it is comes first; the light after it is GitHub's state, which says nothing about that.
    // An open inbox item is the user's move; otherwise a task with a session spins (yellow until the
    // session has read it, cyan while it works on it); otherwise the agent's turn mark decides.
    let frame = SPINNER[(Utc::now().timestamp_millis() / 100) as usize % SPINNER.len()];
    let turn = match item.task {
        _ if item.needs_you > 0 => Span::styled("▶ ", Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)),
        Some(TaskMark::Sent) => Span::styled(format!("{frame} "), Style::new().fg(Color::Yellow)),
        Some(TaskMark::InWork) => Span::styled(format!("{frame} "), Style::new().fg(Color::Cyan)),
        // Parked on purpose: a pause, not a spinner.
        Some(TaskMark::Parked) => Span::styled("⏸ ", Style::new().fg(Color::DarkGray)),
        None if item.is_yours() => Span::styled("▶ ", Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)),
        None if item.is_theirs() => Span::styled("· ", Style::new().fg(Color::DarkGray)),
        None => Span::raw("  "),
    };
    let mut spans = vec![turn, light_span(item.light), Span::raw(" "), mode_span(&item.merge_mode), Span::raw(" ")];
    spans.push(Span::styled(format!("{:<14}", short(&item.pr)), Style::new().add_modifier(Modifier::BOLD)));
    spans.push(needs_span(item.needs_you));
    if item.open_points > 0 {
        // Review points raised and not settled yet.
        spans.push(Span::styled(format!(" ▲{}", item.open_points), Style::new().fg(Color::Yellow)));
    }
    spans.push(news_span(item.news));
    if let Some(waiting) = item.waiting.filter(|waiting| waiting.is_stale() && item.light != Light::Ready) {
        spans.push(waiting_span(waiting));
    }
    // The agent's own marks, as coloured tags; one made for an older commit is dimmed.
    for mark in item.marks.iter().filter(|mark| mark.name != SUMMARY) {
        let style = Style::new().fg(mark_colour(mark));
        spans.push(Span::styled(
            format!(" [{}]", mark.name),
            if mark.outdated(&item.head_sha) { style.add_modifier(Modifier::DIM) } else { style },
        ));
    }
    let title = format!("  {}", item.title);
    spans.push(if item.is_theirs() { Span::styled(title, Style::new().fg(Color::DarkGray)) } else { Span::raw(title) });
    Line::from(spans)
}

fn mark_colour(mark: &crate::marks::Mark) -> Color {
    match mark.colour.as_str() {
        "red" => Color::Red,
        "orange" => ORANGE,
        "yellow" => Color::Yellow,
        "green" => Color::Green,
        "blue" => Color::Blue,
        "purple" => PURPLE,
        _ => Color::Gray,
    }
}

fn row_line(row: &Row) -> Line<'static> {
    match row {
        Row::Group { name, light, members, news, needs_you, stale, collapsed, .. } => {
            let mut spans = vec![
                Span::raw(if *collapsed { "▸ " } else { "▾ " }),
                light_span(*light),
                Span::styled(format!(" {name}"), Style::new().add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {members}"), Style::new().fg(Color::DarkGray)),
                needs_span(*needs_you),
                news_span(*news),
            ];
            if *stale > 0 {
                spans.push(Span::styled(format!(" ◷{stale}"), Style::new().fg(Color::Yellow)));
            }
            Line::from(spans)
        }
        Row::Pr(item) => pr_line(item),
        Row::Work { work, now } => {
            let dim = Style::new().fg(Color::DarkGray);
            let mut spans = vec![
                Span::styled("  ⚙ ", Style::new().fg(Color::Cyan)),
                Span::styled(work.title.clone(), Style::new().add_modifier(Modifier::BOLD)),
            ];
            if !work.branch.is_empty() {
                spans.push(Span::styled(format!(" · {}", work.branch), dim));
            }
            for job in &work.jobs {
                let state = if job.state.is_empty() { String::new() } else { format!(" {}", job.state) };
                spans.push(Span::styled(format!(" · job {}{state}", job.id), Style::new().fg(Color::Yellow)));
            }
            spans.push(Span::styled(format!(" · {}", crate::work::age(&work.updated_at, *now)), dim));
            Line::from(spans)
        }
        Row::Mark { mark, .. } => Line::from(vec![
            Span::styled(format!("  [{}] ", mark.name), Style::new().fg(mark_colour(mark)).add_modifier(Modifier::BOLD)),
            Span::raw(mark.text.lines().next().unwrap_or_default().to_string()),
        ]),
        Row::Event { pr, kind, actor, summary, at, seen } => {
            let mark = if *seen { Span::raw("  ") } else { Span::styled("• ", Style::new().fg(Color::Blue)) };
            let time = local_time(at);
            Line::from(vec![
                mark,
                Span::styled(format!("{time} "), Style::new().fg(Color::DarkGray)),
                Span::styled(format!("{:<14} ", short(pr)), Style::new().add_modifier(Modifier::BOLD)),
                Span::styled(format!("{kind} "), Style::new().fg(event_color(kind))),
                Span::raw(format!("{actor} {summary}")),
            ])
        }
    }
}

fn event_color(kind: &str) -> Color {
    match kind {
        "merged" => PURPLE,
        "ci_failed" | "conflict" | "closed" => Color::Red,
        "ci_passed" | "conflict_resolved" | "ready_for_review" => Color::Green,
        "new_head" | "behind" => Color::Yellow,
        _ => Color::Cyan,
    }
}

/// Which pane the keys go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    Board,
    Inbox,
    /// The monitor, when the desk runs it.
    Chat,
}

/// Which part of the desk has the keys inside the board or the inbox: Tab and Shift+Tab go round them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    /// The list of rows (or, in the inbox, of items): up and down move the selection.
    List,
    /// The details: up and down scroll a line, PgUp and PgDn a page.
    Details,
    /// The conversation about the selection: the same, upwards is older.
    Conversation,
    /// The typing box.
    Input,
}

/// Where each part was drawn last, so the mouse can tell what it points at.
#[derive(Debug, Clone, Copy, Default)]
pub struct Areas {
    pub board: Rect,
    pub inbox: Rect,
    pub details: Rect,
    pub conversation: Rect,
    pub chat: Rect,
    /// The first row of the board list and of the inbox list that is shown.
    pub board_offset: usize,
    pub inbox_offset: usize,
    /// How far the details and the conversation can be scrolled at most.
    pub details_max: usize,
    pub conversation_max: usize,
}

fn inside(area: Rect, column: u16, row: u16) -> bool {
    area.width > 0 && column >= area.x && column < area.x + area.width && row >= area.y && row < area.y + area.height
}

/// What the user is looking at.
pub struct App {
    pub section: Section,
    pub areas: Cell<Areas>,
    pub tab: Tab,
    pub pane: Pane,
    pub selected: usize,
    pub collapsed: HashSet<String>,
    pub rows: Vec<Row>,
    /// Inbox items still open, then the answered ones the monitor has not closed.
    pub items: Vec<ItemRow>,
    /// Ids of open items the user has since written about on the desk: they may be out of date.
    pub overtaken: HashSet<i64>,
    pub item_selected: usize,
    /// Lines the text of the selected inbox item is scrolled down from its first line.
    pub item_scroll: usize,
    /// The row the user is on, by identity, per tab: a refresh or a change of rows keeps it there.
    anchors: Vec<String>,
    /// The inbox item the user is on, by id.
    item_anchor: Option<i64>,
    /// The answer being typed, while the user types one.
    pub input: Option<String>,
    /// Lines of the details pane for the selection.
    pub details: Vec<Line<'static>>,
    /// The conversation with the agent about the selected pull request or group.
    pub conversation: Vec<Line<'static>>,
    /// The last error of a key or a read, shown in the footer until a read succeeds.
    pub error: String,
    pub last_poll: String,
    /// "resting until Mon 08:57" while the monitor rests.
    pub rest: Option<String>,
    schedule: crate::config::Schedule,
    /// What the board last told the store is selected.
    focus: String,
    /// When the selection last changed.
    focus_since: Instant,
    /// Lines the conversation is scrolled up from its newest line.
    pub conversation_scroll: usize,
    /// The monitor, when the desk runs it in its own window.
    pub chat: Option<Chat>,
    chat_ended: bool,
}

impl App {
    pub fn new() -> Self {
        Self {
            tab: Tab::Groups,
            section: Section::List,
            areas: Cell::new(Areas::default()),
            pane: Pane::Board,
            selected: 0,
            collapsed: HashSet::new(),
            rows: Vec::new(),
            items: Vec::new(),
            overtaken: HashSet::new(),
            item_selected: 0,
            item_scroll: 0,
            anchors: vec![String::new(); Tab::ALL.len()],
            item_anchor: None,
            input: None,
            details: Vec::new(),
            conversation: Vec::new(),
            error: String::new(),
            last_poll: String::new(),
            rest: None,
            schedule: crate::rest::current_schedule(),
            focus: String::new(),
            focus_since: Instant::now(),
            conversation_scroll: 0,
            chat: None,
            chat_ended: false,
        }
    }

    /// Reads the store again and keeps the selections on valid rows.
    pub fn refresh(&mut self, store: &Store) -> Result<()> {
        // The walkthrough asks the desk to select a row: the board's first tab holds it.
        if let Some(target) = store.meta(crate::tour::SELECT_KEY)?.filter(|target| !target.is_empty()) {
            self.tab = Tab::ALL[0];
            self.pane = Pane::Board;
            self.anchors[0] = target;
            store.set_meta(crate::tour::SELECT_KEY, "")?;
        }
        let board = Board::load(store, Utc::now())?;
        self.rows = board.rows(store, self.tab, &self.collapsed)?;
        // The selection stays on the same pull request, group or mark; only when it is gone does the
        // nearest row take over.
        let tab = self.tab_index();
        if let Some(found) = self.rows.iter().position(|row| !self.anchors[tab].is_empty() && row_key(row) == self.anchors[tab]) {
            self.selected = found;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.anchors[tab] = self.rows.get(self.selected).map(row_key).unwrap_or_default();
        self.items = store.items(Some("open"))?;
        self.overtaken = store.items_overtaken_by_desk_lines()?.into_iter().map(|(id, _, _)| id).collect();
        self.items.extend(store.items(Some("answered"))?);
        if let Some(found) = self.items.iter().position(|item| Some(item.id) == self.item_anchor) {
            self.item_selected = found;
        }
        self.item_selected = self.item_selected.min(self.items.len().saturating_sub(1));
        self.item_anchor = self.items.get(self.item_selected).map(|item| item.id);
        if self.items.is_empty() && self.pane == Pane::Inbox {
            self.pane = Pane::Board;
        }
        self.details = match (self.pane, self.rows.get(self.selected), self.items.get(self.item_selected)) {
            (Pane::Inbox, _, Some(item)) => item_details(item, self.overtaken.contains(&item.id)),
            (Pane::Board | Pane::Chat, Some(Row::Pr(item)), _) => details(item),
            (Pane::Board | Pane::Chat, Some(Row::Group { name, .. }), _) => group_summary(store, name, &self.rows[self.selected + 1..])?,
            (Pane::Board | Pane::Chat, Some(Row::Work { work, now }), _) => work_details(work, *now),
            (Pane::Board | Pane::Chat, Some(Row::Mark { mark, .. }), _) => {
                let title = Line::from(Span::styled(mark.name.clone(), Style::new().fg(mark_colour(mark)).add_modifier(Modifier::BOLD)));
                std::iter::once(title).chain(mark.text.lines().map(|line| Line::from(line.to_string()))).collect()
            }
            _ => Vec::new(),
        };
        // What waits for the user on the selection is shown with it, in full: the reason for its ▶.
        let target = match (self.pane, self.rows.get(self.selected)) {
            (Pane::Board | Pane::Chat, Some(Row::Pr(item))) => Some(item.pr.to_string()),
            (Pane::Board | Pane::Chat, Some(Row::Group { name, .. })) => Some(format!("group:{name}")),
            _ => None,
        };
        if let Some(target) = target {
            self.details.extend(waiting_items(&self.items, &target));
        }
        self.last_poll = store.meta("last_poll")?.unwrap_or_default();
        self.rest = crate::rest::status(store, &self.schedule, Utc::now())?;
        // The chat asks the store what "this" is, so the selection is written when it changes.
        let focus = match self.rows.get(self.selected) {
            Some(Row::Pr(item)) => item.pr.to_string(),
            Some(Row::Group { name, .. }) => format!("group:{name}"),
            // A desk mark has its own conversation; a group's mark shares the group's.
            Some(Row::Mark { target, mark }) if target == crate::marks::DESK => format!("desk:{}", mark.name),
            Some(Row::Mark { target, .. }) => target.clone(),
            _ => String::new(),
        };
        if focus != self.focus {
            store.set_meta("focus", &focus)?;
            self.focus = focus;
            self.focus_since = Instant::now();
            self.conversation_scroll = 0;
            self.item_scroll = 0;
        }
        // A pull request looked at for a moment has been seen; passing over it while moving does not count.
        if let Some(Row::Pr(item)) = self.rows.get(self.selected) {
            if item.news > 0 && self.focus_since.elapsed() >= SEEN_AFTER {
                store.mark_seen(item.id)?;
            }
        }
        self.conversation = if self.focus.is_empty() { Vec::new() } else { conversation(store, &self.focus)? };
        Ok(())
    }

    /// Stores the user's answer to the selected item, and applies an accepted proposal.
    fn answer(&mut self, store: &Store, answer: &str) -> Result<()> {
        let Some(item) = self.items.get(self.item_selected).filter(|item| item.status == "open") else { return Ok(()) };
        store.answer_item(item.id, answer, "inbox", &now())?;
        Ok(())
    }

    fn on_inbox_key(&mut self, store: &Store, key: KeyCode) -> Result<()> {
        if let Some(text) = &mut self.input {
            match key {
                KeyCode::Enter => {
                    let answer = self.input.take().unwrap_or_default();
                    if !answer.trim().is_empty() {
                        self.answer(store, answer.trim())?;
                    }
                }
                KeyCode::Esc => self.input = None,
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(character) => text.push(character),
                _ => {}
            }
            return Ok(());
        }
        let page = self.page(Section::Details);
        match key {
            KeyCode::Tab | KeyCode::BackTab => {
                self.section = if self.section == Section::List { Section::Details } else { Section::List };
            }
            KeyCode::Down | KeyCode::Char('j') if self.section == Section::Details => self.scroll_details(1),
            KeyCode::Up | KeyCode::Char('k') if self.section == Section::Details => self.scroll_details(-1),
            KeyCode::PageUp => self.scroll_details(-(page as isize)),
            KeyCode::PageDown => self.scroll_details(page as isize),
            KeyCode::Down | KeyCode::Char('j') => {
                self.item_scroll = 0;
                self.item_selected = (self.item_selected + 1) % self.items.len().max(1);
                self.item_anchor = self.items.get(self.item_selected).map(|item| item.id);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.item_scroll = 0;
                self.item_selected = (self.item_selected + self.items.len().max(1) - 1) % self.items.len().max(1);
                self.item_anchor = self.items.get(self.item_selected).map(|item| item.id);
            }
            KeyCode::Char('i') | KeyCode::Esc => {
                self.pane = Pane::Board;
                self.section = Section::List;
            }
            KeyCode::Char('t') => self.input = Some(String::new()),
            KeyCode::Char('x') => {
                if let Some(item) = self.items.get(self.item_selected) {
                    store.close_item(item.id, "dropped", &now())?;
                }
            }
            KeyCode::Char(digit @ '1'..='9') => {
                let option = self.items.get(self.item_selected).and_then(|item| item.options.get(digit as usize - '1' as usize)).cloned();
                if let Some(option) = option {
                    self.answer(store, &option)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn selected_pr(&self) -> Option<&PrItem> {
        match self.rows.get(self.selected) {
            Some(Row::Pr(item)) => Some(item),
            _ => None,
        }
    }

    /// Applies one key; returns false when the desk should close.
    pub fn on_key(&mut self, store: &Store, key: KeyCode) -> Result<bool> {
        if self.pane == Pane::Inbox && (self.input.is_some() || key != KeyCode::Char('q')) {
            self.on_inbox_key(store, key)?;
            self.refresh(store)?;
            return Ok(true);
        }
        if let Some(text) = &mut self.input {
            // A message to the agent about the selected pull request or group.
            match key {
                KeyCode::Enter => {
                    let message = self.input.take().unwrap_or_default();
                    self.section = Section::List;
                    if !message.trim().is_empty() && !self.focus.is_empty() {
                        store.add_desk_msg(&self.focus, "user", message.trim(), &now())?;
                    }
                }
                KeyCode::Esc => {
                    self.input = None;
                    self.section = Section::List;
                }
                // Tab and Shift+Tab leave the box (what was typed is dropped, as with Esc).
                KeyCode::Tab | KeyCode::BackTab => {
                    self.input = None;
                    self.section = if key == KeyCode::BackTab { Section::Conversation } else { Section::List };
                }
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Char(character) => text.push(character),
                _ => {}
            }
            self.refresh(store)?;
            return Ok(true);
        }
        match key {
            KeyCode::Char('t') if !self.focus.is_empty() => {
                self.input = Some(String::new());
                self.section = Section::Input;
            }
            // Tab and Shift+Tab go round the board, the details, the conversation and the typing box.
            KeyCode::Tab => self.focus_next(true),
            KeyCode::BackTab => self.focus_next(false),
            // In the details and the conversation the arrows scroll a line (upwards is older in the conversation).
            KeyCode::Down | KeyCode::Char('j') if self.section == Section::Details => self.item_scroll += 1,
            KeyCode::Up | KeyCode::Char('k') if self.section == Section::Details => self.item_scroll = self.item_scroll.saturating_sub(1),
            KeyCode::Up | KeyCode::Char('k') if self.section == Section::Conversation => self.scroll_conversation(1),
            KeyCode::Down | KeyCode::Char('j') if self.section == Section::Conversation => self.scroll_conversation(-1),
            // PgUp / PgDn scroll a page of the focused pane; from the board they scroll the details.
            KeyCode::PageUp if self.section == Section::Conversation => self.scroll_conversation(self.page(Section::Conversation) as isize),
            KeyCode::PageDown if self.section == Section::Conversation => {
                self.scroll_conversation(-(self.page(Section::Conversation) as isize))
            }
            KeyCode::PageUp => self.scroll_details(-(self.page(Section::Details) as isize)),
            KeyCode::PageDown => self.scroll_details(self.page(Section::Details) as isize),
            KeyCode::Char('q') => return Ok(false),
            KeyCode::Esc if self.section != Section::List => self.section = Section::List,
            KeyCode::Char('i') if !self.items.is_empty() => {
                self.pane = Pane::Inbox;
                self.section = Section::List;
                self.item_scroll = 0;
            }
            // During the walkthrough, n tells the agent the user is ready for the next step.
            KeyCode::Char('n') if store.meta(crate::tour::STEP_KEY)?.is_some_and(|step| step != "0") => {
                store.add_desk_msg(&format!("desk:{}", crate::tour::TOUR_MARK), "user", "next", &now())?;
            }
            // The list wraps around: down from the last row is the first, up from the first is the last.
            KeyCode::Down | KeyCode::Char('j') => {
                self.section = Section::List;
                self.select((self.selected + 1) % self.rows.len().max(1))
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.section = Section::List;
                self.select((self.selected + self.rows.len().max(1) - 1) % self.rows.len().max(1))
            }
            KeyCode::Right | KeyCode::Char('l') if self.section == Section::List => self.switch(1),
            KeyCode::Left | KeyCode::Char('h') if self.section == Section::List => self.switch(Tab::ALL.len() - 1),
            KeyCode::Char(digit @ '1'..='4') => {
                self.tab = Tab::ALL[digit as usize - '1' as usize];
                self.selected = 0;
                self.rows.clear();
            }
            KeyCode::Enter | KeyCode::Char(' ') => match self.rows.get(self.selected) {
                Some(Row::Group { name, .. }) => {
                    if !self.collapsed.remove(name) {
                        self.collapsed.insert(name.clone());
                    }
                }
                Some(Row::Pr(item)) => store.mark_seen(item.id)?,
                _ => {}
            },
            KeyCode::Char('m') => {
                if let Some(item) = self.selected_pr() {
                    let current = MERGE_MODES.iter().position(|mode| *mode == item.merge_mode).unwrap_or(0);
                    store.set_merge_mode(item.id, MERGE_MODES[(current + 1) % MERGE_MODES.len()])?;
                }
            }
            _ => {}
        }
        self.refresh(store)?;
        Ok(true)
    }

    /// Scrolls the details by `lines` (negative is up), within the text.
    fn scroll_details(&mut self, lines: isize) {
        self.item_scroll = self.item_scroll.saturating_add_signed(lines).min(self.areas.get().details_max);
    }

    /// Scrolls the conversation by `lines` (positive is towards older), within the text.
    fn scroll_conversation(&mut self, lines: isize) {
        self.conversation_scroll = self.conversation_scroll.saturating_add_signed(lines).min(self.areas.get().conversation_max);
    }

    /// The lines of one page of the pane, as it was drawn.
    fn page(&self, section: Section) -> usize {
        let area = if section == Section::Conversation { self.areas.get().conversation } else { self.areas.get().details };
        (area.height.saturating_sub(2) as usize).max(3)
    }

    /// Moves the keys to the next (or previous) part: board, details, conversation, typing box.
    fn focus_next(&mut self, forward: bool) {
        let mut order = vec![Section::List, Section::Details];
        if !self.focus.is_empty() {
            order.extend([Section::Conversation, Section::Input]);
        }
        let at = order.iter().position(|section| *section == self.section).unwrap_or(0);
        self.section = order[if forward { (at + 1) % order.len() } else { (at + order.len() - 1) % order.len() }];
        if self.section == Section::Input {
            self.input = Some(String::new());
        }
    }

    /// Applies one mouse event: the wheel scrolls what is under it, a click gives it the keys (and
    /// selects the row that was clicked).
    pub fn on_mouse(&mut self, store: &Store, event: MouseEvent) -> Result<()> {
        if self.input.is_some() {
            return Ok(());
        }
        let areas = self.areas.get();
        let (column, row) = (event.column, event.row);
        let wheel: isize = match event.kind {
            MouseEventKind::ScrollUp => -3,
            MouseEventKind::ScrollDown => 3,
            MouseEventKind::Down(MouseButton::Left) => 0,
            _ => return Ok(()),
        };
        let on_board = self.pane != Pane::Inbox;
        if inside(areas.details, column, row) {
            if wheel == 0 {
                self.section = Section::Details;
            } else {
                self.scroll_details(wheel);
            }
        } else if inside(areas.conversation, column, row) && on_board {
            if wheel == 0 {
                self.section = Section::Conversation;
            } else {
                self.scroll_conversation(-wheel);
            }
        } else if inside(areas.board, column, row) {
            self.pane = Pane::Board;
            self.section = Section::List;
            // Two rows above the list: the border and the tabs.
            let clicked = (row.saturating_sub(areas.board.y + 2) as usize) + areas.board_offset;
            if wheel == 0 && clicked < self.rows.len() {
                self.select(clicked);
            } else if wheel != 0 && !self.rows.is_empty() {
                self.select(self.selected.saturating_add_signed(wheel.signum()).min(self.rows.len() - 1));
            }
        } else if inside(areas.inbox, column, row) && !self.items.is_empty() {
            self.pane = Pane::Inbox;
            self.section = Section::List;
            let clicked = (row.saturating_sub(areas.inbox.y + 1) as usize) + areas.inbox_offset;
            let target = if wheel == 0 { clicked } else { self.item_selected.saturating_add_signed(wheel.signum()) };
            if target < self.items.len() && target != self.item_selected {
                self.item_scroll = 0;
                self.item_selected = target;
                self.item_anchor = self.items.get(target).map(|item| item.id);
            }
        } else {
            return Ok(());
        }
        self.refresh(store)
    }

    fn switch(&mut self, step: usize) {
        let current = Tab::ALL.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        self.tab = Tab::ALL[(current + step) % Tab::ALL.len()];
        self.selected = 0;
        // The rows of the other tab are not this tab's: the refresh finds the row this tab was left on.
        self.rows.clear();
    }

    fn tab_index(&self) -> usize {
        Tab::ALL.iter().position(|tab| *tab == self.tab).unwrap_or(0)
    }

    /// Moves the selection to row `index` and remembers which row that is.
    fn select(&mut self, index: usize) {
        self.selected = index;
        let tab = self.tab_index();
        self.anchors[tab] = self.rows.get(index).map(row_key).unwrap_or_default();
    }
}

/// What a row is, independent of where it stands in the list.
fn row_key(row: &Row) -> String {
    match row {
        Row::Group { name, .. } => format!("group:{name}"),
        Row::Pr(item) => item.pr.to_string(),
        Row::Work { work, .. } => format!("work:{}", work.session),
        Row::Mark { target, mark } => format!("mark:{target}:{}", mark.name),
        Row::Event { pr, kind, at, actor, .. } => format!("event:{pr}:{kind}:{actor}:{at}"),
    }
}

/// The selected row stands out on a dark terminal: a bright background, bold text, a strong bar.
fn highlight() -> Style {
    Style::new().bg(Color::Rgb(62, 74, 112)).add_modifier(Modifier::BOLD)
}

fn highlight_bar() -> Line<'static> {
    Line::from(Span::styled("▌", Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD)))
}

/// The agent's update on its target: what the details show under the title.
fn update_lines(marks: &[Mark], head: &str) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![Line::from("")];
    match marks.iter().find(|mark| mark.name == SUMMARY) {
        Some(summary) => {
            lines.extend(summary.text.lines().map(|line| Line::from(line.to_string())));
            if summary.outdated(head) {
                lines.push(Line::from(Span::styled("(written before the newest commit)", dim)));
            }
        }
        None => lines.push(Line::from(Span::styled("No update from the agent yet: press t to ask.", dim))),
    }
    lines
}

/// The words shown while the agent works on the user's line, in the manner of Claude Code's own.
const THINKING: &[&str] =
    &["Pondering", "Mulling", "Brewing", "Percolating", "Cogitating", "Noodling", "Ruminating", "Simmering", "Untangling", "Conjuring"];

/// The conversation about `target`: the user's lines and the agent's answers, oldest first.
fn conversation(store: &Store, target: &str) -> Result<Vec<Line<'static>>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = Vec::new();
    let messages = store.desk_msgs(target, 30)?;
    for message in messages.iter().cloned() {
        let (who, colour) = if message.by == "user" { ("you", Color::Cyan) } else { ("agent", ORANGE) };
        let waiting = if message.by == "user" && !message.delivered { "  (not read yet)" } else { "" };
        let mut text = message.text.lines();
        lines.push(Line::from(vec![
            Span::styled(format!("{} {who}: ", local_time(&message.at)), Style::new().fg(colour)),
            Span::raw(text.next().unwrap_or_default().to_string()),
            Span::styled(waiting, dim),
        ]));
        lines.extend(text.map(|line| Line::from(format!("  {line}"))));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("Press t to write to the agent about this.", dim)));
    }
    // The agent has the user's last line and has not answered yet: it is at work, as Claude Code shows it.
    if messages.last().is_some_and(|message| message.by == "user" && message.delivered) {
        let word = THINKING[(Utc::now().timestamp() / 2) as usize % THINKING.len()];
        lines.push(Line::from(Span::styled(format!("✻ {word}…"), Style::new().fg(ORANGE).add_modifier(Modifier::ITALIC))));
    }
    Ok(lines)
}

/// A group: its name, the agent's update, then each member with its light and what holds it.
fn group_summary(store: &Store, name: &str, below: &[Row]) -> Result<Vec<Line<'static>>> {
    let dim = Style::new().fg(Color::DarkGray);
    let target = format!("group:{name}");
    let marks = store.marks()?.remove(&target).unwrap_or_default();
    let mut lines = vec![Line::from(Span::styled(name.to_string(), Style::new().add_modifier(Modifier::BOLD)))];
    lines.extend(update_lines(&marks, ""));
    lines.push(Line::from(""));
    for row in below.iter().take_while(|row| !matches!(row, Row::Group { .. })) {
        if let Row::Pr(item) = row {
            lines.push(Line::from(vec![
                light_span(item.light),
                Span::raw(format!(" {} ", short(&item.pr))),
                Span::styled(item.blockers.join(", "), dim),
            ]));
        }
    }
    Ok(lines)
}

/// The open inbox items about `target`, each with its whole body (context and draft) and its answer keys.
fn waiting_items(items: &[ItemRow], target: &str) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for item in items.iter().filter(|item| item.status == "open" && item.refs.iter().any(|reference| reference == target)) {
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("▶ waiting for you: ", Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)),
            Span::styled(item.title.clone(), Style::new().add_modifier(Modifier::BOLD)),
        ]));
        lines.extend(item.body.lines().map(|line| Line::from(line.to_string())));
        lines.push(Line::from(Span::styled("  answer in the inbox (i), or with t here", Style::new().fg(Color::DarkGray))));
    }
    lines
}

/// A pull request: its title and link, the agent's update, and what the user said about it.
fn details(item: &PrItem) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![
        Line::from(vec![light_span(item.light), Span::styled(format!(" {}", item.title), Style::new().add_modifier(Modifier::BOLD))]),
        Line::from(Span::styled(item.url.clone(), dim)),
    ];
    lines.extend(update_lines(&item.marks, &item.head_sha));
    lines
}

fn item_color(kind: &str) -> Color {
    match kind {
        "merge_go" => PURPLE,
        "approve_post" => Color::Cyan,
        "blocked" => Color::Red,
        "fyi" => Color::DarkGray,
        _ => ORANGE,
    }
}

fn item_line(item: &ItemRow) -> Line<'static> {
    if item.status == "answered" {
        let text = format!("  ✓ {}  → {}", item.title, item.answer);
        return Line::from(Span::styled(text, Style::new().fg(Color::DarkGray)));
    }
    Line::from(vec![
        Span::styled("◆ ", Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)),
        Span::styled(
            format!("{:<8}", item.kind.split('_').next().unwrap_or_default().to_uppercase()),
            Style::new().fg(item_color(&item.kind)),
        ),
        Span::raw(item.title.clone()),
        Span::styled(
            if item.send_at.is_empty() { String::new() } else { format!("  ⏰ {}", send_time(&item.send_at)) },
            Style::new().fg(Color::Cyan),
        ),
    ])
}

/// An RFC 3339 time as the local weekday, date and time, for the desk.
fn send_time(text: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(text)
        .map(|at| at.with_timezone(&chrono::Local).format("%a %d %b %H:%M").to_string())
        .unwrap_or_else(|_| text.to_string())
}

/// What a session works on that has no pull request yet.
fn work_details(work: &crate::work::WorkRow, now: chrono::DateTime<Utc>) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![Line::from(Span::styled(work.title.clone(), Style::new().add_modifier(Modifier::BOLD)))];
    lines.push(Line::from(Span::styled(format!("session {}  ·  updated {} ago", work.name, crate::work::age(&work.updated_at, now)), dim)));
    lines.push(Line::from(""));
    for (label, value) in [("branch", &work.branch), ("group", &work.group), ("pull request", &work.pr)] {
        if !value.is_empty() {
            lines.push(Line::from(vec![Span::styled(format!("{label}: "), dim), Span::raw(value.clone())]));
        }
    }
    if work.jobs.is_empty() {
        lines.push(Line::from(Span::styled("no jobs", dim)));
    }
    for job in &work.jobs {
        lines.push(Line::from(vec![
            Span::styled("job ", dim),
            Span::styled(job.id.clone(), Style::new().fg(Color::Yellow)),
            Span::raw(format!("  {}", job.state)),
        ]));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled("It becomes the pull request's row when a pull request with this branch appears.", dim)));
    lines
}

fn item_details(item: &ItemRow, overtaken: bool) -> Vec<Line<'static>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![Line::from(Span::styled(item.title.clone(), Style::new().add_modifier(Modifier::BOLD)))];
    if !item.refs.is_empty() {
        lines.push(Line::from(Span::styled(item.refs.join("  "), dim)));
    }
    if !item.send_at.is_empty() {
        lines.push(Line::from(Span::styled(format!("⏰ send at {}", send_time(&item.send_at)), Style::new().fg(Color::Cyan))));
    }
    lines.push(Line::from(""));
    if overtaken {
        lines.push(Line::from(Span::styled(
            "⚠ you wrote on the desk about this after it was asked: it may be out of date (the monitor is asked to close it)",
            Style::new().fg(Color::Yellow),
        )));
    }
    lines.extend(item.body.lines().map(|line| Line::from(line.to_string())));
    lines.push(Line::from(""));
    if item.status == "open" {
        let mut keys: Vec<Span> = Vec::new();
        for (index, option) in item.options.iter().enumerate() {
            keys.push(Span::styled(format!("[{}] {option}  ", index + 1), Style::new().fg(Color::LightGreen)));
        }
        keys.push(Span::styled("[t] type an answer  [x] drop", dim));
        lines.push(Line::from(keys));
    } else {
        lines.push(Line::from(vec![Span::styled("answered: ", dim), Span::raw(item.answer.clone())]));
    }
    lines
}

/// The areas of the board, of the inbox with the details, of the chat when there is one, and of the footer.
fn areas(whole: Rect, with_chat: bool) -> (Rect, Rect, Option<Rect>, Rect) {
    let [body, footer] = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(whole);
    if with_chat {
        let [left, right, chat] =
            Layout::horizontal([Constraint::Percentage(33), Constraint::Percentage(22), Constraint::Percentage(45)]).areas(body);
        (left, right, Some(chat), footer)
    } else {
        let [left, right] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body);
        (left, right, None, footer)
    }
}

/// The border of a pane: bright when it has the keys.
fn border(focused: bool, colour: Color) -> Style {
    if focused {
        Style::new().fg(colour).add_modifier(Modifier::BOLD)
    } else {
        Style::new()
    }
}

/// Draws `lines` in `area` inside `block`, scrolled to `top` (never past the last line, which is
/// returned), with a position in the bottom-right corner and a scrollbar on the right edge when the
/// text does not fit. `from_bottom` counts `scroll` up from the newest line instead of down from the first.
fn draw_scrolling(
    frame: &mut Frame,
    area: Rect,
    block: Block<'static>,
    lines: Vec<Line<'static>>,
    scroll: usize,
    from_bottom: bool,
) -> usize {
    let width = area.width.saturating_sub(2).max(1) as usize;
    let visible = area.height.saturating_sub(2) as usize;
    // The rows the text really takes when wrapped at word boundaries, which is more than its width
    // divided by the pane's: counting those cut the end off long replies.
    let total = Paragraph::new(lines.clone()).wrap(Wrap { trim: false }).line_count(width as u16);
    let last = total.saturating_sub(visible);
    let top = if from_bottom { last.saturating_sub(scroll) } else { scroll.min(last) };
    let mut block = block;
    if total > visible {
        let corner = if top == 0 {
            format!(" ▼ {visible}/{total} ")
        } else if top == last {
            format!(" ▲ {total}/{total} ")
        } else {
            format!(" ▲▼ {}/{total} ", top + visible)
        };
        block = block.title_bottom(Line::from(Span::styled(corner, Style::new().fg(Color::Yellow))).right_aligned());
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).scroll((top as u16, 0)).block(block), area);
    if total > visible {
        let mut state = ScrollbarState::new(last + 1).viewport_content_length(visible).position(top);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight).begin_symbol(None).end_symbol(None),
            area.inner(Margin { vertical: 1, horizontal: 0 }),
            &mut state,
        );
    }
    last
}

/// The text typed so far, cut into lines of at most `width` columns, with the cursor at the end.
fn wrap_input(text: &str, width: usize) -> Vec<String> {
    let width = width.max(2);
    let mut lines = vec![String::new()];
    let mut used = 0;
    for character in text.chars().chain(std::iter::once('▏')) {
        let columns = Span::raw(character.to_string()).width().max(1);
        if used + columns > width {
            lines.push(String::new());
            used = 0;
        }
        if let Some(last) = lines.last_mut() {
            last.push(character);
        }
        used += columns;
    }
    lines
}

/// The box the user types in: it sits at the bottom of the right column and grows with the text, up to
/// half of the column, showing the newest lines once it is full.
fn draw_input(frame: &mut Frame, app: &App, column: Rect) -> Rect {
    let Some(text) = &app.input else { return column };
    let (title, colour) = match app.pane {
        Pane::Inbox => (" your answer ".to_string(), ORANGE),
        _ => (format!(" to the agent about {} ", app.focus.trim_start_matches("group:")), Color::Cyan),
    };
    let lines = wrap_input(text, column.width.saturating_sub(2) as usize);
    let most = (column.height / 2).max(3) as usize;
    let height = (lines.len() + 2).min(most) as u16;
    let [rest, area] = Layout::vertical([Constraint::Min(1), Constraint::Length(height)]).areas(column);
    let shown = lines.len().min(height as usize - 2);
    let visible: Vec<Line> = lines[lines.len() - shown..].iter().map(|line| Line::from(line.clone())).collect();
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(colour))
        .title(Span::styled(title, Style::new().fg(colour).add_modifier(Modifier::BOLD)))
        .title_bottom(Span::styled(" ⏎ send  esc cancel ", Style::new().fg(Color::DarkGray)));
    frame.render_widget(Paragraph::new(visible).block(block), area);
    rest
}

pub fn draw(frame: &mut Frame, app: &App) {
    let (left, right, chat_area, footer) = areas(frame.area(), app.chat.is_some());
    let right = draw_input(frame, app, right);
    draw_board(frame, app, left);
    let monitor = app.chat.as_ref().map_or("", Chat::program);
    if let (Some(chat), Some(area)) = (&app.chat, chat_area) {
        let focused = app.pane == Pane::Chat;
        let title = if app.chat_ended { format!(" {monitor} (ended) ") } else { format!(" {monitor} ") };
        let block =
            Block::new().borders(Borders::ALL).border_style(if focused { Style::new().fg(Color::Cyan) } else { Style::new() }).title(title);
        let mut cursor = Cursor::default();
        if !focused {
            cursor.hide();
        }
        chat.with_screen(|screen| frame.render_widget(PseudoTerminal::new(screen).block(block).cursor(cursor), area));
    }
    // The inbox takes the lines it needs, at most half of the column.
    let inbox_height = if app.items.is_empty() { 3 } else { (app.items.len() as u16 + 2).min(right.height / 2) };
    let [inbox_area, details_area] = Layout::vertical([Constraint::Length(inbox_height), Constraint::Min(1)]).areas(right);
    let open = app.items.iter().filter(|item| item.status == "open").count();
    let in_inbox = app.pane == Pane::Inbox;
    let title_style = if open > 0 { Style::new().fg(ORANGE).add_modifier(Modifier::BOLD) } else { Style::new().fg(Color::DarkGray) };
    let inbox_block = Block::new()
        .borders(Borders::ALL)
        .border_style(border(in_inbox && app.section == Section::List, ORANGE))
        .title(Span::styled(format!(" Needs you ({open}) "), title_style));
    let inbox = List::new(app.items.iter().map(|item| ListItem::new(item_line(item))))
        .block(inbox_block)
        .highlight_style(highlight())
        .highlight_symbol(highlight_bar());
    let selected = (in_inbox && !app.items.is_empty()).then_some(app.item_selected);
    let mut inbox_state = ListState::default().with_selected(selected);
    frame.render_stateful_widget(inbox, inbox_area, &mut inbox_state);

    let focus_colour = if in_inbox { ORANGE } else { Color::Cyan };
    let title = match (app.pane, app.rows.get(app.selected)) {
        (Pane::Inbox, _) => " Item ".to_string(),
        (Pane::Board | Pane::Chat, Some(Row::Pr(item))) => format!(" {} ", short(&item.pr)),
        _ => " Details ".to_string(),
    };
    let details_block = |focused: bool| {
        let hint = if focused { "" } else { "  (tab to scroll)" };
        Block::new().borders(Borders::ALL).border_style(border(focused, focus_colour)).title(format!("{title}{hint}"))
    };
    let details_focused = app.section == Section::Details && app.input.is_none() && app.pane != Pane::Chat;
    let mut areas_now = Areas {
        board: left,
        inbox: inbox_area,
        chat: chat_area.unwrap_or_default(),
        inbox_offset: inbox_state.offset(),
        ..app.areas.get()
    };
    if app.pane == Pane::Inbox || app.focus.is_empty() {
        areas_now.details = details_area;
        areas_now.conversation = Rect::default();
        areas_now.details_max =
            draw_scrolling(frame, details_area, details_block(details_focused), app.details.clone(), app.item_scroll, false);
    } else {
        // The conversation about the selection under its details; the newest lines stay in view.
        let [details_area, talk_area] = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(details_area);
        areas_now.details = details_area;
        areas_now.conversation = talk_area;
        areas_now.details_max =
            draw_scrolling(frame, details_area, details_block(details_focused), app.details.clone(), app.item_scroll, false);
        let talking = app.section == Section::Conversation && app.input.is_none() && app.pane != Pane::Chat;
        let block = Block::new().borders(Borders::ALL).border_style(border(talking, Color::Cyan)).title(if talking {
            " Conversation  (↑↓ PgUp/PgDn scroll, t write) "
        } else {
            " Conversation  (tab to scroll, t to write) "
        });
        areas_now.conversation_max = draw_scrolling(frame, talk_area, block, app.conversation.clone(), app.conversation_scroll, true);
    }
    app.areas.set(areas_now);

    let footer_line = match (&app.input, app.pane) {
        // The text itself is in the box above, which grows with it.
        (Some(_), _) => Line::from(Span::styled(" typing: ⏎ send  esc cancel", Style::new().fg(Color::DarkGray))),
        (None, Pane::Inbox) if app.section == Section::Details => Line::from(Span::styled(
            " ITEM  ↑↓ scroll  PgUp/PgDn page  tab back to the list  1-9 choose  t type  x drop  i back to board",
            Style::new().fg(Color::DarkGray),
        )),
        (None, Pane::Inbox) => Line::from(Span::styled(
            " ↑↓ move  PgUp/PgDn scroll the item  tab to the item  1-9 choose  t type  x drop  i back to board",
            Style::new().fg(Color::DarkGray),
        )),
        (None, Pane::Chat) => Line::from(Span::styled(
            format!(" F2 back to the board  shift+PgUp/PgDn scroll  every other key goes to {monitor}"),
            Style::new().fg(Color::DarkGray),
        )),
        (None, Pane::Board) if !app.error.is_empty() => {
            Line::from(Span::styled(format!(" error: {}", app.error), Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)))
        }
        (None, Pane::Board) => {
            let poll = if app.last_poll.is_empty() { "never".to_string() } else { local_time(&app.last_poll) };
            let chat = if app.chat.is_some() && !app.chat_ended { format!("F2 {monitor}  ") } else { String::new() };
            let help = match app.section {
                Section::Details => format!(" DETAILS  ↑↓ scroll  PgUp/PgDn page  tab next pane  shift+tab back  esc/↑ to the board  {chat}q quit    "),
                Section::Conversation => {
                    format!(" CONVERSATION  ↑↓ scroll (up is older)  PgUp/PgDn page  t write  tab next pane  shift+tab back  {chat}q quit    ")
                }
                _ => format!(" ↑↓ move  ←→ tab  PgUp/PgDn details  tab next pane  ⏎ open/seen  t tell the agent  m merge mode  i inbox  {chat}q quit    "),
            };
            let old = chrono::DateTime::parse_from_rfc3339(&app.last_poll)
                .is_ok_and(|at| (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_minutes() >= crate::view::OLD_AFTER_MINUTES);
            let poll_style = if old { Style::new().fg(Color::Red).add_modifier(Modifier::BOLD) } else { Style::new().fg(Color::DarkGray) };
            let poll_text = if old { format!("GitHub last read {poll}: the board is old") } else { format!("last poll {poll}") };
            let mut spans = Vec::new();
            if let Some(rest) = &app.rest {
                spans.push(Span::styled(format!(" ☾ {rest}  "), Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD)));
            }
            spans.extend([Span::styled(help, Style::new().fg(Color::DarkGray)), Span::styled(poll_text, poll_style)]);
            Line::from(spans)
        }
    };
    // What the row symbols mean, always in view.
    let dim = Style::new().fg(Color::DarkGray);
    let legend = Line::from(vec![
        Span::styled(" ▶", Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)),
        Span::styled(" your move   ", dim),
        Span::styled("·", dim),
        Span::styled(" waiting on others   ", dim),
        Span::styled("⠹", Style::new().fg(Color::Cyan)),
        Span::styled(" a session is working on it   ", dim),
        Span::styled("◆n", Style::new().fg(ORANGE).add_modifier(Modifier::BOLD)),
        Span::styled(" questions for you in the inbox   ", dim),
        Span::styled("•n", Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD)),
        Span::styled(" new GitHub activity you have not opened (seen once you select the PR)   ", dim),
        Span::styled("●", Style::new().fg(Color::Green)),
        Span::styled(" GitHub state: checks, approval, conflicts", dim),
    ]);
    frame.render_widget(Paragraph::new(vec![legend, footer_line]), footer);
}

fn draw_board(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.pane == Pane::Board && app.section == Section::List && app.input.is_none();
    let block = Block::new().borders(Borders::ALL).border_style(border(focused, Color::Cyan)).title(" bantou ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [tabs_area, list_area] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    let tabs = Tabs::new(Tab::ALL.iter().map(|tab| tab.title()))
        .select(Tab::ALL.iter().position(|tab| *tab == app.tab))
        .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan));
    frame.render_widget(tabs, tabs_area);
    let list =
        List::new(app.rows.iter().map(|row| ListItem::new(row_line(row)))).highlight_style(highlight()).highlight_symbol(highlight_bar());
    let mut state = ListState::default().with_selected(if app.rows.is_empty() { None } else { Some(app.selected) });
    frame.render_stateful_widget(list, list_area, &mut state);
    app.areas.set(Areas { board_offset: state.offset(), ..app.areas.get() });
}

/// Runs the desk until the user quits.
///
/// When supplied, the monitor command runs in a pane of the desk.
pub fn run(store: &Store, monitor: Option<&[String]>) -> Result<()> {
    let mut terminal = ratatui::init();
    // The wheel and clicks go to the desk; Shift+drag still selects text in most terminals (kitty, tmux).
    let _ = execute!(std::io::stdout(), EnableMouseCapture);
    if monitor.is_some() {
        let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    }
    let result = run_loop(&mut terminal, store, monitor);
    if monitor.is_some() {
        let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    }
    let _ = execute!(std::io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

/// The size of the screen inside the chat pane's border.
fn chat_size(whole: Rect) -> (u16, u16) {
    let area = areas(whole, true).2.unwrap_or_default();
    (area.height.saturating_sub(2).max(1), area.width.saturating_sub(2).max(1))
}

/// Handles a key while the chat has the keys; false when the key is not for the chat.
fn on_chat_key(app: &mut App, key: KeyEvent, page: isize) -> Result<bool> {
    let Some(chat) = app.chat.as_mut() else { return Ok(false) };
    let board_free = app.pane == Pane::Board && app.input.is_none();
    match (app.pane, key.code) {
        (Pane::Chat, KeyCode::F(2)) => app.pane = Pane::Board,
        (_, KeyCode::F(2)) if !app.chat_ended => app.pane = Pane::Chat,
        (_, KeyCode::Char('c')) if board_free && !app.chat_ended && key.modifiers.is_empty() => app.pane = Pane::Chat,
        (Pane::Chat, KeyCode::PageUp) if key.modifiers.contains(KeyModifiers::SHIFT) => chat.scroll(page),
        (Pane::Chat, KeyCode::PageDown) if key.modifiers.contains(KeyModifiers::SHIFT) => chat.scroll(-page),
        (Pane::Chat, _) => chat.key(key)?,
        _ => return Ok(false),
    }
    Ok(true)
}

fn run_loop(terminal: &mut ratatui::DefaultTerminal, store: &Store, monitor: Option<&[String]>) -> Result<()> {
    let mut app = App::new();
    if let Some(argv) = monitor {
        let (rows, cols) = chat_size(terminal.size()?.into());
        app.chat = Some(Chat::spawn(argv, &[("BANTOU_ROLE", crate::sessions::MONITOR)], rows, cols)?);
        app.pane = Pane::Chat;
    }
    app.refresh(store)?;
    let mut refreshed = Instant::now();
    // With a chat the screen is drawn when something changed, and looked at often; without, four times a second.
    let wait = Duration::from_millis(if app.chat.is_some() { 16 } else { 250 });
    let mut redraw = true;
    loop {
        let (rows, cols) = chat_size(terminal.size()?.into());
        if let Some(chat) = app.chat.as_mut() {
            chat.resize(rows, cols)?;
            redraw |= chat.take_changed();
            if !app.chat_ended && chat.ended() {
                app.chat_ended = true;
                app.pane = if app.pane == Pane::Chat { Pane::Board } else { app.pane };
                redraw = true;
            }
        }
        if redraw || app.chat.is_none() {
            terminal.draw(|frame| draw(frame, &app))?;
            redraw = false;
        }
        if event::poll(wait)? {
            redraw = true;
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if !on_chat_key(&mut app, key, (rows / 2) as isize)? {
                        // A failing key or read is shown in the footer; it never closes the desk.
                        match app.on_key(store, key.code) {
                            Ok(false) => return Ok(()),
                            Ok(true) => {}
                            Err(error) => app.error = format!("{error:#}"),
                        }
                    }
                }
                Event::Mouse(mouse) => {
                    let areas = app.areas.get();
                    if inside(areas.chat, mouse.column, mouse.row) {
                        // Over the chat the wheel scrolls its history; a click gives it the keys.
                        match (mouse.kind, app.chat.as_mut()) {
                            (MouseEventKind::ScrollUp, Some(chat)) => chat.scroll(3),
                            (MouseEventKind::ScrollDown, Some(chat)) => chat.scroll(-3),
                            (MouseEventKind::Down(MouseButton::Left), Some(_)) if !app.chat_ended => app.pane = Pane::Chat,
                            _ => {}
                        }
                    } else if let Err(error) = app.on_mouse(store, mouse) {
                        app.error = format!("{error:#}");
                    }
                }
                Event::Paste(text) if app.pane == Pane::Chat => {
                    if let Some(chat) = app.chat.as_mut() {
                        chat.paste(&text)?;
                    }
                }
                _ => {}
            }
        }
        if refreshed.elapsed() >= REFRESH {
            app.error = app.refresh(store).err().map(|error| format!("{error:#}")).unwrap_or_default();
            refreshed = Instant::now();
            redraw = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn screen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(120, 20)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..buffer.area.height)
            .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_chat_title_and_keys_name_the_running_monitor() {
        let mut app = App::new();
        app.chat = Some(Chat::spawn(&["cat".into()], &[], 16, 40).unwrap());
        let board = screen(&app);
        assert!(board.lines().next().unwrap().contains(" cat ") && board.contains("F2 cat"), "{board}");
        app.pane = Pane::Chat;
        assert!(screen(&app).contains("every other key goes to cat"));
        app.chat_ended = true;
        app.pane = Pane::Board;
        let ended = screen(&app);
        assert!(ended.contains("cat (ended)") && !ended.contains("F2 cat"), "{ended}");
    }

    #[test]
    fn the_board_shows_groups_lights_and_merge_order() {
        let store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        let text = screen(&app);
        assert!(text.contains("▾ ● chain 3"), "{text}");
        assert!(text.contains("✔ ? widgets#1"), "{text}");
        assert!(text.contains("● ? widgets#3"), "{text}");
        assert!(text.contains("Ungrouped"), "{text}");
        let first = text.find("widgets#1").unwrap();
        assert!(first < text.find("widgets#2").unwrap() && text.find("widgets#2").unwrap() < text.find("widgets#3").unwrap());
    }

    #[test]
    fn colours_follow_the_state() {
        assert_eq!(light_span(Light::Merged).style.fg, Some(PURPLE));
        assert_eq!(light_span(Light::Healthy).style.fg, Some(Color::Green));
        assert_eq!(light_span(Light::Failing).style.fg, Some(Color::Red));
        assert_eq!(light_span(Light::Ready).content, "✔");
    }

    #[test]
    fn keys_move_collapse_switch_tabs_and_change_the_merge_mode() {
        let store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        // Collapse the first group: its three members disappear.
        let before = app.rows.len();
        app.on_key(&store, KeyCode::Enter).unwrap();
        assert_eq!(app.rows.len(), before - 3);
        app.on_key(&store, KeyCode::Enter).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        app.on_key(&store, KeyCode::Char('m')).unwrap();
        let Row::Pr(item) = &app.rows[1] else { panic!("expected a pull request") };
        assert_eq!(item.merge_mode, "auto");
        assert!(app.details.iter().any(|line| line.to_string().contains("Change 1")));
        // The list wraps around at both ends.
        app.select(0);
        app.on_key(&store, KeyCode::Up).unwrap();
        assert_eq!(app.selected, app.rows.len() - 1);
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!(app.selected, 0);
        app.on_key(&store, KeyCode::Char('2')).unwrap();
        assert_eq!(app.tab, Tab::Review);
        assert!(screen(&app).contains("widgets#4"));
        assert!(!app.on_key(&store, KeyCode::Char('q')).unwrap());
    }

    #[test]
    fn the_details_show_what_waits_for_the_user_in_full() {
        let store = sample_store();
        let item = crate::store::NewItem {
            kind: "approve_post".to_string(),
            title: "Reply to the reviewer".to_string(),
            body: "Context: the reviewer asked about the cache.\nDraft: Fixed in abc.".to_string(),
            refs: vec!["acme/widgets#1".to_string()],
            ..Default::default()
        };
        store.add_item(&item, "2030-01-02T06:00:00Z").unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        let text = screen(&app);
        assert!(text.contains("waiting for you: Reply to the reviewer"), "{text}");
        assert!(app.details.iter().any(|line| line.to_string() == "Draft: Fixed in abc."));
        // Another pull request does not show it.
        app.on_key(&store, KeyCode::Down).unwrap();
        assert!(!app.details.iter().any(|line| line.to_string().contains("Reply to the reviewer")));
    }

    fn add_item(store: &Store, kind: &str, title: &str, refs: &[&str]) -> i64 {
        let item = crate::store::NewItem {
            kind: kind.to_string(),
            title: title.to_string(),
            refs: refs.iter().map(|reference| reference.to_string()).collect(),
            ..Default::default()
        };
        store.add_item(&item, "2030-01-02T06:00:00Z").unwrap()
    }

    #[test]
    fn an_open_item_marks_its_pull_request_and_group_and_is_answered_with_a_key() {
        let store = sample_store();
        let id = add_item(&store, "merge_go", "Merge widgets#1?", &["acme/widgets#1"]);
        let mut app = App::new();
        app.refresh(&store).unwrap();
        let text = screen(&app);
        assert!(text.contains("Needs you (1)"), "{text}");
        assert!(text.contains("chain 3 ◆1"), "{text}");
        assert!(text.contains("widgets#1      ◆1"), "{text}");
        app.on_key(&store, KeyCode::Char('i')).unwrap();
        assert!(screen(&app).contains("[1] go  [2] hold"));
        app.on_key(&store, KeyCode::Char('1')).unwrap();
        let item = store.item(id).unwrap().unwrap();
        assert_eq!((item.status.as_str(), item.answer.as_str(), item.answer_source.as_str()), ("answered", "go", "inbox"));
        let text = screen(&app);
        assert!(text.contains("Needs you (0)") && text.contains("✓ Merge widgets#1?  → go"), "{text}");
        assert!(!text.contains("◆1"));
    }

    #[test]
    fn the_selection_stays_on_its_target_when_rows_change_and_when_tabs_are_switched() {
        let store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        let name_of = |app: &App| row_key(&app.rows[app.selected]);
        while name_of(&app) != "acme/widgets#2" {
            app.on_key(&store, KeyCode::Down).unwrap();
        }
        // Marks appear above it: the index moves, the target does not.
        let mark = Mark { name: "open".into(), text: "two things".into(), ..Default::default() };
        store.set_mark(crate::marks::DESK, &mark).unwrap();
        store.set_mark("group:chain", &Mark { name: "risk".into(), text: "x".into(), ..Default::default() }).unwrap();
        app.refresh(&store).unwrap();
        assert_eq!(name_of(&app), "acme/widgets#2");
        // Another tab and back: the row it was left on is selected again.
        app.on_key(&store, KeyCode::Right).unwrap();
        app.on_key(&store, KeyCode::Left).unwrap();
        assert_eq!(name_of(&app), "acme/widgets#2");
        // When the target is gone, the nearest row (the same place) takes over.
        let index = app.selected;
        store.remove_pr(&crate::model::PrRef::parse("acme/widgets#2").unwrap()).unwrap();
        app.refresh(&store).unwrap();
        assert_eq!(app.selected, index.min(app.rows.len() - 1));
    }

    #[test]
    fn the_walkthrough_selects_its_row_and_n_tells_the_agent_to_go_on() {
        let mut store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        // Without a tour, n does nothing.
        app.on_key(&store, KeyCode::Char('n')).unwrap();
        assert!(store.desk_msgs("desk:tour", 5).unwrap().is_empty());
        let shown = crate::tour::walkthrough(&mut store, 2, "2030-01-02T00:00:00Z").unwrap();
        let target = shown["selected"].as_str().unwrap().to_string();
        app.on_key(&store, KeyCode::Tab).unwrap();
        app.refresh(&store).unwrap();
        assert_eq!((app.tab, row_key(&app.rows[app.selected])), (Tab::Groups, target));
        assert!(app.rows.iter().any(|row| matches!(row, Row::Mark { mark, .. } if mark.name == "tour")), "the tour mark is on the board");
        app.on_key(&store, KeyCode::Char('n')).unwrap();
        let said = store.desk_msgs("desk:tour", 5).unwrap();
        assert_eq!((said[0].by.as_str(), said[0].text.as_str()), ("user", "next"));
    }

    #[test]
    fn the_typing_box_grows_with_the_text_and_keeps_the_newest_lines() {
        let store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Char('t')).unwrap();
        let screen_of = |app: &App| {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
            terminal.draw(|frame| draw(frame, app)).unwrap();
            let buffer = terminal.backend().buffer().clone();
            (0..buffer.area.height)
                .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol().to_string()).collect::<String>())
                .collect::<Vec<_>>()
        };
        let boxed = |lines: &[String]| lines.iter().filter(|line| line.contains("│") && line.contains("▏")).count();
        for character in "short".chars() {
            app.on_key(&store, KeyCode::Char(character)).unwrap();
        }
        let short = screen_of(&app);
        assert!(short.iter().any(|line| line.contains("to the agent about chain")), "{short:#?}");
        assert!(short.iter().any(|line| line.contains("⏎ send  esc cancel")), "{short:#?}");
        assert!(short.iter().any(|line| line.contains("short▏")));
        // A long message wraps inside the box, and the box takes more lines.
        let long = "word ".repeat(40);
        for character in long.chars() {
            app.on_key(&store, KeyCode::Char(character)).unwrap();
        }
        let grown = screen_of(&app);
        let rows = |lines: &[String]| lines.iter().filter(|line| line.contains("word")).count();
        assert!(rows(&grown) >= 3, "the text is on several lines: {grown:#?}");
        assert_eq!(boxed(&grown), 1, "the cursor ends the text");
        // Far more text than fits: the newest end stays in view, within half the column.
        for _ in 0..400 {
            for character in "tail ".chars() {
                app.on_key(&store, KeyCode::Char(character)).unwrap();
            }
        }
        let full = screen_of(&app);
        assert!(full.iter().any(|line| line.contains('▏')), "the cursor stays in view: {full:#?}");
        assert!(rows(&full) == 0, "the oldest words have scrolled out of the box");
    }

    #[test]
    fn the_footer_says_when_the_monitor_rests() {
        let store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        assert!(!screen(&app).contains("resting"));
        crate::rest::start(&store, Utc::now() + chrono::Duration::hours(3)).unwrap();
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("☾ resting until"), "{}", screen(&app));
        crate::rest::stop(&store).unwrap();
        app.refresh(&store).unwrap();
        assert!(!screen(&app).contains("resting"));
    }

    #[test]
    fn a_long_summary_on_the_board_is_read_to_its_last_line_and_a_new_selection_starts_at_the_top() {
        let store = sample_store();
        let text: String = (1..=30).map(|n| format!("summary line {n}\n")).collect();
        let mark = crate::marks::Mark { name: "summary".into(), text, at: "2030-01-01T00:00:00Z".into(), ..Default::default() };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        let shown = screen(&app);
        assert!(shown.contains("summary line 1") && !shown.contains("summary line 30"), "{shown}");
        for _ in 0..30 {
            app.on_key(&store, KeyCode::PageDown).unwrap();
        }
        let shown = screen(&app);
        assert!(shown.contains("summary line 30") && !shown.contains("summary line 1\n"), "{shown}");
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!(app.item_scroll, 0, "a new selection starts at the top");
    }

    fn with_long_summary() -> (Store, App) {
        let store = sample_store();
        let text: String = (1..=40).map(|n| format!("summary line {n}\n")).collect();
        let mark = crate::marks::Mark { name: "summary".into(), text, at: "2030-01-01T00:00:00Z".into(), ..Default::default() };
        store.set_mark("acme/widgets#1", &mark).unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        screen(&app);
        (store, app)
    }

    #[test]
    fn tab_goes_round_the_panes_and_the_focused_one_scrolls_by_line_and_page() {
        let (store, mut app) = with_long_summary();
        let order = |app: &App| (app.section, app.input.is_some());
        assert_eq!(order(&app), (Section::List, false));
        for expected in [(Section::Details, false), (Section::Conversation, false), (Section::Input, true), (Section::List, false)] {
            app.on_key(&store, KeyCode::Tab).unwrap();
            // Leaving the typing box by Tab drops what was typed.
            assert_eq!(order(&app), expected);
        }
        app.on_key(&store, KeyCode::BackTab).unwrap();
        assert_eq!(order(&app), (Section::Input, true));
        app.on_key(&store, KeyCode::BackTab).unwrap();
        assert_eq!(order(&app), (Section::Conversation, false));
        app.on_key(&store, KeyCode::BackTab).unwrap();
        assert_eq!(order(&app), (Section::Details, false));
        assert!(screen(&app).contains("DETAILS  ↑↓ scroll"), "the footer names the keys of the focused pane");
        // In the details a line, then a page (the height of the pane, as drawn).
        let before = app.item_scroll;
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!(app.item_scroll, before + 1);
        assert_eq!(app.selected, 1, "the selection did not move");
        screen(&app);
        let page = app.page(Section::Details);
        app.on_key(&store, KeyCode::PageDown).unwrap();
        assert_eq!(app.item_scroll, before + 1 + page);
        app.on_key(&store, KeyCode::Up).unwrap();
        assert_eq!(app.item_scroll, before + page);
        // Esc gives the keys back to the board, where the arrows move the selection again.
        app.on_key(&store, KeyCode::Esc).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!((app.section, app.selected), (Section::List, 2));
        assert_eq!(app.item_scroll, 0, "a new selection starts at the top");
    }

    #[test]
    fn a_corner_shows_where_the_text_is_when_it_overflows_and_nothing_when_it_fits() {
        let (store, mut app) = with_long_summary();
        let at_top = screen(&app);
        assert!(at_top.contains("▼ ") && at_top.contains("/4"), "{at_top}");
        assert!(!at_top.contains("▲"), "{at_top}");
        app.on_key(&store, KeyCode::Tab).unwrap();
        for _ in 0..10 {
            app.on_key(&store, KeyCode::PageDown).unwrap();
            screen(&app);
        }
        let at_end = screen(&app);
        assert!(at_end.contains("▲ ") && at_end.contains("summary line 40"), "{at_end}");
        // Short text: no corner, no scrollbar.
        app.on_key(&store, KeyCode::Esc).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        let short = screen(&app);
        assert!(!short.contains("▼ ") && !short.contains("▲ "), "{short}");
    }

    #[test]
    fn the_wheel_scrolls_the_pane_under_the_pointer_and_a_click_focuses_it_and_selects_a_row() {
        let (store, mut app) = with_long_summary();
        let areas = app.areas.get();
        let mouse =
            |kind: MouseEventKind, area: Rect| MouseEvent { kind, column: area.x + 3, row: area.y + 3, modifiers: KeyModifiers::empty() };
        app.on_mouse(&store, mouse(MouseEventKind::ScrollDown, areas.details)).unwrap();
        assert_eq!(app.item_scroll, 3);
        screen(&app);
        app.on_mouse(&store, mouse(MouseEventKind::ScrollUp, areas.details)).unwrap();
        assert_eq!(app.item_scroll, 0);
        // The wheel over the conversation scrolls the conversation, not the details.
        app.on_mouse(&store, mouse(MouseEventKind::ScrollUp, areas.conversation)).unwrap();
        assert_eq!(app.item_scroll, 0);
        // A click on the details gives them the keys; a click on a board row selects it.
        app.on_mouse(&store, mouse(MouseEventKind::Down(MouseButton::Left), areas.details)).unwrap();
        assert_eq!(app.section, Section::Details);
        let board = areas.board;
        let click_row = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: board.x + 3,
            row: board.y + 2 + 4,
            modifiers: KeyModifiers::empty(),
        };
        app.on_mouse(&store, click_row).unwrap();
        assert_eq!((app.section, app.selected), (Section::List, 4));
        // Nothing happens while typing.
        app.on_key(&store, KeyCode::Char('t')).unwrap();
        app.on_mouse(&store, mouse(MouseEventKind::ScrollDown, areas.details)).unwrap();
        assert_eq!(app.item_scroll, 0);
    }

    #[test]
    fn an_item_the_user_has_written_about_since_is_marked_as_possibly_out_of_date() {
        let store = sample_store();
        let item = crate::store::NewItem {
            kind: "decide".into(),
            title: "Merge now or wait?".into(),
            refs: vec!["acme/widgets#1".into()],
            ..Default::default()
        };
        store.add_item(&item, "2030-01-01T10:00:00Z").unwrap();
        let mut app = App::new();
        app.pane = Pane::Inbox;
        app.refresh(&store).unwrap();
        assert!(!screen(&app).contains("may be out of date"));
        store.add_desk_msg("acme/widgets#1", "user", "shorter test locally", "2030-01-01T11:00:00Z").unwrap();
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("may be out of date"), "{}", screen(&app));
    }

    #[test]
    fn work_shows_as_a_row_with_its_branch_jobs_and_age_and_has_its_own_details() {
        let store = sample_store();
        let change = crate::work::Change {
            title: Some("Move the controllers".into()),
            branch: Some("feat/controllers".into()),
            group: Some("chain".into()),
            jobs: vec![crate::work::parse_job("51405:running").unwrap()],
            ..Default::default()
        };
        store.set_work("s1", &change, &now()).unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        let shown = screen(&app);
        assert!(
            shown.contains("⚙ Move the controllers") && shown.contains("feat/controllers") && shown.contains("job 51405 running"),
            "{shown}"
        );
        let at = app.rows.iter().position(|row| matches!(row, Row::Work { .. })).unwrap();
        app.select(at);
        app.refresh(&store).unwrap();
        let text: String = app.details.iter().map(|line| line.to_string()).collect::<Vec<_>>().join("\n");
        assert!(text.contains("branch: feat/controllers") && text.contains("job 51405") && text.contains("running"), "{text}");
        // The selection stays on it across a refresh.
        app.refresh(&store).unwrap();
        assert_eq!(app.selected, at);
    }

    #[test]
    fn a_long_multi_paragraph_reply_can_be_scrolled_to_its_last_line() {
        let store = sample_store();
        let paragraphs: Vec<String> = (1..=6)
            .map(|n| format!("Paragraph {n}: the cache is invalidated when the configuration changes, which is why the second run is slower than the first one."))
            .collect();
        let reply = format!(
            "{}\n\n- first bullet point of the answer\n- second bullet point of the answer\n\nEND-OF-REPLY",
            paragraphs.join("\n\n")
        );
        store.add_desk_msg("acme/widgets#1", "agent", &reply, "2030-01-01T10:00:00Z").unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        // Narrow and short panes make the wrapping worse: try more than one size.
        for (width, height) in [(120u16, 20u16), (90, 24), (70, 30)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            app.conversation_scroll = 0;
            terminal.draw(|frame| draw(frame, &app)).unwrap();
            let end = |app: &App| {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal.draw(|frame| draw(frame, app)).unwrap();
                let buffer = terminal.backend().buffer().clone();
                (0..buffer.area.height)
                    .map(|y| (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect::<String>())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            // At the newest line the end is in view; scrolled back to the oldest, the first line is.
            assert!(end(&app).contains("END-OF-REPLY"), "{width}x{height}: {}", end(&app));
            app.on_key(&store, KeyCode::Tab).unwrap();
            app.on_key(&store, KeyCode::Tab).unwrap();
            for _ in 0..40 {
                app.on_key(&store, KeyCode::PageUp).unwrap();
                end(&app);
            }
            assert!(end(&app).contains("agent: Paragraph"), "{width}x{height}: the oldest line is reachable: {}", end(&app));
            app.on_key(&store, KeyCode::Esc).unwrap();
        }
    }

    #[test]
    fn a_long_draft_in_the_inbox_is_read_in_full_by_scrolling() {
        let store = sample_store();
        let long: String = (1..=60).map(|n| format!("line {n} of the draft\n")).collect();
        let item = crate::store::NewItem {
            kind: "approve_post".to_string(),
            title: "Post to the thread?".to_string(),
            body: long,
            refs: vec!["acme/widgets#1".to_string()],
            options: vec!["post".to_string()],
            ..crate::store::NewItem::default()
        };
        store.add_item(&item, "2030-01-01T00:00:00Z").unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.pane = Pane::Inbox;
        app.refresh(&store).unwrap();
        let shown = screen(&app);
        assert!(shown.contains("line 1 of the draft") && !shown.contains("line 60 of the draft"), "{shown}");
        for _ in 0..40 {
            app.on_key(&store, KeyCode::PageDown).unwrap();
        }
        let shown = screen(&app);
        assert!(
            shown.contains("line 60 of the draft") && !shown.contains("line 1 of the draft"),
            "the end is reachable, not past it: {shown}"
        );
        app.on_key(&store, KeyCode::PageUp).unwrap();
        assert!(app.item_scroll < 200);
    }

    #[test]
    fn wrapping_cuts_by_columns_and_ends_with_the_cursor() {
        assert_eq!(wrap_input("abcdef", 4), ["abcd", "ef▏"]);
        assert_eq!(wrap_input("", 4), ["▏"]);
        assert_eq!(wrap_input("日本語", 4), ["日本", "語▏"]);
    }

    #[test]
    fn the_inbox_selection_stays_on_its_item() {
        let store = sample_store();
        for title in ["first", "second"] {
            store.add_item(&crate::store::NewItem { kind: "fyi".into(), title: title.into(), ..Default::default() }, "t").unwrap();
        }
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Char('i')).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        let id = app.items[app.item_selected].id;
        // An older item is answered away above it: the index moves, the item does not.
        store.answer_item(app.items[0].id, "ok", "inbox", "t").unwrap();
        store.close_item(app.items[0].id, "done", "t").unwrap();
        app.refresh(&store).unwrap();
        assert_eq!(app.items[app.item_selected].id, id);
    }

    #[test]
    fn a_task_with_a_session_spins_yellow_until_read_and_cyan_while_worked_on() {
        let mut store = sample_store();
        let pr = crate::model::PrRef::parse("acme/widgets#3").unwrap();
        store.register_session("dev-id", "developer", "/work/widgets", "", "t").unwrap();
        store.set_owner(&pr, "dev-id").unwrap();
        store.add_task("fix", "acme/widgets#3", crate::sessions::MONITOR, "dev-id", "Fix the failing check.", "t").unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        let colour_of_row = |app: &App| {
            let row = app.rows.iter().find_map(|row| match row {
                Row::Pr(item) if item.pr == pr => Some(pr_line(item)),
                _ => None,
            });
            let first = row.expect("the row is on the board").spans[0].clone();
            assert!(SPINNER.contains(&first.content.trim()), "{first:?}");
            first.style.fg
        };
        assert_eq!(colour_of_row(&app), Some(Color::Yellow));
        store.take_messages("dev-id", "t").unwrap();
        app.refresh(&store).unwrap();
        assert_eq!(colour_of_row(&app), Some(Color::Cyan));
    }

    #[test]
    fn the_selection_shows_the_agents_summary_and_its_own_conversation() {
        let mut store = sample_store();
        let summary = Mark { name: SUMMARY.into(), text: "Waits for the reviewer's second look.".into(), ..Default::default() };
        store.set_mark("acme/widgets#1", &summary).unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        app.on_key(&store, KeyCode::Down).unwrap();
        for key in [KeyCode::Char('t'), KeyCode::Char('p'), KeyCode::Char('i'), KeyCode::Char('n'), KeyCode::Char('g'), KeyCode::Enter] {
            app.on_key(&store, key).unwrap();
        }
        let text = screen(&app);
        // The summary is the details and no tag on the row; the typed line waits for the agent.
        assert!(text.contains("Waits for the reviewer's second look.") && !text.contains("[summary]"), "{text}");
        assert!(text.contains("you: ping") && text.contains("(not read yet)"), "{text}");
        let changes =
            crate::tools::call(&mut store, &crate::config::Config::default(), "monitor", "get_changes", &serde_json::json!({})).unwrap();
        assert_eq!(changes["user_on_the_desk"][0], serde_json::json!({ "about": "acme/widgets#1", "text": "ping" }));
        // Read and not answered yet: the agent shows it is at work.
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("✻ "));
        crate::tools::call(
            &mut store,
            &crate::config::Config::default(),
            "monitor",
            "say",
            &serde_json::json!({ "about": "acme/widgets#1", "text": "Pinged the reviewer." }),
        )
        .unwrap();
        app.refresh(&store).unwrap();
        let text = screen(&app);
        assert!(text.contains("agent: Pinged the reviewer.") && !text.contains("(not read yet)"), "{text}");
        // [ scrolls the conversation back; a new selection starts at its newest line.
        app.on_key(&store, KeyCode::Tab).unwrap();
        app.on_key(&store, KeyCode::Tab).unwrap();
        assert_eq!(app.section, Section::Conversation);
        app.on_key(&store, KeyCode::Up).unwrap();
        assert!(app.conversation_scroll <= 1);
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!(app.conversation_scroll, 0);
        app.on_key(&store, KeyCode::Up).unwrap();
        app.on_key(&store, KeyCode::BackTab).unwrap();
        app.on_key(&store, KeyCode::BackTab).unwrap();
        assert_eq!(app.section, Section::List);
        // Another pull request has its own conversation.
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!(app.conversation_scroll, 0);
        assert!(!screen(&app).contains("Pinged the reviewer."));
        // A mark on the desk has its own conversation too.
        store.set_mark(crate::marks::DESK, &Mark { name: "today".into(), text: "Two reviews wait.".into(), ..Default::default() }).unwrap();
        app.refresh(&store).unwrap();
        app.select(0);
        app.refresh(&store).unwrap();
        for key in [KeyCode::Char('t'), KeyCode::Char('o'), KeyCode::Char('k'), KeyCode::Enter] {
            app.on_key(&store, key).unwrap();
        }
        let changes =
            crate::tools::call(&mut store, &crate::config::Config::default(), "monitor", "get_changes", &serde_json::json!({})).unwrap();
        assert_eq!(changes["user_on_the_desk"][0], serde_json::json!({ "about": "desk:today", "text": "ok" }));
    }

    #[test]
    fn a_merge_go_reaches_the_monitor_and_the_merge_shows_in_purple() {
        let mut store = sample_store();
        let noon = chrono::DateTime::parse_from_rfc3339("2030-01-02T04:00:00Z").unwrap();
        crate::merge::after_poll(&store, &crate::config::Merge::default(), noon.with_timezone(&Utc), noon.with_timezone(&chrono::Local))
            .unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("MERGE   Merge widgets#1?"), "{}", screen(&app));
        app.on_key(&store, KeyCode::Char('i')).unwrap();
        app.on_key(&store, KeyCode::Char('1')).unwrap();
        // The answer is for the monitor: it is not closed by the desk.
        let answers = store.take_answers().unwrap();
        assert_eq!((answers[0].answer.as_str(), answers[0].action.contains("\"head\":\"abc\"")), ("go", true));
        let config = crate::config::Config::default();
        crate::tools::call(&mut store, &config, "monitor", "mark_merging", &serde_json::json!({ "pr": "acme/widgets#1" })).unwrap();
        crate::tools::call(
            &mut store,
            &config,
            "monitor",
            "review_points",
            &serde_json::json!({ "pr": "acme/widgets#3", "add": [{ "text": "No test." }] }),
        )
        .unwrap();
        app.refresh(&store).unwrap();
        let text = screen(&app);
        assert!(text.contains("◐ ? widgets#1"), "{text}");
        assert!(text.contains("widgets#3      ▲1"), "{text}");
    }

    #[test]
    fn a_typed_answer_is_stored_word_for_word() {
        let store = sample_store();
        let id = add_item(&store, "decide", "Which first?", &["group:chain"]);
        let mut app = App::new();
        app.refresh(&store).unwrap();
        for key in [
            KeyCode::Char('i'),
            KeyCode::Char('t'),
            KeyCode::Char('q'),
            KeyCode::Char('1'),
            KeyCode::Char('x'),
            KeyCode::Backspace,
            KeyCode::Enter,
        ] {
            assert!(app.on_key(&store, key).unwrap());
        }
        // While typing, `q`, digits and `x` are text, not commands.
        assert_eq!(store.item(id).unwrap().unwrap().answer, "q1");
    }

    #[test]
    fn the_selection_is_shared_with_the_chat() {
        let store = sample_store();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        assert_eq!(store.meta("focus").unwrap().as_deref(), Some("group:chain"));
        app.on_key(&store, KeyCode::Down).unwrap();
        assert_eq!(store.meta("focus").unwrap().as_deref(), Some("acme/widgets#1"));
    }

    #[test]
    fn a_pull_request_selected_for_a_moment_has_its_news_seen() {
        let mut store = sample_store();
        let mut newer = crate::github::tests::snapshot("def", "MERGEABLE", "SUCCESS");
        newer.pr.number = 5;
        newer.author = "dev".to_string();
        crate::poller::apply(&mut store, &[newer], "dev", "2030-01-02T05:00:00Z").unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("•2"), "{}", screen(&app));
        // Passing over it does not count; staying on it for a moment does.
        app.select(app.rows.len() - 1);
        app.refresh(&store).unwrap();
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("•2"));
        app.focus_since = Instant::now() - SEEN_AFTER;
        app.refresh(&store).unwrap();
        app.refresh(&store).unwrap();
        assert!(!screen(&app).contains("•2"));
    }
}
