// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Executor-side eager file-link resolver + source-map producer.
//!
//! This is the workspace-co-located engine described in
//! `specs/Click-To-Open-File.md` (§"Resolution (the executor's eager
//! filter)"). It:
//!
//! 1. Builds a **workspace filename index** (`basename -> [relative paths]`) by
//!    walking the workspace tree at the viewed snapshot, honoring ignore rules.
//! 2. Scans produced content — activity text and, via [`TerminalLinkScanner`],
//!    terminal grid lines — for path-shaped tokens.
//! 3. Resolves each token with the **filename-first + prefix-filter** algorithm,
//!    ranks candidates (cwd-first, session-modified, shortest path,
//!    lexicographic) and emits `0` / `1` / `many` targets as
//!    [`ah_rest_api_contract::LinkSpan`]s.
//!
//! The `ah serve` broker never resolves; it only relays the spans (which live in
//! the AHR alongside `RecData`, so replay linkifies for free).

use ah_rest_api_contract::{LinkSpan, LinkTarget};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// A workspace filename index: `basename -> [workspace-relative paths]`.
///
/// Built once per `(session, snapshot)` and cached by the caller; covers the
/// whole workspace (not just modified files).
#[derive(Clone, Debug, Default)]
pub struct WorkspaceIndex {
    root: PathBuf,
    by_basename: HashMap<String, Vec<String>>,
    all: HashSet<String>,
}

/// Directory / file names that never participate in path resolution. This is a
/// pragmatic ignore filter (VCS metadata + common build/vendor dirs + dotfiles)
/// standing in for full `.gitignore` parsing without adding a new dependency.
fn is_ignored_component(name: &str) -> bool {
    matches!(name, ".git" | "target" | "node_modules" | ".hg" | ".svn") || name.starts_with('.')
}

impl WorkspaceIndex {
    /// Build an index by walking `root` recursively, honoring ignore rules.
    pub fn build(root: &Path) -> std::io::Result<Self> {
        let root = root.to_path_buf();
        let mut index = WorkspaceIndex {
            root: root.clone(),
            ..Default::default()
        };
        let mut stack = vec![root.clone()];
        while let Some(dir) = stack.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(e) => e,
                Err(_) => continue,
            };
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if is_ignored_component(&name) {
                    continue;
                }
                let path = entry.path();
                let file_type = match entry.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if file_type.is_dir() {
                    stack.push(path);
                } else if file_type.is_file() {
                    if let Ok(rel) = path.strip_prefix(&root) {
                        index.insert(rel);
                    }
                }
            }
        }
        Ok(index)
    }

    /// Build an index directly from workspace-relative path strings. Used for
    /// deterministic tests and for callers that already hold a file list.
    pub fn from_paths<I, S>(root: impl Into<PathBuf>, paths: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut index = WorkspaceIndex {
            root: root.into(),
            ..Default::default()
        };
        for p in paths {
            index.insert(Path::new(p.as_ref()));
        }
        index
    }

    fn insert(&mut self, rel: &Path) {
        let rel_norm = normalize_rel(&rel.to_string_lossy());
        if rel_norm.is_empty() {
            return;
        }
        let base = basename(&rel_norm).to_string();
        self.by_basename.entry(base).or_default().push(rel_norm.clone());
        self.all.insert(rel_norm);
    }

    /// Candidate relative paths sharing a basename.
    pub fn candidates(&self, base: &str) -> &[String] {
        self.by_basename.get(base).map(|v| v.as_slice()).unwrap_or(&[])
    }

    /// Whether a workspace-relative path exists in the index.
    pub fn contains(&self, rel: &str) -> bool {
        self.all.contains(&normalize_rel(rel))
    }

    /// The workspace root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Number of indexed files.
    pub fn len(&self) -> usize {
        self.all.len()
    }

    /// Whether the index is empty.
    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }
}

/// Normalize a relative path: `/`-separators, drop a leading `./`, collapse
/// `.` segments, resolve interior `..` where possible.
fn normalize_rel(p: &str) -> String {
    let p = p.replace('\\', "/");
    let mut out: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    out.join("/")
}

fn basename(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// A path-shaped token detected in produced content, with its char range in the
/// (ANSI-stripped) source string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathToken {
    /// Inclusive char start of the token in the scanned string.
    pub char_start: usize,
    /// Exclusive char end of the token.
    pub char_end: usize,
    /// The raw token text (surrounding punctuation already trimmed).
    pub raw: String,
}

/// Strip ANSI/OSC escape sequences (CSI, OSC, simple Fe) from `input`,
/// returning clean text. Mirrors `ah_agents::output_matchers::strip_ansi_codes`
/// but kept dependency-free here for the executor scanner.
pub fn strip_ansi(input: &str) -> String {
    if !input.contains('\x1b') {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                while let Some(&ch) = chars.peek() {
                    chars.next();
                    if ('\x40'..='\x7e').contains(&ch) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                while let Some(ch) = chars.next() {
                    if ch == '\x07' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

/// True if `token` obviously is not a path (URL scheme, flag, empty).
fn is_obvious_non_path(token: &str) -> bool {
    if token.is_empty() {
        return true;
    }
    if token.starts_with('-') {
        return true; // flag like --foo / -v
    }
    if token.contains("://") {
        return true; // URL
    }
    // scheme:word (e.g. https:, mailto:) but NOT drive letters or line suffix
    if let Some(idx) = token.find(':') {
        let scheme = &token[..idx];
        let rest = &token[idx + 1..];
        if !scheme.is_empty()
            && scheme.chars().all(|c| c.is_ascii_alphabetic())
            && scheme.len() > 1
            && !rest.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
            && !rest.starts_with('/')
            && !rest.starts_with('\\')
        {
            // e.g. "mailto:foo" — but allow "src/foo.rs:3" (rest starts digit)
            // and "C:/x" handled below. Only reject when the scheme is a word
            // and the rest is not a line suffix / path.
            if !token.contains('/') {
                return true;
            }
        }
    }
    false
}

/// Split a trailing location suffix (`:line`, `:line:col`, `#Lline`) off a
/// path token. Returns `(path, line, col)`.
fn split_location(token: &str) -> (&str, Option<u32>, Option<u32>) {
    // #Lline form (e.g. GitHub deep link).
    if let Some(idx) = token.rfind("#L") {
        let (path, rest) = token.split_at(idx);
        if let Ok(line) = rest[2..].parse::<u32>() {
            return (path, Some(line), None);
        }
    }
    // :line[:col] form. `rsplitn(3, ':')` yields reversed parts [col, line, head].
    let parts: Vec<&str> = token.rsplitn(3, ':').collect();
    if let [c, l, _head] = parts.as_slice() {
        if let (Ok(col), Ok(line)) = (c.parse::<u32>(), l.parse::<u32>()) {
            let path_len = token.len() - (c.len() + 1 + l.len() + 1);
            return (&token[..path_len], Some(line), Some(col));
        }
    }
    let parts2: Vec<&str> = token.rsplitn(2, ':').collect();
    if let [l, head] = parts2.as_slice() {
        if let Ok(line) = l.parse::<u32>() {
            if !head.is_empty() {
                let path_len = token.len() - (l.len() + 1);
                return (&token[..path_len], Some(line), None);
            }
        }
    }
    (token, None, None)
}

/// Trim surrounding quotes / brackets / trailing sentence punctuation.
fn trim_token(token: &str) -> &str {
    let token = token.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';'
        )
    });
    // Strip a trailing sentence period (e.g. `see foo.rs.`) — file extensions
    // never end in `.`, so this is safe.
    token.trim_end_matches('.')
}

/// Whether a normalized path token is shaped like a file path worth resolving.
fn looks_like_path(path: &str) -> bool {
    if path.is_empty() {
        return false;
    }
    if path.contains('/') {
        return true;
    }
    // bare filename must have an extension containing at least one letter
    if let Some(dot) = path.rfind('.') {
        let ext = &path[dot + 1..];
        if !ext.is_empty() && ext.len() <= 8 && ext.chars().any(|c| c.is_ascii_alphabetic()) {
            return true;
        }
    }
    false
}

/// Scan a plain-text string for path-shaped tokens with their char ranges.
pub fn scan_path_tokens(text: &str) -> Vec<PathToken> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        // Skip whitespace.
        if chars[i].is_whitespace() {
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        let end = i;
        let raw: String = chars[start..end].iter().collect();
        let trimmed = trim_token(&raw);
        if trimmed.is_empty() {
            continue;
        }
        // Compute how much leading/trailing punctuation we trimmed so the char
        // range still points at the trimmed token.
        let lead = raw.chars().take_while(|c| !trimmed.starts_with(*c)).count();
        let trimmed_char_len = trimmed.chars().count();
        let tok_start = start + lead;
        let tok_end = tok_start + trimmed_char_len;
        if is_obvious_non_path(trimmed) {
            continue;
        }
        let (path_part, _l, _c) = split_location(trimmed);
        let norm = normalize_rel(path_part);
        if !looks_like_path(&norm) {
            continue;
        }
        tokens.push(PathToken {
            char_start: tok_start,
            char_end: tok_end,
            raw: trimmed.to_string(),
        });
    }
    tokens
}

/// Resolve a single trimmed token against the index + context into ranked
/// targets. Empty vec = not a link.
pub fn resolve_token(
    index: &WorkspaceIndex,
    cwd_rel: Option<&str>,
    modified: &HashSet<String>,
    token: &str,
) -> Vec<LinkTarget> {
    if is_obvious_non_path(token) {
        return Vec::new();
    }
    let (path_part, line, col) = split_location(token);
    let norm = normalize_rel(path_part);
    if !looks_like_path(&norm) {
        return Vec::new();
    }

    // Absolute path within the workspace root.
    let is_absolute = path_part.starts_with('/') || path_part.starts_with('\\');
    let mut matches: Vec<String> = if is_absolute {
        let abs = Path::new(path_part);
        if let Ok(rel) = abs.strip_prefix(index.root()) {
            let rel = normalize_rel(&rel.to_string_lossy());
            if index.contains(&rel) {
                vec![rel]
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        let base = basename(&norm);
        let candidates: Vec<String> = index.candidates(base).to_vec();
        if norm.contains('/') {
            // Prefix filter: keep candidates whose path ends with the cited
            // suffix `.../<norm>` (or equals it).
            candidates
                .into_iter()
                .filter(|p| p == &norm || p.ends_with(&format!("/{norm}")))
                .collect()
        } else {
            candidates
        }
    };

    // Rank: cwd-first, session-modified, shortest path, then lexicographic.
    matches.sort_by(|a, b| {
        let under_cwd =
            |p: &str| cwd_rel.map(|c| !c.is_empty() && path_under(p, c)).unwrap_or(false);
        let key = |p: &String| (!under_cwd(p), !modified.contains(p), p.len(), p.clone());
        key(a).cmp(&key(b))
    });

    matches
        .into_iter()
        .map(|rel| {
            let mut t = LinkTarget::new(rel.clone(), true);
            t.modified_in_session = modified.contains(&rel);
            if let Some(l) = line {
                t.line = l;
            }
            if let Some(c) = col {
                t.col = c;
            }
            t
        })
        .collect()
}

fn path_under(path: &str, dir: &str) -> bool {
    let dir = normalize_rel(dir);
    if dir.is_empty() {
        return true;
    }
    path == dir || path.starts_with(&format!("{dir}/"))
}

/// A stateful resolver bound to a workspace index + session context.
#[derive(Clone, Debug)]
pub struct LinkResolver {
    index: WorkspaceIndex,
    cwd_rel: Option<String>,
    modified: HashSet<String>,
}

impl LinkResolver {
    /// Build a resolver.
    pub fn new(index: WorkspaceIndex, cwd_rel: Option<String>, modified: HashSet<String>) -> Self {
        Self {
            index,
            cwd_rel,
            modified,
        }
    }

    /// The underlying workspace index.
    pub fn index(&self) -> &WorkspaceIndex {
        &self.index
    }

    /// Resolve one token (already trimmed) into ranked targets.
    pub fn resolve(&self, token: &str) -> Vec<LinkTarget> {
        resolve_token(&self.index, self.cwd_rel.as_deref(), &self.modified, token)
    }

    /// Scan a plain-text activity string and produce `SPAN_ACTIVITY` link spans
    /// (char ranges). ANSI is stripped first; offsets are relative to the
    /// stripped text the client renders.
    pub fn resolve_activity_text(&self, text: &str) -> Vec<LinkSpan> {
        let clean = strip_ansi(text);
        let mut spans = Vec::new();
        for token in scan_path_tokens(&clean) {
            let targets = self.resolve(&token.raw);
            if targets.is_empty() {
                continue; // zero targets → no span (text stays inert)
            }
            spans.push(LinkSpan::activity(
                token.char_start as u32,
                token.char_end as u32,
                targets,
            ));
        }
        spans
    }

    /// Scan one plain terminal grid line and produce `SPAN_TERMINAL` link spans
    /// anchored to `line_index` / `anchor_byte`. Column offsets are char columns
    /// within the line.
    pub fn resolve_terminal_line(
        &self,
        line_content: &str,
        line_index: u32,
        anchor_byte: u64,
    ) -> Vec<LinkSpan> {
        let mut spans = Vec::new();
        for token in scan_path_tokens(line_content) {
            let targets = self.resolve(&token.raw);
            if targets.is_empty() {
                continue;
            }
            spans.push(LinkSpan::terminal(
                line_index,
                token.char_start as u32,
                token.char_end as u32,
                anchor_byte,
                targets,
            ));
        }
        spans
    }
}

/// Spans emitted for one terminal line at a boundary (`\n` finalize or `\r`
/// overwrite).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineSpans {
    /// Absolute vt100 line index.
    pub line_index: u32,
    /// PTY byte offset of the line's first byte.
    pub anchor_byte: u64,
    /// The link spans for this rendering of the line.
    pub spans: Vec<LinkSpan>,
}

/// The most characters of one line a [`TerminalLinkScanner`] keeps: 4096,
/// 16 KiB as `char`s. Escape-sequence bytes count toward it, as the scanner does
/// not strip them, so a heavily styled line, or a full-screen frame drawn with
/// cursor movements and no newline, reaches it with fewer visible columns. A
/// line that outgrows it is dropped: the scanner keeps and scans none of it,
/// and emits nothing for it, until its newline (specs/Process-Memory-Bounds.md,
/// PMB-AREQ1, "The terminal link scanner's line").
const MAX_LINE_CHARS: usize = 4096;

/// A lightweight terminal-line link scanner.
///
/// Consumes PTY bytes and tracks the current line under a simplified overwrite
/// model: printable bytes write at the cursor column, `\r` returns the cursor to
/// column 0 (subsequent bytes overwrite), and `\n` advances to a new line. When
/// a line is overwritten (`\r`) or finalized (`\n`) its link spans are
/// (re-)emitted against the live content, anchored to the live line index /
/// `anchor_byte` — mirroring how snapshot associations track the active line
/// (see `specs/ah-agent-record.md` §7).
///
/// The recorder and the daemon's executor run every byte of a session's output
/// through a scanner, outside the sandbox's memory limit, so what the output
/// can make it hold and do is bounded (specs/Process-Memory-Bounds.md,
/// PMB-AREQ1, "The terminal link scanner's line"):
///
/// - **Memory.** It keeps at most [`MAX_LINE_CHARS`] characters of a line; a
///   longer line is dropped until its newline. Byte offsets and line indices
///   keep counting through it.
/// - **Work.** A line is scanned only when it changed since its last scan: at
///   its newline, and at a `\r` once at least as many characters were written
///   since its last scan as it holds, so a re-scan is paid for by the output
///   that redrew the line. Each character of output thus pays for at most two
///   scanned ([`Self::chars_scanned`]), however many `\r` follow a line.
/// - **Emissions.** Each is the result of such a scan, so a redraw that leaves
///   the line as it was, or a bare `\r`, emits nothing; the daemon stores each
///   emission as a session event. What one emission holds is not yet bounded:
///   a token resolves to a target for every indexed file with its basename.
///
/// A redraw that rewrites only part of a line is therefore emitted at the next
/// `\r` that completes a full redraw's worth of output, or at its newline.
pub struct TerminalLinkScanner {
    resolver: LinkResolver,
    /// The line being written, one `char` per column: at most
    /// [`MAX_LINE_CHARS`].
    grid: Vec<char>,
    col: usize,
    line_index: u32,
    anchor_byte: u64,
    global_byte: u64,
    /// The line outgrew [`MAX_LINE_CHARS`]: none of it is kept or scanned
    /// until its newline.
    overlong: bool,
    /// The line changed since it was last scanned.
    changed: bool,
    /// The characters written into the line since it was last scanned, which
    /// pay for a re-scan at a `\r`.
    written: usize,
    /// The characters handed to the resolver so far.
    chars_scanned: u64,
}

impl TerminalLinkScanner {
    /// Build a scanner over a resolver, starting at line 0 / byte 0.
    pub fn new(resolver: LinkResolver) -> Self {
        Self {
            resolver,
            grid: Vec::new(),
            col: 0,
            line_index: 0,
            anchor_byte: 0,
            global_byte: 0,
            overlong: false,
            changed: false,
            written: 0,
            chars_scanned: 0,
        }
    }

    /// The characters the scanner has handed to its resolver so far: at most
    /// twice the characters it was fed.
    pub fn chars_scanned(&self) -> u64 {
        self.chars_scanned
    }

    fn current_line(&self) -> String {
        self.grid.iter().collect()
    }

    /// Scan the line as it now stands, returning its spans if it has any.
    fn scan_line(&mut self) -> Option<LineSpans> {
        self.changed = false;
        self.written = 0;
        self.chars_scanned += self.grid.len() as u64;
        let content = self.current_line();
        let spans =
            self.resolver.resolve_terminal_line(&content, self.line_index, self.anchor_byte);
        if spans.is_empty() {
            None
        } else {
            Some(LineSpans {
                line_index: self.line_index,
                anchor_byte: self.anchor_byte,
                spans,
            })
        }
    }

    /// Write one character at the cursor, unless the line is being dropped.
    fn write(&mut self, c: char) {
        if self.overlong {
            return;
        }
        if self.col < self.grid.len() {
            if self.grid[self.col] != c {
                self.grid[self.col] = c;
                self.changed = true;
            }
        } else if self.grid.len() < MAX_LINE_CHARS {
            self.grid.push(c);
            self.changed = true;
        } else {
            // The line outgrew the cap: drop it until its newline. What it
            // emitted before stays emitted, as for any overwrite.
            self.overlong = true;
            self.changed = false;
            self.grid.clear();
            return;
        }
        self.col += 1;
        self.written = self.written.saturating_add(1);
    }

    /// Feed PTY bytes, returning any link-span emissions produced at line
    /// boundaries or overwrites.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<LineSpans> {
        let mut emissions = Vec::new();
        let text = String::from_utf8_lossy(bytes);
        for ch in text.chars() {
            let ch_len = ch.len_utf8() as u64;
            match ch {
                '\n' => {
                    // The line is finalized: emit it unless its last scan
                    // already saw it as it stands.
                    if self.changed {
                        emissions.extend(self.scan_line());
                    }
                    self.global_byte += ch_len;
                    self.grid.clear();
                    self.col = 0;
                    self.line_index = self.line_index.saturating_add(1);
                    self.anchor_byte = self.global_byte;
                    self.overlong = false;
                    self.changed = false;
                    self.written = 0;
                }
                '\r' => {
                    // Overwrite point: re-emit the line as it currently stands,
                    // then move the cursor back to column 0. Only a line that
                    // changed is re-scanned, and only once the output since its
                    // last scan has paid for it (see the type's documentation).
                    if self.changed && self.written >= self.grid.len() {
                        emissions.extend(self.scan_line());
                    }
                    self.global_byte += ch_len;
                    self.col = 0;
                }
                c => {
                    self.write(c);
                    self.global_byte += ch_len;
                }
            }
        }
        emissions
    }

    /// Flush the current (unterminated) line, emitting its spans if any and
    /// if its last scan did not already see it as it stands.
    pub fn flush(&mut self) -> Option<LineSpans> {
        if self.changed { self.scan_line() } else { None }
    }
}
