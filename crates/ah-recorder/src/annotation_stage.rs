// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The annotation stage: the one place that decides which text is an
//! identifier (`specs/Clickable-Identifiers.md` § "Where the one filter
//! sits", § "The annotation stage", CLK-AREQ9).
//!
//! It runs in the recorder, where the recorder writes the AHR. It annotates
//! the text of every outgoing session event when the event is written
//! ([`AnnotationStage::annotate_event`]), and the logical lines of the vt100
//! grid after PTY output ([`AnnotationStage::on_pty_output`]), with the same
//! routine (`ah_identifiers::annotate_line_with_misses`) against one
//! [`Registry`]. Its output is ordinary session events: an
//! `IdentifierSpans` batch per annotated line or event, preceded by a
//! `LinkSpans` batch of its file marks with the same timestamp
//! (§ "Source-map format"), and the batches the miss table and retractions
//! yield when a source changes the registry (§ "Registry sources"). The
//! recorder writes them into the AHR and sends them to the session's event
//! stream; nothing downstream recognizes identifiers.
//!
//! The stage is plain data behind a mutex ([`SharedAnnotationStage`]): the
//! recorder's PTY loop and its event path share one instance, so a file the
//! agent edits (an event) is marked on the terminal and in event text alike.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_identifiers::miss::{DEFAULT_MISS_TABLE_BYTES, MissLocation, MissTable};
use ah_identifiers::sources::{SourceUpdate, files};
use ah_identifiers::token::{self, Candidate};
use ah_identifiers::{
    EntryRef, KeyTable, Kind, LookupContext, Mark, Registry, Scratch, Target,
    annotate_line_with_misses,
};
use ah_rest_api_contract::link_map::{
    IdentifierSpan, IdentifierTarget, LinkSpan, NO_EVENT_TIMESTAMP, NO_POS, SPAN_ACTIVITY,
    SPAN_TERMINAL, SessionIdentifierSpansEvent, SessionLinkSpansEvent, UNKNOWN_ANCHOR_BYTE,
};
use ah_rest_api_contract::{LinkTarget, SessionEvent};
use tracing::{debug, warn};

/// The stage runs after a PTY chunk when it has not run in the last
/// `COALESCE_INTERVAL`, and otherwise once at the end of that interval
/// (§ "The annotation stage", coalescing): one 60 Hz frame.
pub const COALESCE_INTERVAL: Duration = Duration::from_millis(16);

/// Bound of the line cache, in bytes of line text and the marks kept for it
/// (§ "The annotation stage", line cache). The cache only saves work: a line
/// dropped from it is annotated again when it is shown again, and its span
/// set emitted again. 4 MiB holds more than three hundred full 200x60
/// screens of text, many times the lines a session redraws or a viewer
/// scrolls back to within the time a line stays relevant.
pub const LINE_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Bytes counted per cached line beyond its text and marks.
const LINE_CACHE_ENTRY_OVERHEAD: usize = 96;

/// Newline-lines whose start offsets are kept for `LinkSpans` anchors: enough
/// for every visible row of any grid the recorder accepts to have one.
const ANCHOR_HISTORY: usize = 4096;

/// The stage shared between the recorder's PTY loop and its event path.
pub type SharedAnnotationStage = Arc<Mutex<AnnotationStage>>;

/// What the stage needs to know about the workspace and the agent.
#[derive(Clone, Debug)]
pub struct StageConfig {
    /// The workspace root the registry's file kind is relative to.
    pub root: PathBuf,
    /// The agent's working directory relative to the root (`None`: the root).
    pub cwd_rel: Option<String>,
    /// The home directory, for `~/` citations.
    pub home: Option<String>,
    /// Bound of the miss table in bytes.
    pub miss_table_bytes: usize,
    /// Bound of the line cache in bytes.
    pub line_cache_bytes: usize,
}

impl StageConfig {
    /// The configuration for a workspace at `root`, with the agent at the
    /// root, the process's home directory and the specified bounds.
    pub fn for_workspace(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cwd_rel: None,
            home: std::env::var("HOME").ok(),
            miss_table_bytes: DEFAULT_MISS_TABLE_BYTES,
            line_cache_bytes: LINE_CACHE_BYTES,
        }
    }
}

/// Where a missed token occurred (§ "Registry sources", the miss table).
#[derive(Clone, Debug)]
enum MissAt {
    /// In an event's text.
    Event {
        /// The `timestamp` of the event, as it carries it.
        event_timestamp: u64,
        /// The token as cited.
        token: Box<str>,
        /// Its char range in the event's text.
        start: u32,
        end: u32,
    },
    /// In a logical line of the grid, by its text.
    Line { text: Arc<str> },
}

impl MissLocation for MissAt {
    fn size_bytes(&self) -> usize {
        std::mem::size_of::<Self>()
            + match self {
                MissAt::Event { token, .. } => token.len(),
                MissAt::Line { text } => text.len(),
            }
    }
}

/// A line's marks, cached by its text.
#[derive(Clone, Debug)]
struct CachedLine {
    /// The stage generation the marks were computed in.
    generation: u64,
    /// The marks, ready for the wire.
    spans: Arc<[IdentifierSpan]>,
    /// The span set last emitted for this text, if any.
    emitted: Option<Arc<[IdentifierSpan]>>,
    /// Bytes counted toward the cache's bound.
    size: usize,
}

/// Line text → marks, bounded in bytes, oldest dropped first.
#[derive(Debug)]
struct LineCache {
    lines: HashMap<Arc<str>, CachedLine, ahash::RandomState>,
    order: VecDeque<Arc<str>>,
    bytes: usize,
    max_bytes: usize,
}

impl LineCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            lines: HashMap::default(),
            order: VecDeque::new(),
            bytes: 0,
            max_bytes,
        }
    }

    fn get(&self, text: &str) -> Option<&CachedLine> {
        self.lines.get(text)
    }

    /// Store `spans` for `text` computed in `generation`, keeping what was
    /// last emitted for it.
    fn store(&mut self, text: &Arc<str>, generation: u64, spans: Arc<[IdentifierSpan]>) {
        if let Some(entry) = self.lines.get_mut(&**text) {
            entry.generation = generation;
            entry.spans = spans;
            let size = entry_size(text, &entry.spans, entry.emitted.as_ref());
            self.bytes = self.bytes - entry.size + size;
            entry.size = size;
        } else {
            let size = entry_size(text, &spans, None);
            self.lines.insert(
                Arc::clone(text),
                CachedLine {
                    generation,
                    spans,
                    emitted: None,
                    size,
                },
            );
            self.order.push_back(Arc::clone(text));
            self.bytes += size;
        }
        self.evict();
    }

    fn set_emitted(&mut self, text: &str, spans: Arc<[IdentifierSpan]>) {
        if let Some(entry) = self.lines.get_mut(text) {
            entry.emitted = Some(spans);
            let size = entry_size(text, &entry.spans, entry.emitted.as_ref());
            self.bytes = self.bytes - entry.size + size;
            entry.size = size;
        }
        self.evict();
    }

    /// Bytes counted toward the bound, the per-line overhead included.
    #[cfg(test)]
    fn bytes(&self) -> usize {
        self.bytes
    }

    fn evict(&mut self) {
        while self.bytes > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(entry) = self.lines.remove(&*oldest) {
                self.bytes -= entry.size;
            }
        }
    }

    fn len(&self) -> usize {
        self.lines.len()
    }
}

/// Bytes a cached line counts toward the bound: its text, its marks, the
/// span set last emitted for it when that is not the same allocation as its
/// marks (it differs once the registry changed since the emission), and a
/// fixed per-line overhead.
fn entry_size(
    text: &str,
    spans: &Arc<[IdentifierSpan]>,
    emitted: Option<&Arc<[IdentifierSpan]>>,
) -> usize {
    let emitted_size = match emitted {
        Some(emitted) if !Arc::ptr_eq(emitted, spans) => spans_size(emitted),
        _ => 0,
    };
    text.len() + spans_size(spans) + emitted_size + LINE_CACHE_ENTRY_OVERHEAD
}

fn spans_size(spans: &[IdentifierSpan]) -> usize {
    spans
        .iter()
        .map(|span| {
            std::mem::size_of::<IdentifierSpan>()
                + span
                    .targets
                    .iter()
                    .map(|t| {
                        std::mem::size_of::<IdentifierTarget>()
                            + t.key.len()
                            + t.path.len()
                            + t.id.len()
                            + t.commit.len()
                            + t.session_id.len()
                            + t.handle.len()
                            + t.short_id.len()
                            + t.url.len()
                    })
                    .sum::<usize>()
        })
        .sum()
}

/// Start offsets of the PTY output's newline-separated lines, for the
/// `LinkSpans` contract's `anchor_byte` (the PTY byte offset of the line's
/// first byte, which the WebUI terminal maps to its own buffer line).
///
/// A line's offset is only an anchor when the line the grid shows is the line
/// the stream wrote there. A program that addresses the cursor, sets scroll
/// regions or redraws in place (an agent's TUI) puts text on grid lines that
/// no newline of the stream corresponds to, so each newline-line also keeps a
/// fingerprint of the text it printed ([`TextFingerprint`]), and an anchor is
/// given only when it equals the fingerprint of the grid line it is for.
#[derive(Debug)]
struct LineAnchors {
    /// Total bytes seen.
    bytes: u64,
    /// Newlines seen: the current (unterminated) newline-line's index.
    newlines: u64,
    /// Start offsets of the last [`ANCHOR_HISTORY`] newline-lines; the last
    /// is the current line's.
    starts: VecDeque<u64>,
    /// The fingerprints of the text of the lines before the current one,
    /// aligned with the front of `starts`.
    printed: VecDeque<u64>,
    /// The fingerprint of the text the current line has printed so far.
    current: TextFingerprint,
    /// Where the escape-sequence scanner is in the stream.
    scan: EscapeScan,
    /// A bare carriage return was seen and no text has followed it yet: the
    /// next printed byte starts the line's text over.
    rewrite_pending: bool,
}

impl Default for LineAnchors {
    fn default() -> Self {
        Self {
            bytes: 0,
            newlines: 0,
            starts: VecDeque::new(),
            printed: VecDeque::new(),
            current: TextFingerprint::new(),
            scan: EscapeScan::Ground,
            rewrite_pending: false,
        }
    }
}

/// A fingerprint (FNV-1a) of the visible text of a line, ignoring blanks and
/// control characters, so the text a program printed and the text of the grid
/// line it ended up as compare equal however the blanks were drawn (erase,
/// cursor moves, tabs). Hashing the UTF-8 bytes of the characters is the same
/// over the raw stream and over a line's text.
/// <https://datatracker.ietf.org/doc/html/draft-eastlake-fnv>
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TextFingerprint(u64);

impl TextFingerprint {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    fn new() -> Self {
        Self(Self::OFFSET)
    }

    /// Take one byte of printed text in; blanks and control bytes are not text.
    fn push(&mut self, byte: u8) {
        if byte > 0x20 && byte != 0x7f {
            self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(Self::PRIME);
        }
    }

    /// The fingerprint of a grid line's text.
    fn of_text(text: &str) -> u64 {
        let mut fingerprint = Self::new();
        text.bytes().for_each(|byte| fingerprint.push(byte));
        fingerprint.0
    }
}

/// Where a scan of a terminal byte stream stands, to tell the text a program
/// printed from the escape sequences it sent
/// (<https://www.ecma-international.org/publications-and-standards/standards/ecma-48/>).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EscapeScan {
    /// Printed text.
    Ground,
    /// After `ESC`.
    Escape,
    /// In a control sequence (`ESC [`), up to its final byte.
    Csi,
    /// In an operating-system command or other string (`ESC ]`, `ESC P`...),
    /// up to `BEL` or the string terminator.
    String,
    /// In an `ESC` sequence with intermediate bytes (`ESC ( B`).
    Intermediate,
}

impl EscapeScan {
    /// Take `byte` in; returns whether it is printed text.
    fn step(&mut self, byte: u8) -> bool {
        match *self {
            Self::Ground => {
                if byte == 0x1b {
                    *self = Self::Escape;
                    false
                } else {
                    true
                }
            }
            Self::Escape => {
                *self = match byte {
                    b'[' => Self::Csi,
                    b']' | b'P' | b'X' | b'^' | b'_' => Self::String,
                    0x20..=0x2f => Self::Intermediate,
                    _ => Self::Ground,
                };
                false
            }
            Self::Csi => {
                if (0x40..=0x7e).contains(&byte) {
                    *self = Self::Ground;
                }
                false
            }
            Self::String => {
                match byte {
                    0x07 => *self = Self::Ground,
                    0x1b => *self = Self::Escape,
                    _ => {}
                }
                false
            }
            Self::Intermediate => {
                if (0x30..=0x7e).contains(&byte) {
                    *self = Self::Ground;
                }
                false
            }
        }
    }
}

impl LineAnchors {
    fn feed(&mut self, data: &[u8]) {
        if self.starts.is_empty() {
            self.starts.push_back(self.bytes);
        }
        for (i, byte) in data.iter().enumerate() {
            if !self.scan.step(*byte) {
                continue;
            }
            if *byte == b'\r' {
                // A carriage return moves the cursor to column 0, so what is
                // printed next overwrites the line's start. Only text that
                // follows it is the line's text then (a `\r\n` ending is not
                // a rewrite: the `\n` clears the flag). If the new text is
                // shorter, the grid keeps the old tail and the fingerprints
                // differ, so such a line is not anchored, which is the safe
                // answer.
                self.rewrite_pending = true;
            } else if *byte == b'\n' {
                self.rewrite_pending = false;
                self.newlines += 1;
                self.starts.push_back(self.bytes + i as u64 + 1);
                self.printed.push_back(self.current.0);
                self.current = TextFingerprint::new();
                if self.starts.len() > ANCHOR_HISTORY {
                    self.starts.pop_front();
                    self.printed.pop_front();
                }
            } else {
                if std::mem::take(&mut self.rewrite_pending) {
                    self.current = TextFingerprint::new();
                }
                self.current.push(*byte);
            }
        }
        self.bytes += data.len() as u64;
    }

    /// The start offset of newline-line `index`, while it is kept and when
    /// the text it printed is the text `line_text` shows now: only then is it
    /// the line's anchor.
    fn start_of_printing(&self, index: u64, line_text: &str) -> Option<u64> {
        let first = self.newlines + 1 - self.starts.len() as u64;
        let at = usize::try_from(index.checked_sub(first)?).ok()?;
        let printed = self.printed.get(at).copied().unwrap_or(self.current.0);
        (printed == TextFingerprint::of_text(line_text)).then(|| self.starts.get(at).copied())?
    }
}

/// One logical line of the grid: rows joined across soft wraps.
#[derive(Debug)]
struct GridLine {
    /// Its first visible row.
    first_row: u16,
    /// Its text (§ "Source-map format": a wide character once, inner blank
    /// cells as spaces, trailing blanks removed).
    text: String,
    /// For each char of `text`: the visible row and column of its cell.
    cells: Vec<(u16, u16)>,
}

/// Read the visible logical lines of `screen`.
fn read_grid_lines(screen: &vt100::Screen) -> Vec<GridLine> {
    let (rows, cols) = screen.size();
    let mut lines = Vec::new();
    let mut row = 0u16;
    while row < rows {
        let first_row = row;
        let mut text = String::new();
        let mut cells = Vec::new();
        // Blank cells after the last content cell are held back until more
        // content follows, so trailing blanks are removed but inner ones kept.
        let mut pending_blanks: Vec<(u16, u16)> = Vec::new();
        loop {
            for col in 0..cols {
                let Some(cell) = screen.cell(row, col) else {
                    continue;
                };
                if cell.is_wide_continuation() {
                    continue;
                }
                if cell.has_contents() {
                    for at in pending_blanks.drain(..) {
                        text.push(' ');
                        cells.push(at);
                    }
                    for c in cell.contents().chars() {
                        text.push(c);
                        cells.push((row, col));
                    }
                } else {
                    pending_blanks.push((row, col));
                }
            }
            let wrapped = screen.row_wrapped(row);
            row += 1;
            if !wrapped || row >= rows {
                break;
            }
        }
        lines.push(GridLine {
            first_row,
            text,
            cells,
        });
    }
    lines
}

/// The recorder's annotation stage.
pub struct AnnotationStage {
    root: PathBuf,
    registry: Registry,
    cwd_rel: Option<String>,
    home: Option<String>,
    /// Workspace-relative paths the session modified.
    modified: HashSet<String>,
    /// Bumped when `modified` changes, which changes targets without changing
    /// the registry.
    modified_epoch: u64,
    scratch: Scratch,
    misses: MissTable<MissAt>,
    line_cache: LineCache,
    /// What was last emitted for each visible row: the hash of its line's
    /// text and the stage generation, so a line is emitted again when it
    /// moves to another row or the registry changes.
    emitted_rows: HashMap<u64, (u64, u64)>,
    anchors: LineAnchors,
    last_run: Option<Instant>,
    pending: bool,
    last_batch_ts: u64,
}

impl std::fmt::Debug for AnnotationStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AnnotationStage")
            .field("root", &self.root)
            .field("generation", &self.generation())
            .field("cached_lines", &self.line_cache.len())
            .field("misses", &self.misses.len())
            .finish_non_exhaustive()
    }
}

impl AnnotationStage {
    /// A stage whose registry is loaded from the workspace at `config.root`
    /// by the file-index source. Fails when the root cannot be walked.
    pub fn new(config: StageConfig) -> std::io::Result<Self> {
        let updates = files::initial_load(&config.root)?;
        let mut stage = Self::empty(config);
        for update in &updates {
            if let Err(error) = stage.registry.apply(update) {
                debug!(%error, "file-index source entry refused");
            }
        }
        Ok(stage)
    }

    /// A stage with an empty registry, for a caller that loads it itself.
    pub fn empty(config: StageConfig) -> Self {
        let root_text = config.root.to_string_lossy().into_owned();
        Self {
            registry: Registry::new(&root_text, 20),
            root: config.root,
            cwd_rel: config.cwd_rel,
            home: config.home,
            modified: HashSet::new(),
            modified_epoch: 0,
            scratch: Scratch::default(),
            misses: MissTable::new(config.miss_table_bytes),
            line_cache: LineCache::new(config.line_cache_bytes),
            emitted_rows: HashMap::new(),
            anchors: LineAnchors::default(),
            last_run: None,
            pending: false,
            last_batch_ts: 0,
        }
    }

    /// Wrap the stage for sharing between the PTY loop and the event path.
    pub fn shared(self) -> SharedAnnotationStage {
        Arc::new(Mutex::new(self))
    }

    /// The registry the stage looks tokens up in.
    pub fn registry(&self) -> &Registry {
        &self.registry
    }

    /// The workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Record that the session modified the workspace file at `path`
    /// (absolute, or relative to the root): its targets carry
    /// `modified_in_session` and rank before unmodified ones.
    pub fn mark_modified(&mut self, path: &str) {
        if let Some(rel) = self.workspace_rel(path) {
            if self.modified.insert(rel) {
                self.modified_epoch += 1;
            }
        }
    }

    /// Changes whenever the registry or the session's modified files change:
    /// marks computed in another generation may be stale.
    pub fn generation(&self) -> u64 {
        self.registry.generation().wrapping_add(self.modified_epoch << 32)
    }

    /// Entries held by the miss table.
    pub fn miss_table_len(&self) -> usize {
        self.misses.len()
    }

    /// Bytes held by the miss table.
    pub fn miss_table_bytes(&self) -> usize {
        self.misses.bytes()
    }

    /// Lines held by the line cache.
    pub fn cached_lines(&self) -> usize {
        self.line_cache.len()
    }

    /// A batch timestamp: Unix ns, strictly increasing, so two batches never
    /// share one (a `LinkSpans` batch and the `IdentifierSpans` batch written
    /// beside it share theirs deliberately).
    fn next_batch_ts(&mut self) -> u64 {
        let now = crate::now_ns();
        self.last_batch_ts = now.max(self.last_batch_ts + 1);
        self.last_batch_ts
    }

    // ---- event text -----------------------------------------------------------

    /// Annotate the text of one outgoing session event, and take in the
    /// filesystem changes it reports. Returns the batches to write right
    /// after the event: for its text, `LinkSpans` of the file marks (only for
    /// an event a `LinkSpans` reader places on its own card, a thought) and
    /// `IdentifierSpans` of every mark; and the batches a file change yields
    /// through the miss table and retractions.
    pub fn annotate_event(&mut self, event: &SessionEvent) -> Vec<SessionEvent> {
        let mut out = Vec::new();
        // An edit tells the file-index source the file changed (it may have
        // just been created or deleted) and marks it modified in the session.
        if let Some(path) = changed_file_of(event) {
            if let Some(rel) = self.workspace_rel(&path) {
                if self.modified.insert(rel.clone()) {
                    self.modified_epoch += 1;
                }
                let update = files::update_for_changed_file(&self.root, &rel);
                out.extend(self.apply_update(&update));
            }
        }
        let Some((text, places_link_spans)) = event_text(event) else {
            return out;
        };
        if text.is_empty() {
            return out;
        }
        let event_timestamp = event.timestamp();
        let spans = self.annotate_text(&text, SPAN_ACTIVITY, |stage, miss| {
            stage.misses.insert(
                miss.key,
                MissAt::Event {
                    event_timestamp,
                    token: miss.token.into_boxed_str(),
                    start: miss.char_start as u32,
                    end: miss.char_end as u32,
                },
            );
        });
        if spans.is_empty() {
            return out;
        }
        let timestamp = self.next_batch_ts();
        if places_link_spans {
            let links: Vec<LinkSpan> = spans
                .iter()
                .filter(|s| s.id_kind == Kind::File.as_str().as_bytes())
                .map(|s| {
                    LinkSpan::activity(
                        s.start,
                        s.end,
                        s.targets.iter().map(IdentifierTarget::to_link_target).collect(),
                    )
                })
                .collect();
            if !links.is_empty() {
                out.push(SessionEvent::LinkSpans(SessionLinkSpansEvent {
                    source: SPAN_ACTIVITY,
                    spans: links,
                    timestamp,
                }));
            }
        }
        // A `Log` event's timestamp has millisecond resolution, and a command
        // that prints quickly yields several of them in one millisecond, so
        // its batch carries the text it counts characters of
        // (§ "Source-map format").
        let line_text = if matches!(event, SessionEvent::Log(_)) {
            text.clone().into_bytes()
        } else {
            Vec::new()
        };
        out.push(SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
            source: SPAN_ACTIVITY,
            spans: spans.to_vec(),
            timestamp,
            line_text,
            event_timestamp,
            retracted: Vec::new(),
        }));
        out
    }

    /// Annotate `text` as one line, file each miss with `file_miss`, and
    /// return its marks ready for the wire. A full-path file citation that
    /// misses is checked on disk first: a file the agent just created is
    /// added to the registry and the text annotated again.
    fn annotate_text(
        &mut self,
        text: &str,
        source: u8,
        mut file_miss: impl FnMut(&mut Self, ah_identifiers::Miss),
    ) -> Arc<[IdentifierSpan]> {
        let (marks, misses) = self.annotate_raw(text);
        let mut added = false;
        for miss in &misses {
            if miss.key.table == KeyTable::FileFull && self.root.join(&*miss.key.text).is_file() {
                let update = SourceUpdate::AddFile(miss.key.text.to_string());
                if matches!(self.registry.apply(&update), Ok(applied) if applied.added.is_some()) {
                    added = true;
                }
            }
        }
        let (marks, misses) = if added {
            self.annotate_raw(text)
        } else {
            (marks, misses)
        };
        for miss in misses {
            file_miss(self, miss);
        }
        self.wire_spans(text, &marks, source)
    }

    fn annotate_raw(&mut self, text: &str) -> (Vec<Mark>, Vec<ah_identifiers::Miss>) {
        let ctx = LookupContext {
            cwd_rel: self.cwd_rel.as_deref(),
            home: self.home.as_deref(),
        };
        let mut marks = Vec::new();
        let mut misses = Vec::new();
        let mut scratch = std::mem::take(&mut self.scratch);
        annotate_line_with_misses(
            &self.registry,
            &ctx,
            text,
            &mut scratch,
            &mut marks,
            &mut misses,
        );
        self.scratch = scratch;
        (marks, misses)
    }

    /// Turn marks of `text` into wire spans: targets ranked, each with its
    /// target key.
    fn wire_spans(&self, text: &str, marks: &[Mark], source: u8) -> Arc<[IdentifierSpan]> {
        let chars: Vec<char> = if marks.is_empty() {
            Vec::new()
        } else {
            text.chars().collect()
        };
        marks
            .iter()
            .filter_map(|mark| {
                let token: String = chars[mark.char_start..mark.char_end].iter().collect();
                let targets = self.wire_targets(mark.kind, &mark.entries, &token);
                (!targets.is_empty()).then(|| IdentifierSpan {
                    kind: source,
                    start: mark.char_start as u32,
                    end: mark.char_end as u32,
                    id_kind: mark.kind.as_str().as_bytes().to_vec(),
                    targets,
                })
            })
            .collect()
    }

    /// The targets of a mark of `kind` naming `entries`, cited as `token`.
    fn wire_targets(&self, kind: Kind, entries: &[EntryRef], token: &str) -> Vec<IdentifierTarget> {
        if kind == Kind::Url {
            return vec![IdentifierTarget {
                key: format!("url:{token}").into_bytes(),
                url: token.as_bytes().to_vec(),
                line: NO_POS,
                col: NO_POS,
                ..IdentifierTarget::default()
            }];
        }
        let (_, location) = token::split_location(token);
        let mut targets: Vec<(IdentifierTarget, RankKey)> = entries
            .iter()
            .filter_map(|entry| {
                let key = self.registry.target_key(*entry)?.into_bytes();
                let mut target = IdentifierTarget {
                    key,
                    line: NO_POS,
                    col: NO_POS,
                    ..IdentifierTarget::default()
                };
                let mut rank = RankKey::default();
                match self.registry.target(*entry)? {
                    Target::File(path) => {
                        target.path = path.as_bytes().to_vec();
                        target.exists = true;
                        target.modified_in_session = self.modified.contains(path);
                        target.line = location.line.unwrap_or(NO_POS);
                        target.col = location.col.unwrap_or(NO_POS);
                        rank = RankKey {
                            outside_cwd: !self.under_cwd(path),
                            not_modified: !target.modified_in_session,
                            len: path.len(),
                            age: Default::default(),
                            path: path.to_string(),
                        };
                    }
                    Target::Doc(doc) => {
                        target.path = doc.file.as_bytes().to_vec();
                        target.exists = true;
                        target.line = doc.line;
                        target.id = doc.id.as_bytes().to_vec();
                        rank.path = doc.file.to_string();
                    }
                    Target::Commit(id) => {
                        target.commit = hex(id).into_bytes();
                    }
                    Target::Session(id) => {
                        let canonical = ah_identifiers::registry::canonical_session_id(id);
                        target.short_id =
                            canonical.chars().take(8).collect::<String>().into_bytes();
                        target.session_id = canonical.into_bytes();
                        target.handle = self
                            .registry
                            .session_display_handle(*entry)
                            .unwrap_or_default()
                            .as_bytes()
                            .to_vec();
                    }
                }
                Some((target, rank))
            })
            .collect();
        if kind == Kind::File && targets.len() > 1 {
            // Most recently modified breaks ties left by the cheaper keys;
            // read only when there is a choice to rank.
            for (target, rank) in &mut targets {
                let path = self.root.join(String::from_utf8_lossy(&target.path).as_ref());
                rank.age =
                    std::fs::metadata(path).and_then(|m| m.modified()).map(std::cmp::Reverse).ok();
            }
            targets.sort_by(|a, b| a.1.cmp(&b.1));
        }
        targets.into_iter().map(|(target, _)| target).collect()
    }

    fn under_cwd(&self, path: &str) -> bool {
        match self.cwd_rel.as_deref().map(|c| c.trim_matches('/')) {
            Some(cwd) if !cwd.is_empty() => {
                path == cwd
                    || (path.starts_with(cwd) && path.as_bytes().get(cwd.len()) == Some(&b'/'))
            }
            _ => false,
        }
    }

    /// `path` (absolute, or relative to the root) as a workspace-relative
    /// path, when it lies in the workspace.
    fn workspace_rel(&self, path: &str) -> Option<String> {
        let candidate = Path::new(path);
        if candidate.is_absolute() {
            files::relative_path(&self.root, candidate)
        } else {
            let mut norm = String::new();
            token::normalize_rel_into(path, &mut norm).then_some(norm)
        }
    }

    // ---- registry updates -------------------------------------------------------

    /// Apply an update a source pushed, and return the batches it yields: for
    /// an addition, the marks the miss table's texts gain (a line's whole new
    /// span set, an event's added marks); for a removal, a retraction. The
    /// screen is re-annotated on the next grid run, because the generation
    /// changed.
    pub fn apply_update(&mut self, update: &SourceUpdate) -> Vec<SessionEvent> {
        let applied = match self.registry.apply(update) {
            Ok(applied) => applied,
            Err(error) => {
                warn!(%error, ?update, "registry refused a source update");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        if let Some(target) = applied.removed_target {
            self.pending = true;
            let timestamp = self.next_batch_ts();
            out.push(SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
                source: SPAN_ACTIVITY,
                spans: Vec::new(),
                timestamp,
                line_text: Vec::new(),
                event_timestamp: NO_EVENT_TIMESTAMP,
                retracted: vec![target.into_bytes()],
            }));
        }
        if applied.added.is_none() {
            return out;
        }
        self.pending = true;
        let mut lines: Vec<Arc<str>> = Vec::new();
        let mut events: Vec<(u64, Box<str>, u32, u32)> = Vec::new();
        for key in &applied.added_keys {
            for location in self.misses.take(key) {
                match location {
                    MissAt::Line { text } => {
                        if !lines.contains(&text) {
                            lines.push(text);
                        }
                    }
                    MissAt::Event {
                        event_timestamp,
                        token,
                        start,
                        end,
                    } => events.push((event_timestamp, token, start, end)),
                }
            }
        }
        for text in lines {
            if let Some(batch) = self.reannotate_line_text(&text) {
                out.push(batch);
            }
        }
        // Group an event's gained marks into one batch per event.
        events.sort_by_key(|(ts, _, start, _)| (*ts, *start));
        let mut index = 0;
        while index < events.len() {
            let event_timestamp = events[index].0;
            let mut spans = Vec::new();
            while index < events.len() && events[index].0 == event_timestamp {
                let (_, token, start, end) = &events[index];
                if let Some(span) = self.resolve_token_span(token, *start, *end) {
                    if !spans.iter().any(|s: &IdentifierSpan| s.start == span.start) {
                        spans.push(span);
                    }
                }
                index += 1;
            }
            if !spans.is_empty() {
                let timestamp = self.next_batch_ts();
                out.push(SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
                    source: SPAN_ACTIVITY,
                    spans,
                    timestamp,
                    line_text: Vec::new(),
                    event_timestamp,
                    retracted: Vec::new(),
                }));
            }
        }
        out
    }

    /// The span of `token` at `[start, end)` of an event's text, when it now
    /// resolves.
    fn resolve_token_span(&mut self, token: &str, start: u32, end: u32) -> Option<IdentifierSpan> {
        let candidate = Candidate {
            text: token,
            char_start: start as usize,
            char_end: end as usize,
            url: false,
        };
        let ctx = LookupContext {
            cwd_rel: self.cwd_rel.as_deref(),
            home: self.home.as_deref(),
        };
        let mut entries = Vec::new();
        let mut scratch = std::mem::take(&mut self.scratch);
        let kind = self.registry.resolve(&candidate, &ctx, &mut scratch, &mut entries);
        self.scratch = scratch;
        let kind = kind?;
        let targets = self.wire_targets(kind, &entries, token);
        (!targets.is_empty()).then(|| IdentifierSpan {
            kind: SPAN_ACTIVITY,
            start,
            end,
            id_kind: kind.as_str().as_bytes().to_vec(),
            targets,
        })
    }

    /// Annotate a line text again (it may have left the screen) and return
    /// its whole span set when it differs from the one last emitted for it.
    /// Written only as `IdentifierSpans`: the row it was on may since have
    /// been rewritten, and a `LinkSpans` batch would place its marks by row.
    fn reannotate_line_text(&mut self, text: &Arc<str>) -> Option<SessionEvent> {
        let spans = self.annotate_line_cached(text, true);
        let emitted = self.line_cache.get(text).and_then(|c| c.emitted.clone());
        if emitted.as_deref() == Some(&*spans) || (emitted.is_none() && spans.is_empty()) {
            return None;
        }
        self.line_cache.set_emitted(text, Arc::clone(&spans));
        let timestamp = self.next_batch_ts();
        Some(SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
            source: SPAN_TERMINAL,
            spans: spans.to_vec(),
            timestamp,
            line_text: text.as_bytes().to_vec(),
            event_timestamp: NO_EVENT_TIMESTAMP,
            retracted: Vec::new(),
        }))
    }

    /// The marks of a grid line's text: from the cache when computed in this
    /// generation (unless `force`), otherwise annotated, with its misses
    /// filed in the miss table once per text.
    fn annotate_line_cached(&mut self, text: &Arc<str>, force: bool) -> Arc<[IdentifierSpan]> {
        let generation = self.generation();
        if !force {
            if let Some(cached) = self.line_cache.get(text) {
                if cached.generation == generation {
                    return Arc::clone(&cached.spans);
                }
            }
        }
        let shared = Arc::clone(text);
        let spans = self.annotate_text(text, SPAN_TERMINAL, |stage, miss| {
            let already = stage.misses.contains(
                &miss.key,
                |location| matches!(location, MissAt::Line { text } if **text == *shared),
            );
            if !already {
                stage.misses.insert(
                    miss.key,
                    MissAt::Line {
                        text: Arc::clone(&shared),
                    },
                );
            }
        });
        // `annotate_text` may have added a file it found on disk.
        let generation = self.generation();
        self.line_cache.store(text, generation, Arc::clone(&spans));
        spans
    }

    // ---- the grid -------------------------------------------------------------

    /// Take in PTY output the recorder's grid has just processed, and run the
    /// stage over the grid unless it ran less than [`COALESCE_INTERVAL`] ago
    /// (then it runs at [`Self::deadline`]). Returns the batches to write.
    pub fn on_pty_output(
        &mut self,
        data: &[u8],
        grid: &crate::TerminalState,
        now: Instant,
    ) -> Vec<SessionEvent> {
        self.anchors.feed(data);
        self.pending = true;
        self.run_if_due(grid, now)
    }

    /// The grid changed size: every row's position changed.
    pub fn on_resize(&mut self) {
        self.emitted_rows.clear();
        self.pending = true;
    }

    /// When a coalesced run is due, if one is pending.
    pub fn deadline(&self) -> Option<Instant> {
        if !self.pending {
            return None;
        }
        Some(match self.last_run {
            Some(last) => last + COALESCE_INTERVAL,
            None => Instant::now(),
        })
    }

    /// Run the stage over the grid if a run is pending and due.
    pub fn run_if_due(&mut self, grid: &crate::TerminalState, now: Instant) -> Vec<SessionEvent> {
        if !self.pending {
            return Vec::new();
        }
        if let Some(last) = self.last_run {
            if now.saturating_duration_since(last) < COALESCE_INTERVAL {
                return Vec::new();
            }
        }
        self.run_grid(grid, now)
    }

    /// Run the stage over the grid now if a run is pending (the recording is
    /// ending: nothing would trigger the coalesced run).
    pub fn flush(&mut self, grid: &crate::TerminalState) -> Vec<SessionEvent> {
        if !self.pending {
            return Vec::new();
        }
        self.run_grid(grid, Instant::now())
    }

    /// Annotate the visible logical lines that are new on their row, or whose
    /// marks may have changed with the generation, and return their batches.
    fn run_grid(&mut self, grid: &crate::TerminalState, now: Instant) -> Vec<SessionEvent> {
        self.pending = false;
        self.last_run = Some(now);
        let screen = grid.parser().screen();
        // A viewer sharing the recorder's model may have scrolled it back: the
        // visible rows then start that many lines above the live screen.
        let first_abs = (grid
            .get_visible_line_absolute_index(crate::terminal_state::ScreenLineIndex(0))
            .as_usize() as u64)
            .saturating_sub(screen.scrollback() as u64);
        let lines = read_grid_lines(screen);
        let (cursor_row, _) = screen.cursor_position();
        let cursor_line = lines.iter().rposition(|line| line.first_row <= cursor_row).unwrap_or(0);
        let generation = self.generation();
        let mut rows_now = HashMap::with_capacity(lines.len());
        let mut out = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            let abs = first_abs + u64::from(line.first_row);
            let hash = text_hash(&line.text);
            rows_now.insert(abs, (hash, generation));
            if self.emitted_rows.get(&abs) == Some(&(hash, generation)) {
                continue;
            }
            if line.text.is_empty() {
                continue;
            }
            let text: Arc<str> = Arc::from(line.text.as_str());
            let spans = self.annotate_line_cached(&text, false);
            let emitted = self.line_cache.get(&text).and_then(|c| c.emitted.clone());
            let changed = match &emitted {
                Some(previous) => **previous != *spans,
                None => !spans.is_empty(),
            };
            if spans.is_empty() && !changed {
                continue;
            }
            // The newline-line this logical line was written as, counted back
            // from the cursor's, for the `LinkSpans` anchor.
            let anchor = (index <= cursor_line)
                .then(|| self.anchors.newlines.checked_sub((cursor_line - index) as u64))
                .flatten()
                .and_then(|n| self.anchors.start_of_printing(n, &line.text))
                .unwrap_or(UNKNOWN_ANCHOR_BYTE);
            let timestamp = self.next_batch_ts();
            let links = link_spans_of(&spans, line, first_abs, anchor);
            if !links.is_empty() {
                out.push(SessionEvent::LinkSpans(SessionLinkSpansEvent {
                    source: SPAN_TERMINAL,
                    spans: links,
                    timestamp,
                }));
            }
            out.push(SessionEvent::IdentifierSpans(SessionIdentifierSpansEvent {
                source: SPAN_TERMINAL,
                spans: spans.to_vec(),
                timestamp,
                line_text: line.text.as_bytes().to_vec(),
                event_timestamp: NO_EVENT_TIMESTAMP,
                retracted: Vec::new(),
            }));
            self.line_cache.set_emitted(&text, spans);
        }
        self.emitted_rows = rows_now;
        out
    }
}

impl AnnotationStage {
    /// The `LinkSpans` spans of the file marks on every line `grid` still
    /// holds (scrollback and screen), each at its absolute line index, with
    /// the line's characters as columns: what a viewer opened on a finished
    /// recording places by line. The lines are annotated through the line
    /// cache, so lines already annotated cost a lookup.
    pub fn link_spans_for_held_lines(&mut self, grid: &crate::TerminalState) -> Vec<LinkSpan> {
        let first = grid.first_line_index_in_memory().as_usize();
        let total = grid.total_output_lines_in_memory();
        let mut out = Vec::new();
        for index in first..first + total {
            let Some(content) = grid.line_content_by_line_index(crate::LineIndex(index)) else {
                continue;
            };
            if content.is_empty() {
                continue;
            }
            let text: Arc<str> = Arc::from(content.as_str());
            let spans = self.annotate_line_cached(&text, false);
            let line = u32::try_from(index).unwrap_or(u32::MAX);
            out.extend(
                spans.iter().filter(|s| s.id_kind == Kind::File.as_str().as_bytes()).map(|s| {
                    LinkSpan::terminal(
                        line,
                        s.start,
                        s.end,
                        0,
                        s.targets.iter().map(IdentifierTarget::to_link_target).collect(),
                    )
                }),
            );
        }
        out
    }
}

/// The `LinkSpans` spans of a grid line's file marks: one per row a mark's
/// cells are on, at the row's absolute index and the cells' columns.
fn link_spans_of(
    spans: &[IdentifierSpan],
    line: &GridLine,
    first_abs: u64,
    anchor: u64,
) -> Vec<LinkSpan> {
    let mut out = Vec::new();
    for span in spans.iter().filter(|s| s.id_kind == Kind::File.as_str().as_bytes()) {
        let targets: Vec<LinkTarget> =
            span.targets.iter().map(IdentifierTarget::to_link_target).collect();
        let cells = &line.cells[span.start as usize..(span.end as usize).min(line.cells.len())];
        let mut segment: Option<(u16, u16, u16)> = None; // (row, first col, last col)
        let flush = |segment: (u16, u16, u16), out: &mut Vec<LinkSpan>| {
            let (row, first, last) = segment;
            // A row other than the line's first has no newline anchor of its
            // own; it is placed by its absolute row.
            let anchor_byte = if row == line.first_row {
                anchor
            } else {
                UNKNOWN_ANCHOR_BYTE
            };
            out.push(LinkSpan::terminal(
                u32::try_from(first_abs + u64::from(row)).unwrap_or(u32::MAX),
                u32::from(first),
                u32::from(last) + 1,
                anchor_byte,
                targets.clone(),
            ));
        };
        for &(row, col) in cells {
            segment = match segment {
                Some((r, first, _)) if r == row => Some((r, first, col)),
                Some(done) => {
                    flush(done, &mut out);
                    Some((row, col, col))
                }
                None => Some((row, col, col)),
            };
        }
        if let Some(done) = segment {
            flush(done, &mut out);
        }
    }
    out
}

/// How a file candidate ranks: under the agent's cwd first, then modified in
/// the session, then the shortest path, then the most recently modified,
/// then the path itself, so the order is deterministic for a snapshot
/// (§ "The annotation stage", file kind resolution).
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct RankKey {
    outside_cwd: bool,
    not_modified: bool,
    len: usize,
    age: Option<std::cmp::Reverse<std::time::SystemTime>>,
    path: String,
}

fn text_hash(text: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The text field of an event the stage annotates, and whether a `LinkSpans`
/// reader places that event's activity spans on the event's own card (the
/// WebUI attaches an activity `LinkSpans` batch to the latest thought or
/// command card before it, so a batch for another event's text would land on
/// the wrong card).
fn event_text(event: &SessionEvent) -> Option<(String, bool)> {
    let text = ah_rest_api_contract::link_map::annotated_event_text(event)?;
    Some((text, matches!(event, SessionEvent::Thought(_))))
}

/// The workspace file an event reports changed or touched.
fn changed_file_of(event: &SessionEvent) -> Option<String> {
    let path = match event {
        SessionEvent::FileEdit(e) => &e.file_path,
        SessionEvent::Diff(e) => &e.path,
        _ => return None,
    };
    let path = String::from_utf8_lossy(path).into_owned();
    (!path.is_empty()).then_some(path)
}

/// A shared stage for the workspace at `root`, or `None` (logged) when the
/// workspace cannot be walked: the recording then carries no marks, as one
/// made without a workspace root.
pub fn shared_stage_for_workspace(root: &Path) -> Option<SharedAnnotationStage> {
    match AnnotationStage::new(StageConfig::for_workspace(root)) {
        Ok(stage) => Some(stage.shared()),
        Err(error) => {
            warn!(root = %root.display(), %error, "cannot load the workspace for the annotation stage");
            None
        }
    }
}

/// Resolve one token a user selected by hand against the workspace at
/// `root`: the single-token lookup behind `POST
/// /api/v1/sessions/{id}/resolve-path` (§ "Transport"). It uses the stage's
/// registry and ranking, so an ad-hoc lookup agrees with the marks; it scans
/// no text.
pub fn resolve_path_token(
    root: &Path,
    cwd_rel: Option<&str>,
    token: &str,
) -> std::io::Result<Vec<LinkTarget>> {
    let mut config = StageConfig::for_workspace(root);
    config.cwd_rel = cwd_rel.map(str::to_string);
    let stage = AnnotationStage::new(config)?;
    let token = token.trim();
    let candidate = Candidate {
        text: token,
        char_start: 0,
        char_end: token.chars().count(),
        url: false,
    };
    let mut entries = Vec::new();
    let mut scratch = Scratch::default();
    let ctx = LookupContext {
        cwd_rel: stage.cwd_rel.as_deref(),
        home: stage.home.as_deref(),
    };
    let kind = stage.registry.resolve(&candidate, &ctx, &mut scratch, &mut entries);
    if kind != Some(Kind::File) {
        return Ok(Vec::new());
    }
    Ok(stage
        .wire_targets(Kind::File, &entries, token)
        .iter()
        .map(IdentifierTarget::to_link_target)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks(path: &str) -> Arc<[IdentifierSpan]> {
        Arc::from(vec![IdentifierSpan {
            kind: SPAN_TERMINAL,
            start: 0,
            end: path.len() as u32,
            id_kind: b"file".to_vec(),
            targets: vec![IdentifierTarget {
                key: format!("file:{path}").into_bytes(),
                path: path.as_bytes().to_vec(),
                exists: true,
                ..IdentifierTarget::default()
            }],
        }])
    }

    /// The line cache never counts more than its bound, the span sets it
    /// keeps as "last emitted" included, and drops the oldest lines first.
    #[test]
    fn test_line_cache_counts_everything_it_keeps_within_its_bound() {
        let bound = 8 * 1024;
        let mut cache = LineCache::new(bound);
        for n in 0..1_000 {
            let text: Arc<str> = Arc::from(format!("line {n} cites src/lib.rs"));
            cache.store(&text, 1, marks("src/lib.rs"));
            // Emitted in an earlier generation: a separate allocation that
            // the cache keeps beside the current marks.
            cache.set_emitted(&text, marks("src/lib.rs"));
            cache.store(&text, 2, marks("src/lib.rs"));
            assert!(
                cache.bytes() <= bound,
                "after line {n}: {} bytes > {bound}",
                cache.bytes()
            );
        }
        let counted: usize = cache.lines.values().map(|line| line.size).sum();
        assert_eq!(counted, cache.bytes(), "the running total is the sum");
        assert!(
            cache.get("line 0 cites src/lib.rs").is_none(),
            "oldest dropped"
        );
        assert!(
            cache.get("line 999 cites src/lib.rs").is_some(),
            "newest kept"
        );
        // A line whose emitted set is its current marks counts them once.
        let text: Arc<str> = Arc::from("shared marks");
        let spans = marks("src/lib.rs");
        let mut single = LineCache::new(bound);
        single.store(&text, 1, Arc::clone(&spans));
        let before = single.bytes();
        single.set_emitted(&text, spans);
        assert_eq!(single.bytes(), before);
    }
}
