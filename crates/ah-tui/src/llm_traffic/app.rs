// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal LLM traffic view's state (`specs/LLM-Traffic-Visualizer.md`
//! § "Terminal UI and command").
//!
//! [`TrafficApp`] is pure: keys and data go in, [`AppCommand`]s come out for
//! the run loop to carry out against a [`super::TrafficSource`] (fetch a
//! detail, search the bodies, open a URL). That keeps every behaviour testable
//! without a terminal or a server.

use std::collections::{HashMap, HashSet};

use ah_l10n::{Msg, t, tn};
use ah_llm_traffic::{
    BlockKind, CapNotice, ExchangeDetail, ExchangeState, ExchangeSummary, ThreadKind,
    TrafficFilter, TrafficLinks, TrafficList, TrafficThread, TrafficUpdate,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::l10n::tr;

/// Which pane has the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The exchange list.
    List,
    /// The detail pane.
    Detail,
}

/// The detail pane's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    /// The parsed request and response.
    Conversation,
    /// The request's headers and raw body.
    Request,
    /// The response's headers and raw body.
    Response,
    /// Times, account and route.
    Timing,
    /// The terminal recording at the exchange's start.
    Terminal,
}

impl Tab {
    /// Every tab, in key order (`1`–`4`).
    pub const ALL: [Tab; 5] = [
        Tab::Conversation,
        Tab::Request,
        Tab::Response,
        Tab::Timing,
        Tab::Terminal,
    ];

    /// The tab's title.
    pub fn title(self) -> String {
        tr(&match self {
            Tab::Conversation => t!("Conversation"),
            Tab::Request => t!("Request"),
            Tab::Response => response_word(),
            Tab::Timing => t!("Timing"),
            Tab::Terminal => t!("Terminal"),
        })
    }
}

/// `Response`, the response tab's title and the conversation tab's response
/// header.
fn response_word() -> Msg {
    crate::l10n::msg::tui::llm_traffic_response()
}

/// What the run loop must do after a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppCommand {
    /// Search the bodies for this text (server-side or in the view).
    Search(String),
    /// Open this URL in the browser.
    Open(String),
    /// Leave.
    Quit,
}

/// One collapsible section of the conversation tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    /// Stable key within an exchange (`system`, `tools`, `m3b0`, `r1`, …).
    pub key: String,
    /// The header line.
    pub title: String,
    /// The body lines, shown when expanded.
    pub lines: Vec<String>,
    /// Whether it starts collapsed.
    pub collapsed_by_default: bool,
}

/// A block's header: its message's role (the provider's own word, `user`,
/// `assistant`) and what the block holds.
fn block_title(role: &str, kind: BlockKind, tool: Option<&str>) -> String {
    tr(&match kind {
        BlockKind::Text => t!(
            "{$role} · text",
            comment = "role is the API's word: user, assistant."
        ),
        BlockKind::Thinking => {
            t!(
                "{$role} · thinking",
                comment = "role is the API's word: user, assistant."
            )
        }
        BlockKind::ToolUse => t!(
            "{$role} · tool call {$tool}",
            tool = tool.unwrap_or("?"),
            comment = "role is the API's word: user, assistant; tool is a tool's name."
        ),
        BlockKind::ToolResult => t!(
            "{$role} · tool result {$tool}",
            tool = tool.unwrap_or(""),
            comment = "role is the API's word: user, assistant; tool is a tool's name."
        ),
        BlockKind::Image => t!(
            "{$role} · image",
            comment = "role is the API's word: user, assistant."
        ),
        BlockKind::Other => t!(
            "{$role} · other",
            comment = "role is the API's word: user, assistant."
        ),
    })
}

fn pretty_json(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| serde_json::to_string_pretty(&value).ok())
        .unwrap_or_else(|| text.to_string())
}

fn block_lines(block: &ah_llm_traffic::Block) -> Vec<String> {
    let mut text = match block.kind {
        BlockKind::ToolUse => pretty_json(block.input.as_deref().unwrap_or_default()),
        BlockKind::Other => pretty_json(block.raw.as_deref().unwrap_or_default()),
        _ => block.text.clone().unwrap_or_default(),
    };
    if block.kind == BlockKind::ToolResult {
        if let Some(id) = &block.tool_id {
            let header = if block.is_error {
                tr(&t!(
                    "[{$call}, error]",
                    call = id.to_string(),
                    comment = "call is a tool call's id."
                ))
            } else {
                format!("[{id}]")
            };
            text = format!("{header}\n{text}");
        }
    } else if block.kind == BlockKind::ToolUse {
        if let Some(id) = &block.tool_id {
            text = format!("[{id}]\n{text}");
        }
    }
    text.lines().map(str::to_string).collect()
}

/// The conversation tab's sections for one exchange.
pub fn conversation_sections(detail: &ExchangeDetail) -> Vec<Section> {
    let mut sections = Vec::new();
    let Some(conversation) = &detail.conversation else {
        sections.push(Section {
            key: "none".to_string(),
            title: match detail.summary.bodies {
                ah_llm_traffic::BodiesState::Absent => {
                    tr(&t!("No bodies: traffic capture was off for this session"))
                }
                _ => tr(&t!("The request has no parsable body")),
            },
            lines: Vec::new(),
            collapsed_by_default: false,
        });
        return sections;
    };
    if let Some(error) = &conversation.parse_error {
        sections.push(Section {
            key: "parse".to_string(),
            title: tr(&t!(
                "Request not parsed: {$error} (see the Request tab)",
                error = error.to_string()
            )),
            lines: Vec::new(),
            collapsed_by_default: false,
        });
    }
    if !conversation.system.is_empty() {
        let text = ah_llm_traffic::parse::blocks_text(&conversation.system);
        sections.push(Section {
            key: "system".to_string(),
            // English keeps one form, as it did before localization.
            title: tr(&tn!(
                "System prompt ({$count} chars)",
                "System prompt ({$count} chars)",
                count = text.chars().count()
            )),
            lines: text.lines().map(str::to_string).collect(),
            collapsed_by_default: true,
        });
    }
    if !conversation.tools.is_empty() {
        sections.push(Section {
            key: "tools".to_string(),
            title: tr(&t!("Tools ({$count})", count = conversation.tools.len())),
            lines: conversation
                .tools
                .iter()
                .map(|tool| match &tool.description {
                    Some(description) => format!(
                        "{} — {}",
                        tool.name,
                        description.lines().next().unwrap_or_default()
                    ),
                    None => tool.name.clone(),
                })
                .collect(),
            collapsed_by_default: true,
        });
    }
    let messages = &conversation.messages;
    let earlier = messages.len().saturating_sub(2);
    if earlier > 0 {
        let mut lines = Vec::new();
        for message in &messages[..earlier] {
            for block in &message.blocks {
                let first = block_lines(block).into_iter().next().unwrap_or_default();
                lines.push(format!(
                    "{}: {}",
                    block_title(&message.role, block.kind, block.tool_name.as_deref()),
                    first
                ));
            }
        }
        sections.push(Section {
            key: "earlier".to_string(),
            // English keeps one form, as it did before localization.
            title: tr(&tn!(
                "{$count} earlier messages",
                "{$count} earlier messages",
                count = earlier
            )),
            lines,
            collapsed_by_default: true,
        });
    }
    for (index, message) in messages.iter().enumerate().skip(earlier) {
        for (block_index, block) in message.blocks.iter().enumerate() {
            sections.push(Section {
                key: format!("m{index}b{block_index}"),
                title: block_title(&message.role, block.kind, block.tool_name.as_deref()),
                lines: block_lines(block),
                collapsed_by_default: false,
            });
        }
    }
    if let Some(response) = &detail.response_content {
        let mut facts = Vec::new();
        if let Some(reason) = &response.stop_reason {
            facts.push(tr(&t!("stop: {$reason}", reason = reason.to_string())));
        }
        if let Some(error) = &response.error {
            facts.push(tr(&t!("error: {$error}", error = error.to_string())));
        }
        if let Some(error) = &response.parse_error {
            facts.push(tr(&t!("not parsed: {$error}", error = error.to_string())));
        }
        if response.event_count > 0 {
            // English keeps one form, as it did before localization.
            facts.push(tr(&tn!(
                "{$count} stream events",
                "{$count} stream events",
                count = response.event_count
            )));
        }
        sections.push(Section {
            key: "response".to_string(),
            title: format!("── {} {}", tr(&response_word()), facts.join(" · ")),
            lines: Vec::new(),
            collapsed_by_default: false,
        });
        for (index, block) in response.blocks.iter().enumerate() {
            sections.push(Section {
                key: format!("r{index}"),
                title: block_title("assistant", block.kind, block.tool_name.as_deref()),
                lines: block_lines(block),
                collapsed_by_default: false,
            });
        }
    }
    sections
}

/// The raw lines of a part tab; `missing` is what it says when the part
/// was not captured.
pub fn part_lines(part: Option<&ah_llm_traffic::PartView>, missing: Msg) -> Vec<String> {
    let Some(part) = part else {
        return vec![tr(&missing)];
    };
    let mut lines: Vec<String> =
        part.headers.iter().map(|(name, value)| format!("{name}: {value}")).collect();
    if !part.missing_chunks.is_empty() {
        lines.push(tr(&t!(
            "[missing chunks {$chunks}]",
            chunks = format!("{:?}", part.missing_chunks)
        )));
    }
    if part.incomplete {
        lines.push(tr(&t!("[incomplete: the exchange broke off]")));
    }
    lines.push(String::new());
    lines.extend(pretty_json(&part.body).lines().map(str::to_string));
    lines
}

/// The terminal view's state.
#[derive(Debug, Clone)]
pub struct TrafficApp {
    /// The session.
    pub session_id: String,
    /// Whether bodies were captured.
    pub captured: bool,
    /// The cap notice.
    pub cap: Option<CapNotice>,
    /// Links to the WebUI.
    pub links: TrafficLinks,
    /// Every exchange, in time order.
    pub all: Vec<ExchangeSummary>,
    /// Every thread.
    pub threads: Vec<TrafficThread>,
    /// The filter (its `q` is applied through [`Self::q_matches`]).
    pub filter: TrafficFilter,
    /// Ids whose bodies matched the search, when one is active.
    pub q_matches: Option<HashSet<String>>,
    /// The exchanges that existed when the search ran.
    pub q_searched: HashSet<String>,
    /// The selected exchange.
    pub selected: Option<String>,
    /// Keep the newest exchange selected as new ones arrive.
    pub follow: bool,
    /// Which pane has the keyboard.
    pub focus: Focus,
    /// The detail tab.
    pub tab: Tab,
    /// Fetched details, by id.
    pub details: HashMap<String, ExchangeDetail>,
    /// The terminal at each exchange's start, read for the Terminal tab:
    /// its lines, or why it could not be read.
    pub terminals: HashMap<String, Result<Vec<String>, String>>,
    /// Sections toggled away from their default, by (exchange, section key).
    pub toggled: HashSet<(String, String)>,
    /// The section under the cursor in the conversation tab.
    pub section_cursor: usize,
    /// The scroll offset of the raw tabs, in lines.
    pub scroll: usize,
    /// The search being typed, when the search line is open.
    pub input: Option<String>,
    /// A one-line message for the status bar.
    pub status: String,
    /// Whether the stream is live.
    pub live: bool,
    /// Offset used to show times (UTC in tests, local otherwise).
    pub utc_offset: chrono::FixedOffset,
}

impl TrafficApp {
    /// A view of `list`.
    pub fn new(list: TrafficList, live: bool, utc_offset: chrono::FixedOffset) -> Self {
        let mut app = Self {
            session_id: list.session_id.clone(),
            captured: list.captured,
            cap: list.cap_reached.clone(),
            links: list.links.clone(),
            all: Vec::new(),
            threads: Vec::new(),
            filter: TrafficFilter::default(),
            q_matches: None,
            q_searched: HashSet::new(),
            selected: None,
            follow: live,
            focus: Focus::List,
            tab: Tab::Conversation,
            details: HashMap::new(),
            terminals: HashMap::new(),
            toggled: HashSet::new(),
            section_cursor: 0,
            scroll: 0,
            input: None,
            status: String::new(),
            live,
            utc_offset,
        };
        app.replace(list);
        app
    }

    /// Replace the whole data set (a fresh snapshot after a reconnect).
    pub fn replace(&mut self, list: TrafficList) {
        self.captured = list.captured;
        self.cap = list.cap_reached;
        self.links = list.links;
        self.threads = list.threads;
        self.all = list.exchanges;
        self.sort();
        self.details.clear();
        self.terminals.clear();
        self.reselect();
    }

    fn sort(&mut self) {
        self.all
            .sort_by_key(|summary| (summary.started_at_ms.unwrap_or(0), summary.seq));
    }

    /// Apply live updates; whether anything changed.
    pub fn apply(&mut self, updates: Vec<TrafficUpdate>) -> bool {
        let changed = !updates.is_empty();
        for update in updates {
            match update {
                TrafficUpdate::Exchange(summary) => {
                    self.details.remove(&summary.id);
                    match self.all.iter_mut().find(|existing| existing.id == summary.id) {
                        Some(existing) => *existing = *summary,
                        None => self.all.push(*summary),
                    }
                }
                TrafficUpdate::Threads(threads) => self.threads = threads,
                TrafficUpdate::CapReached(cap) => self.cap = Some(cap),
            }
        }
        if changed {
            self.sort();
            if self.follow {
                let last = self.visible().last().map(|summary| summary.id.clone());
                self.select(last);
            }
            self.reselect();
        }
        changed
    }

    /// The thread an exchange belongs to.
    pub fn thread_of(&self, summary: &ExchangeSummary) -> Option<&TrafficThread> {
        self.threads.iter().find(|thread| thread.id == summary.thread_id)
    }

    /// The exchanges the filter keeps, in time order.
    pub fn visible(&self) -> Vec<&ExchangeSummary> {
        let without_q = TrafficFilter {
            q: None,
            ..self.filter.clone()
        };
        self.all
            .iter()
            .filter(|summary| without_q.matches(summary, &self.threads, None))
            .filter(|summary| {
                let Some(q) = &self.filter.q else {
                    return true;
                };
                match &self.q_matches {
                    // The search covered every exchange known when it ran.
                    Some(ids) if self.q_searched.contains(&summary.id) => ids.contains(&summary.id),
                    // One that arrived after it (or before its answer) is
                    // matched on its summary.
                    _ => TrafficFilter {
                        q: Some(q.clone()),
                        ..TrafficFilter::everything()
                    }
                    .matches(summary, &self.threads, None),
                }
            })
            .collect()
    }

    /// The selected exchange's position among the visible ones.
    pub fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_deref()?;
        self.visible().iter().position(|summary| summary.id == selected)
    }

    /// The selected summary.
    pub fn selected_summary(&self) -> Option<&ExchangeSummary> {
        let selected = self.selected.as_deref()?;
        self.all.iter().find(|summary| summary.id == selected)
    }

    /// The exchange whose detail the view needs and does not have.
    pub fn wanted_detail(&self) -> Option<String> {
        let id = self.selected.as_ref()?;
        (!self.details.contains_key(id)).then(|| id.clone())
    }

    /// The terminal moment the view needs and does not have: the selected
    /// exchange and its start, while the Terminal tab shows.
    pub fn wanted_terminal(&self) -> Option<(String, u64)> {
        if self.tab != Tab::Terminal {
            return None;
        }
        let summary = self.selected_summary()?;
        let started = summary.started_at_ms?;
        (!self.terminals.contains_key(&summary.id)).then(|| (summary.id.clone(), started))
    }

    /// Scroll the detail pane by `lines` (positive is down). The terminal
    /// tab is anchored at its bottom, so its offset counts up from there.
    fn scroll_detail(&mut self, lines: isize) {
        let lines = if self.tab == Tab::Terminal {
            -lines
        } else {
            lines
        };
        self.scroll = self.scroll.saturating_add_signed(lines);
    }

    /// Store the terminal at an exchange (or why it could not be read).
    pub fn set_terminal(&mut self, id: String, terminal: Result<Vec<String>, String>) {
        self.terminals.insert(id, terminal);
    }

    /// Store a fetched detail.
    pub fn set_detail(&mut self, detail: ExchangeDetail) {
        self.details.insert(detail.summary.id.clone(), detail);
    }

    /// Store the result of a body search.
    pub fn set_search_results(&mut self, ids: HashSet<String>) {
        self.q_searched = self.all.iter().map(|summary| summary.id.clone()).collect();
        self.q_matches = Some(ids);
        self.reselect();
    }

    /// Keep the selection on a visible exchange.
    fn reselect(&mut self) {
        let visible: Vec<String> =
            self.visible().iter().map(|summary| summary.id.clone()).collect();
        let keep = self.selected.as_ref().is_some_and(|id| visible.contains(id));
        if !keep {
            self.select(visible.last().cloned());
        }
    }

    fn select(&mut self, id: Option<String>) {
        if self.selected != id {
            self.selected = id;
            self.section_cursor = 0;
            self.scroll = 0;
        }
    }

    fn move_selection(&mut self, delta: isize) {
        let visible: Vec<String> =
            self.visible().iter().map(|summary| summary.id.clone()).collect();
        if visible.is_empty() {
            return;
        }
        let current = self.selected_index().unwrap_or(visible.len() - 1) as isize;
        let next = (current + delta).clamp(0, visible.len() as isize - 1) as usize;
        self.follow = next == visible.len() - 1 && self.live;
        self.select(Some(visible[next].clone()));
    }

    /// The selected exchange's conversation sections.
    pub fn sections(&self) -> Vec<Section> {
        self.selected
            .as_ref()
            .and_then(|id| self.details.get(id))
            .map(conversation_sections)
            .unwrap_or_default()
    }

    /// Whether a section is collapsed.
    pub fn is_collapsed(&self, section: &Section) -> bool {
        let id = self.selected.clone().unwrap_or_default();
        section.collapsed_by_default ^ self.toggled.contains(&(id, section.key.clone()))
    }

    fn toggle_section(&mut self) {
        let sections = self.sections();
        let Some(section) = sections.get(self.section_cursor) else {
            return;
        };
        let key = (
            self.selected.clone().unwrap_or_default(),
            section.key.clone(),
        );
        if !self.toggled.remove(&key) {
            self.toggled.insert(key);
        }
    }

    fn cycle_thread(&mut self) {
        let threads: Vec<&TrafficThread> = self
            .threads
            .iter()
            .filter(|thread| thread.kind != ThreadKind::Other || !self.filter.inference)
            .collect();
        let current = self.filter.thread.as_deref();
        let position = current.and_then(|id| threads.iter().position(|thread| thread.id == id));
        self.filter.thread = match position {
            None => threads.first().map(|thread| thread.id.clone()),
            Some(index) => threads.get(index + 1).map(|thread| thread.id.clone()),
        };
        self.status = match &self.filter.thread {
            Some(id) => tr(&t!(
                "thread: {$label}",
                label = self
                    .threads
                    .iter()
                    .find(|thread| &thread.id == id)
                    .map_or("?", |thread| thread.label.as_str())
            )),
            None => tr(&t!("thread: all")),
        };
        self.reselect();
    }

    /// The selected exchange's timeline URL (the WebUI task page at its
    /// start time).
    pub fn timeline_url(&self) -> Option<String> {
        let timeline = self.links.timeline.as_ref()?;
        let started = self.selected_summary()?.started_at_ms?;
        Some(format!("{timeline}?at={started}"))
    }

    /// Handle one key.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<AppCommand> {
        if let Some(input) = self.input.as_mut() {
            match key.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let q = self.input.take().unwrap_or_default().trim().to_string();
                    self.q_matches = None;
                    if q.is_empty() {
                        self.filter.q = None;
                        self.status = tr(&t!("search cleared"));
                        self.reselect();
                        return None;
                    }
                    self.filter.q = Some(q.clone());
                    self.status = tr(&t!("search: {$q}"));
                    return Some(AppCommand::Search(q));
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(ch) => input.push(ch),
                _ => {}
            }
            return None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return Some(AppCommand::Quit);
        }
        match key.code {
            KeyCode::Char('q') => return Some(AppCommand::Quit),
            KeyCode::Char('/') => self.input = Some(self.filter.q.clone().unwrap_or_default()),
            KeyCode::Char('e') => {
                self.filter.errors = !self.filter.errors;
                self.status = tr(&if self.filter.errors {
                    t!("errors only: on")
                } else {
                    t!("errors only: off")
                });
                self.reselect();
            }
            KeyCode::Char('a') => {
                self.filter.inference = !self.filter.inference;
                self.status = tr(&if self.filter.inference {
                    t!("non-inference traffic: hidden")
                } else {
                    t!("non-inference traffic: shown")
                });
                self.reselect();
            }
            KeyCode::Char('t') => self.cycle_thread(),
            KeyCode::Char('f') => {
                self.follow = !self.follow;
                if self.follow {
                    let last = self.visible().last().map(|summary| summary.id.clone());
                    self.select(last);
                }
                self.status = tr(&if self.follow {
                    t!("follow: on")
                } else {
                    t!("follow: off")
                });
            }
            KeyCode::Char('r') if self.tab == Tab::Terminal => {
                // Read the terminal again: a failed read, or a live session
                // whose recording had not caught up yet.
                if let Some(id) = self.selected.clone() {
                    self.terminals.remove(&id);
                    self.status = tr(&t!("reading the terminal again"));
                }
            }
            KeyCode::Char('o') => {
                return match self.timeline_url() {
                    Some(url) => Some(AppCommand::Open(url)),
                    None => {
                        self.status = tr(&t!("no timeline link for this exchange"));
                        None
                    }
                };
            }
            KeyCode::Char(digit @ '1'..='5') => {
                self.tab = Tab::ALL[(digit as usize) - ('1' as usize)];
                self.scroll = 0;
            }
            KeyCode::Tab | KeyCode::Enter if self.focus == Focus::List => {
                self.focus = Focus::Detail
            }
            KeyCode::Tab | KeyCode::Esc if self.focus == Focus::Detail => self.focus = Focus::List,
            KeyCode::Char(' ') if self.focus == Focus::Detail && self.tab == Tab::Conversation => {
                self.toggle_section()
            }
            KeyCode::Down | KeyCode::Char('j') => match self.focus {
                Focus::List => self.move_selection(1),
                Focus::Detail if self.tab == Tab::Conversation => {
                    let count = self.sections().len();
                    self.section_cursor = (self.section_cursor + 1).min(count.saturating_sub(1));
                }
                Focus::Detail => self.scroll_detail(1),
            },
            KeyCode::Up | KeyCode::Char('k') => match self.focus {
                Focus::List => self.move_selection(-1),
                Focus::Detail if self.tab == Tab::Conversation => {
                    self.section_cursor = self.section_cursor.saturating_sub(1)
                }
                Focus::Detail => self.scroll_detail(-1),
            },
            KeyCode::PageDown => match self.focus {
                Focus::List => self.move_selection(10),
                Focus::Detail => self.scroll_detail(20),
            },
            KeyCode::PageUp => match self.focus {
                Focus::List => self.move_selection(-10),
                Focus::Detail => self.scroll_detail(-20),
            },
            KeyCode::Char('g') | KeyCode::Home if self.focus == Focus::List => {
                self.move_selection(isize::MIN / 2)
            }
            KeyCode::Char('G') | KeyCode::End if self.focus == Focus::List => {
                self.move_selection(isize::MAX / 2)
            }
            _ => {}
        }
        None
    }

    /// A short label for an exchange's state.
    pub fn state_label(summary: &ExchangeSummary) -> String {
        match (summary.state, summary.status) {
            (ExchangeState::Complete, Some(status)) => status.to_string(),
            (ExchangeState::Complete, None) => "ok".to_string(),
            (state, Some(status)) => format!("{status} {}", state.as_str()),
            (state, None) => state.as_str().to_string(),
        }
    }
}
