//! The desk on screen: tabs of pull requests on the left, details of the selection on the right.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::Frame;

use crate::status::{Light, Turn, Waiting};
use crate::store::{Store, MERGE_MODES};
use crate::view::{local_time, short, Board, PrItem, Row, Tab};

const PURPLE: Color = Color::Rgb(163, 113, 247);
/// How often the screen re-reads the store.
const REFRESH: Duration = Duration::from_secs(2);

/// The symbol and colour of a light.
pub fn light_span(light: Light) -> Span<'static> {
    let (symbol, style) = match light {
        Light::Merged => ("●", Style::new().fg(PURPLE)),
        Light::Closed => ("✖", Style::new().fg(Color::Red).add_modifier(Modifier::DIM)),
        Light::Unknown => ("?", Style::new().fg(Color::DarkGray)),
        Light::Draft => ("○", Style::new().fg(Color::Gray)),
        Light::Healthy => ("●", Style::new().fg(Color::Green)),
        Light::Ready => ("✔", Style::new().fg(Color::LightGreen).add_modifier(Modifier::BOLD)),
        Light::Pending => ("●", Style::new().fg(Color::Yellow)),
        Light::Failing => ("●", Style::new().fg(Color::Red)),
    };
    Span::styled(symbol, style)
}

fn waiting_span(waiting: Waiting) -> Span<'static> {
    let arrow = match waiting.turn {
        Turn::Ours => "←",
        Turn::Theirs => "→",
    };
    let style = match (waiting.is_stale(), waiting.turn) {
        (true, Turn::Ours) => Style::new().fg(Color::Red),
        (true, Turn::Theirs) => Style::new().fg(Color::Yellow),
        (false, _) => Style::new().fg(Color::DarkGray),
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

fn pr_line(item: &PrItem) -> Line<'static> {
    let mut spans = vec![Span::raw("  "), light_span(item.light), Span::raw(" "), mode_span(&item.merge_mode), Span::raw(" ")];
    spans.push(Span::styled(format!("{:<14}", short(&item.pr)), Style::new().add_modifier(Modifier::BOLD)));
    spans.push(news_span(item.news));
    if let Some(waiting) = item.waiting.filter(|waiting| waiting.is_stale() && item.light != Light::Ready) {
        spans.push(waiting_span(waiting));
    }
    spans.push(Span::raw(format!("  {}", item.title)));
    Line::from(spans)
}

fn row_line(row: &Row) -> Line<'static> {
    match row {
        Row::Group { name, light, members, news, stale, collapsed, .. } => {
            let mut spans = vec![
                Span::raw(if *collapsed { "▸ " } else { "▾ " }),
                light_span(*light),
                Span::styled(format!(" {name}"), Style::new().add_modifier(Modifier::BOLD)),
                Span::styled(format!(" {members}"), Style::new().fg(Color::DarkGray)),
                news_span(*news),
            ];
            if *stale > 0 {
                spans.push(Span::styled(format!(" ◷{stale}"), Style::new().fg(Color::Yellow)));
            }
            Line::from(spans)
        }
        Row::Pr(item) => pr_line(item),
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

/// What the user is looking at.
pub struct App {
    pub tab: Tab,
    pub selected: usize,
    pub collapsed: HashSet<String>,
    pub rows: Vec<Row>,
    /// Lines of the details pane for the selected row.
    pub details: Vec<Line<'static>>,
    pub last_poll: String,
}

impl App {
    pub fn new() -> Self {
        Self { tab: Tab::Groups, selected: 0, collapsed: HashSet::new(), rows: Vec::new(), details: Vec::new(), last_poll: String::new() }
    }

    /// Reads the store again and keeps the selection on a valid row.
    pub fn refresh(&mut self, store: &Store) -> Result<()> {
        let board = Board::load(store, Utc::now())?;
        self.rows = board.rows(store, self.tab, &self.collapsed)?;
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.details = match self.rows.get(self.selected) {
            Some(Row::Pr(item)) => details(store, item)?,
            _ => Vec::new(),
        };
        self.last_poll = store.meta("last_poll")?.unwrap_or_default();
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
        match key {
            KeyCode::Char('q') => return Ok(false),
            KeyCode::Down | KeyCode::Char('j') => self.selected = (self.selected + 1).min(self.rows.len().saturating_sub(1)),
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => self.switch(1),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => self.switch(Tab::ALL.len() - 1),
            KeyCode::Char(digit @ '1'..='4') => {
                self.tab = Tab::ALL[digit as usize - '1' as usize];
                self.selected = 0;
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

    fn switch(&mut self, step: usize) {
        let current = Tab::ALL.iter().position(|tab| *tab == self.tab).unwrap_or(0);
        self.tab = Tab::ALL[(current + step) % Tab::ALL.len()];
        self.selected = 0;
    }
}

fn details(store: &Store, item: &PrItem) -> Result<Vec<Line<'static>>> {
    let dim = Style::new().fg(Color::DarkGray);
    let mut lines = vec![
        Line::from(vec![light_span(item.light), Span::styled(format!(" {}", item.pr), Style::new().add_modifier(Modifier::BOLD))]),
        Line::from(item.title.clone()),
        Line::from(Span::styled(item.url.clone(), dim)),
        Line::from(vec![Span::styled("by ", dim), Span::raw(item.author.clone()), Span::styled("   merge ", dim), Span::raw(item.merge_mode.clone())]),
    ];
    if !item.blockers.is_empty() {
        lines.push(Line::from(vec![Span::styled("not ready: ", dim), Span::styled(item.blockers.join(", "), Style::new().fg(Color::Yellow))]));
    }
    if let Some(waiting) = item.waiting {
        let whose = match waiting.turn {
            Turn::Ours => "our turn",
            Turn::Theirs => "their turn",
        };
        lines.push(Line::from(vec![Span::styled("waiting: ", dim), Span::raw(format!("{whose} for {}", waiting.age()))]));
    }
    let failed: Vec<String> = store.checks(item.id)?.into_iter().filter(|check| check.failed()).map(|check| check.name).collect();
    if !failed.is_empty() {
        lines.push(Line::from(vec![Span::styled("failed: ", dim), Span::styled(failed.join(", "), Style::new().fg(Color::Red))]));
    }
    lines.push(Line::from(""));
    for event in store.pr_events(item.id, 30)? {
        let seen = event.seen_by_user || event.own;
        lines.push(row_line(&Row::Event { pr: event.pr, kind: event.kind, actor: event.actor, summary: event.summary, at: event.at, seen }));
    }
    Ok(lines)
}

pub fn draw(frame: &mut Frame, app: &App) {
    let [body, footer] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(frame.area());
    let [left, right] = Layout::horizontal([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(body);
    draw_board(frame, app, left);
    let title = match app.rows.get(app.selected) {
        Some(Row::Pr(item)) => format!(" {} ", short(&item.pr)),
        _ => " Details ".to_string(),
    };
    let details = Paragraph::new(app.details.clone()).wrap(Wrap { trim: false }).block(Block::new().borders(Borders::ALL).title(title));
    frame.render_widget(details, right);
    let poll = if app.last_poll.is_empty() { "never".to_string() } else { local_time(&app.last_poll) };
    let help = format!(" ↑↓ move  ←→ tab  ⏎ open/seen  m merge mode  q quit    last poll {poll}");
    frame.render_widget(Paragraph::new(help).style(Style::new().fg(Color::DarkGray)), footer);
}

fn draw_board(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::new().borders(Borders::ALL).title(" bantou ");
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let [tabs_area, list_area] = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(inner);
    let tabs = Tabs::new(Tab::ALL.iter().map(|tab| tab.title()))
        .select(Tab::ALL.iter().position(|tab| *tab == app.tab))
        .highlight_style(Style::new().fg(Color::Black).bg(Color::Cyan));
    frame.render_widget(tabs, tabs_area);
    let list = List::new(app.rows.iter().map(|row| ListItem::new(row_line(row))))
        .highlight_style(Style::new().bg(Color::Rgb(40, 44, 52)))
        .highlight_symbol("▌");
    let mut state = ListState::default().with_selected(if app.rows.is_empty() { None } else { Some(app.selected) });
    frame.render_stateful_widget(list, list_area, &mut state);
}

/// Runs the desk until the user quits.
pub fn run(store: &Store) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = run_loop(&mut terminal, store);
    ratatui::restore();
    result
}

fn run_loop(terminal: &mut ratatui::DefaultTerminal, store: &Store) -> Result<()> {
    let mut app = App::new();
    app.refresh(store)?;
    let mut refreshed = Instant::now();
    loop {
        terminal.draw(|frame| draw(frame, &app))?;
        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                if key.kind == KeyEventKind::Press && !app.on_key(store, key.code)? {
                    return Ok(());
                }
            }
        }
        if refreshed.elapsed() >= REFRESH {
            app.refresh(store)?;
            refreshed = Instant::now();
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
        assert!(app.details.iter().any(|line| line.to_string().contains("acme/widgets#1")));
        app.on_key(&store, KeyCode::Char('2')).unwrap();
        assert_eq!(app.tab, Tab::Review);
        assert!(screen(&app).contains("widgets#4"));
        assert!(!app.on_key(&store, KeyCode::Char('q')).unwrap());
    }

    #[test]
    fn opening_a_pull_request_clears_its_news() {
        let mut store = sample_store();
        let mut newer = crate::github::tests::snapshot("def", "MERGEABLE", "SUCCESS");
        newer.pr.number = 5;
        newer.author = "dev".to_string();
        crate::poller::apply(&mut store, &[newer], "dev", "2030-01-02T05:00:00Z").unwrap();
        let mut app = App::new();
        app.refresh(&store).unwrap();
        assert!(screen(&app).contains("•2"), "{}", screen(&app));
        app.selected = app.rows.len() - 1;
        app.on_key(&store, KeyCode::Enter).unwrap();
        assert!(!screen(&app).contains("•2"));
    }
}
