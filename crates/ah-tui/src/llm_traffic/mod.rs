// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session traffic`: the terminal LLM traffic view
//! (`specs/LLM-Traffic-Visualizer.md` § "Terminal UI and command").
//!
//! The view reads a [`TrafficSource`]: the REST routes of a daemon or server
//! ([`RestTrafficSource`], which follows the live stream), or an AHR
//! recording read once ([`ViewTrafficSource`]). The state is
//! [`app::TrafficApp`] and the drawing [`render::draw`]; [`run`] ties them to
//! a terminal.

pub mod app;
pub mod render;

use std::collections::HashSet;
use std::io::IsTerminal as _;
use std::time::Duration;

use ah_l10n::{t, tn};
use ah_llm_traffic::{
    ExchangeDetail, TrafficFilter, TrafficLinks, TrafficList, TrafficUpdate, TrafficView,
};
use ah_rest_client::RestClient;
use ah_rest_client::event_stream::SseItem;
use anyhow::{Context as _, Result};
use crossterm::event::{self, Event, KeyEventKind};
use futures::StreamExt as _;

use app::{AppCommand, TrafficApp};

use crate::l10n::tr;

/// What a source delivers besides answers to requests.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceEvent {
    /// A fresh snapshot (the stream reconnected): replace everything.
    Snapshot(Box<TrafficList>),
    /// A live update.
    Update(TrafficUpdate),
    /// The live stream ended or failed; the text says which.
    Notice(String),
}

/// Where the terminal view reads a session's traffic from.
pub trait TrafficSource {
    /// Every exchange (non-inference traffic included) and the threads.
    fn load(&mut self) -> Result<TrafficList>;
    /// One exchange's detail.
    fn detail(&mut self, id: &str) -> Result<ExchangeDetail>;
    /// The ids of the exchanges whose summary or bodies contain `q`.
    fn search(&mut self, q: &str) -> Result<HashSet<String>>;
    /// Live events that arrived since the last call; never blocks.
    fn poll(&mut self) -> Vec<SourceEvent>;
    /// Whether the source follows a live session.
    fn live(&self) -> bool;
    /// The session's terminal as it was at `at_ms` (Unix milliseconds), as
    /// plain lines, scrollback then screen
    /// (`specs/LLM-Traffic-Visualizer.md` § "Terminal at an exchange").
    fn terminal_at(&mut self, at_ms: u64) -> Result<Vec<String>>;
}

/// A source over a [`TrafficView`] built from a recording's events.
pub struct ViewTrafficSource {
    session_id: String,
    view: TrafficView,
    links: TrafficLinks,
    /// The recording the Terminal tab replays, when the view has one.
    recording: Option<std::path::PathBuf>,
    /// Its replay, read once on first use.
    replay: Option<ah_recorder::ReplayResult>,
}

impl ViewTrafficSource {
    /// A source over `view`.
    pub fn new(session_id: impl Into<String>, view: TrafficView, links: TrafficLinks) -> Self {
        Self {
            session_id: session_id.into(),
            view,
            links,
            recording: None,
            replay: None,
        }
    }

    /// The Terminal tab replays this recording (the AHR file the view was
    /// read from).
    pub fn with_recording(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.recording = Some(path.into());
        self
    }
}

impl TrafficSource for ViewTrafficSource {
    fn load(&mut self) -> Result<TrafficList> {
        Ok(self.view.list(
            &self.session_id,
            &TrafficFilter::everything(),
            self.links.clone(),
        ))
    }

    fn detail(&mut self, id: &str) -> Result<ExchangeDetail> {
        self.view.detail(id).with_context(|| format!("no exchange {id}"))
    }

    fn search(&mut self, q: &str) -> Result<HashSet<String>> {
        let filter = TrafficFilter {
            q: Some(q.to_string()),
            ..TrafficFilter::everything()
        };
        Ok(self.view.filtered(&filter).into_iter().map(|summary| summary.id).collect())
    }

    fn poll(&mut self) -> Vec<SourceEvent> {
        Vec::new()
    }

    fn live(&self) -> bool {
        false
    }

    fn terminal_at(&mut self, at_ms: u64) -> Result<Vec<String>> {
        let Some(path) = &self.recording else {
            anyhow::bail!("this view has no terminal recording");
        };
        if self.replay.is_none() {
            let replay = ah_recorder::replay_ahr_file(path)
                .with_context(|| format!("read the terminal recording {}", path.display()))?;
            self.replay = Some(replay);
        }
        let replay = self.replay.as_ref().expect("read just now");
        let moment = ah_recorder::terminal_state_at(replay, Some(at_ms.saturating_mul(1_000_000)));
        Ok(ah_recorder::terminal_lines(&moment.state))
    }
}

/// A source over the REST routes, following the live stream.
///
/// The view loop is synchronous; requests run on the caller's Tokio runtime
/// through `handle.block_on`, so [`run`] must be called from a blocking
/// thread (`tokio::task::spawn_blocking`), and the stream is read by a task
/// on the same runtime that hands its events over a channel.
pub struct RestTrafficSource {
    client: RestClient,
    handle: tokio::runtime::Handle,
    session_id: String,
    events: std::sync::mpsc::Receiver<SourceEvent>,
    stream_task: tokio::task::JoinHandle<()>,
}

fn base_path(session_id: &str) -> String {
    format!(
        "/api/v1/sessions/{}/llm-traffic",
        urlencoding::encode(session_id)
    )
}

impl RestTrafficSource {
    /// Connect to `session_id`'s traffic on `client`'s server and start
    /// following its stream.
    pub fn connect(client: RestClient, handle: tokio::runtime::Handle, session_id: &str) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let stream_client = client.clone();
        let path = format!("{}/stream", base_path(session_id));
        let stream_task = handle.spawn(follow_stream(stream_client, path, tx));
        Self {
            client,
            handle,
            session_id: session_id.to_string(),
            events: rx,
            stream_task,
        }
    }
}

impl Drop for RestTrafficSource {
    fn drop(&mut self) {
        self.stream_task.abort();
    }
}

/// The notice a source sends when the session ended: a marker the view
/// recognizes, shown as its `tui` message.
pub const SESSION_ENDED_NOTICE: &str = "the session ended";

/// Read the stream until the server sends `end` (the session ended),
/// reconnecting with a backoff whenever it breaks off before that.
async fn follow_stream(client: RestClient, path: String, tx: std::sync::mpsc::Sender<SourceEvent>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        match client.open_event_stream(&path).await {
            Ok(mut stream) => {
                backoff = Duration::from_secs(1);
                while let Some(item) = stream.next().await {
                    let event = match item {
                        Ok(SseItem::Event(event)) => event,
                        Ok(SseItem::Comment(_)) => continue,
                        Err(error) => {
                            let _ = tx.send(SourceEvent::Notice(tr(&t!(
                                "live stream failed: {$error}",
                                error = error.to_string()
                            ))));
                            break;
                        }
                    };
                    if event.event.as_deref() == Some(ah_llm_traffic::END_SSE_EVENT) {
                        let _ = tx.send(SourceEvent::Notice(SESSION_ENDED_NOTICE.to_string()));
                        return;
                    }
                    let decoded = match event.event.as_deref() {
                        Some(ah_llm_traffic::SNAPSHOT_SSE_EVENT) => {
                            serde_json::from_str(&event.data)
                                .map(|list| SourceEvent::Snapshot(Box::new(list)))
                        }
                        Some(ah_llm_traffic::EXCHANGE_SSE_EVENT) => {
                            serde_json::from_str(&event.data).map(|summary| {
                                SourceEvent::Update(TrafficUpdate::Exchange(Box::new(summary)))
                            })
                        }
                        Some(ah_llm_traffic::THREADS_SSE_EVENT) => {
                            serde_json::from_str(&event.data)
                                .map(|threads| SourceEvent::Update(TrafficUpdate::Threads(threads)))
                        }
                        Some(ah_llm_traffic::CAP_REACHED_SSE_EVENT) => {
                            serde_json::from_str(&event.data)
                                .map(|cap| SourceEvent::Update(TrafficUpdate::CapReached(cap)))
                        }
                        _ => continue,
                    };
                    match decoded {
                        Ok(decoded) => {
                            if tx.send(decoded).is_err() {
                                return;
                            }
                        }
                        Err(error) => {
                            let _ = tx.send(SourceEvent::Notice(tr(&t!(
                                "unreadable stream event: {$error}",
                                error = error.to_string()
                            ))));
                        }
                    }
                }
            }
            Err(error) => {
                if tx
                    .send(SourceEvent::Notice(tr(&t!(
                        "live stream unavailable: {$error}",
                        error = error.to_string()
                    ))))
                    .is_err()
                {
                    return;
                }
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(Duration::from_secs(30));
    }
}

impl TrafficSource for RestTrafficSource {
    fn load(&mut self) -> Result<TrafficList> {
        let path = format!("{}?inference=false", base_path(&self.session_id));
        self.handle
            .block_on(self.client.get_json::<TrafficList>(&path))
            .with_context(|| format!("read the LLM traffic of session {}", self.session_id))
    }

    fn detail(&mut self, id: &str) -> Result<ExchangeDetail> {
        let path = format!(
            "{}/exchanges/{}",
            base_path(&self.session_id),
            urlencoding::encode(id)
        );
        self.handle
            .block_on(self.client.get_json::<ExchangeDetail>(&path))
            .with_context(|| format!("read exchange {id}"))
    }

    fn search(&mut self, q: &str) -> Result<HashSet<String>> {
        let path = format!(
            "{}?inference=false&q={}",
            base_path(&self.session_id),
            urlencoding::encode(q)
        );
        let list = self
            .handle
            .block_on(self.client.get_json::<TrafficList>(&path))
            .context("search the LLM traffic")?;
        Ok(list.exchanges.into_iter().map(|summary| summary.id).collect())
    }

    fn poll(&mut self) -> Vec<SourceEvent> {
        self.events.try_iter().collect()
    }

    fn live(&self) -> bool {
        true
    }

    fn terminal_at(&mut self, at_ms: u64) -> Result<Vec<String>> {
        // The follower seek RPC answers from the session's recording.ahr,
        // replayed up to the moment, as plain-text grid lines.
        let request = ah_rest_api_contract::RecordingSeekRequest {
            ts_ns: Some(at_ms.saturating_mul(1_000_000)),
            include_grid: Some(true),
            ..ah_rest_api_contract::RecordingSeekRequest::default()
        };
        let response = self
            .handle
            .block_on(self.client.seek_recording(&self.session_id, &request))
            .context("read the terminal recording at the exchange")?;
        Ok(response.grid.unwrap_or_default())
    }
}

/// Carry out what the app needs from the source: the selected exchange's
/// detail and the live events. Whether anything changed.
pub fn service(app: &mut TrafficApp, source: &mut dyn TrafficSource) -> bool {
    let mut changed = false;
    for event in source.poll() {
        changed = true;
        match event {
            // The opening snapshot repeats what `load` returned; a later one
            // follows a reconnect.
            SourceEvent::Snapshot(list) => app.replace(*list),
            SourceEvent::Update(update) => {
                app.apply(vec![update]);
            }
            SourceEvent::Notice(notice) => {
                app.status = if notice == SESSION_ENDED_NOTICE {
                    app.live = false;
                    tr(&t!("the session ended"))
                } else {
                    notice
                };
            }
        }
    }
    if let Some((id, at_ms)) = app.wanted_terminal() {
        changed = true;
        let terminal = source.terminal_at(at_ms).map_err(|error| format!("{error:#}"));
        app.set_terminal(id, terminal);
    }
    if let Some(id) = app.wanted_detail() {
        changed = true;
        match source.detail(&id) {
            Ok(detail) => app.set_detail(detail),
            Err(error) => {
                app.status = format!("{error:#}");
                // Do not ask again on every tick.
                app.set_detail(ExchangeDetail {
                    summary: app.selected_summary().cloned().unwrap_or_default(),
                    ..ExchangeDetail::default()
                });
            }
        }
    }
    changed
}

/// Carry out one command; `false` to quit.
pub fn execute(
    app: &mut TrafficApp,
    source: &mut dyn TrafficSource,
    command: AppCommand,
    open: &dyn Fn(&str) -> Result<()>,
) -> bool {
    match command {
        AppCommand::Quit => return false,
        AppCommand::Search(q) => match source.search(&q) {
            Ok(ids) => {
                // English keeps one form, as it did before localization.
                app.status = tr(&tn!(
                    "search: {$q} ({$count} matches)",
                    "search: {$q} ({$count} matches)",
                    count = ids.len()
                ));
                app.set_search_results(ids);
            }
            Err(error) => app.status = format!("{error:#}"),
        },
        AppCommand::Open(url) => {
            app.status = match open(&url) {
                Ok(()) => tr(&t!("opened {$url}")),
                Err(error) => tr(&t!(
                    "could not open {$url}: {$error}",
                    error = format!("{error:#}")
                )),
            };
        }
    }
    true
}

/// Restores the terminal however the view ends.
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen);
    }
}

/// How the view opens.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ViewOptions {
    /// A search to run first.
    pub query: Option<String>,
    /// Show non-inference traffic from the start.
    pub all: bool,
}

/// Open the view as `options` asks: the initial search and filter.
pub fn apply_options(
    app: &mut TrafficApp,
    source: &mut dyn TrafficSource,
    options: &ViewOptions,
    open: &dyn Fn(&str) -> Result<()>,
) {
    app.filter.inference = !options.all;
    if let Some(q) = options.query.clone().filter(|q| !q.trim().is_empty()) {
        app.filter.q = Some(q.clone());
        execute(app, source, AppCommand::Search(q), open);
    }
}

/// Run the view on the terminal until the user quits. `open` opens a URL in
/// the browser.
pub fn run(
    source: &mut dyn TrafficSource,
    open: &dyn Fn(&str) -> Result<()>,
    options: &ViewOptions,
) -> Result<()> {
    anyhow::ensure!(
        std::io::stdout().is_terminal(),
        "the traffic view needs a terminal; use --list or --export to print instead"
    );
    let list = source.load()?;
    let offset = *chrono::Local::now().offset();
    let mut app = TrafficApp::new(list, source.live(), offset);
    apply_options(&mut app, source, options, open);

    crossterm::terminal::enable_raw_mode().context("enter raw mode")?;
    let _guard = TerminalGuard;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)
        .context("enter the alternate screen")?;
    let backend = ratatui::backend::CrosstermBackend::new(std::io::stdout());
    let mut terminal = ratatui::Terminal::new(backend).context("open the terminal")?;
    let mut dirty = true;
    loop {
        dirty |= service(&mut app, source);
        if dirty {
            terminal.draw(|frame| render::draw(frame, &app)).context("draw")?;
            dirty = false;
        }
        if event::poll(Duration::from_millis(100)).context("read the terminal")? {
            match event::read().context("read the terminal")? {
                Event::Key(key) if key.kind != KeyEventKind::Release => {
                    dirty = true;
                    if let Some(command) = app.handle_key(key) {
                        if !execute(&mut app, source, command, open) {
                            return Ok(());
                        }
                    }
                }
                Event::Resize(_, _) => {
                    // A full redraw even at an unchanged size: tmux may have
                    // changed the pane anyway (`specs/ah-agent-record.md` §6).
                    crate::terminal::redraw_in_full_after_resize(&mut terminal)
                        .context("clear the terminal after a resize")?;
                    dirty = true;
                }
                _ => {}
            }
        }
    }
}

/// The plain-text exchange list `ah session traffic --list` prints.
pub fn render_list_text(list: &TrafficList, utc_offset: chrono::FixedOffset) -> String {
    let app = TrafficApp::new(list.clone(), false, utc_offset);
    let mut out = String::new();
    if !list.captured {
        out.push_str(
            "Metadata only: bodies are captured with `[monitoring] record-llm-traffic-in-ahr = true`.\n",
        );
    }
    for summary in &list.exchanges {
        let label = app.thread_of(summary).map_or("?", |thread| thread.label.as_str());
        let tools: Vec<&str> = summary.tool_calls.iter().map(|call| call.name.as_str()).collect();
        out.push_str(&format!(
            "{} {:<11} {:<24} {:<14} {:>7} in={:<7} out={:<7} {}{}  [{}]\n",
            render::clock(&app, summary.started_at_ms),
            label,
            summary.model.as_deref().unwrap_or("-"),
            TrafficApp::state_label(summary),
            summary.duration_ms.map_or("-".to_string(), |ms| format!("{ms}ms")),
            summary.usage.input_tokens.map_or("-".to_string(), |v| v.to_string()),
            summary.usage.output_tokens.map_or("-".to_string(), |v| v.to_string()),
            // The preview already names the calls when the response has no text.
            if tools.is_empty() || summary.preview.starts_with('→') {
                String::new()
            } else {
                format!("→{} ", tools.join(","))
            },
            summary.preview,
            summary.id,
        ));
    }
    if let Some(cap) = &list.cap_reached {
        out.push_str(&format!(
            "Capture stopped at monitoring.llm-traffic-max-bytes ({} of {} bytes); first dropped exchange {}.\n",
            cap.captured_bytes, cap.max_bytes, cap.dropped_exchange_id
        ));
    }
    out
}

#[cfg(test)]
mod tests;
