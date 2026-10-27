// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **accessibility snapshot** of the focused window (SAA-AREQ3, text
//! first), and the redacted display frame for pixel-only window detection,
//! with every exclusion applied before anything leaves this module
//! (SAA-AREQ5).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "Layer 1: capture building
//! blocks" and § "Capture building blocks as implemented (SDS15)".
//!
//! # One snapshot
//!
//! [`capture_focused`] reads the focused window through a
//! [`SnapshotSource`] (GuiAssert on Linux, AT-SPI underneath; the native AX
//! and UI Automation readers on macOS and Windows) in this order:
//!
//! 1. the pause gate (and `[screen-activity] paused`): paused captures read
//!    nothing;
//! 2. the window list, and the focused window's accessibility tree; a tree
//!    that cannot be read (an AT-SPI timeout) excludes the window as an
//!    unknown state **before any pixel is taken**;
//! 3. the window verdict ([`ExclusionPolicy::assess`]): a private window, a
//!    deny-listed application or URL, a capture-protected surface is
//!    excluded, and nothing but the reason is returned;
//! 4. the pause gate again (a pause during the first read takes no pixel),
//!    then the pixels of the window, if asked for;
//! 5. a **second** read of the window list and tree. Focus that moved to
//!    another window discards the whole snapshot (the pixels may be of the
//!    wrong window). A window that became private or deny-listed meanwhile
//!    is excluded. A field that became secure meanwhile is removed like one
//!    that was secure from the start: its text from the first read is
//!    dropped and its bounds from both reads are blanked. When the first
//!    read has no node of that field's role and bounds at its path (the
//!    tree shifted), the snapshot is discarded, since the field's text could
//!    not be found in the first read;
//! 6. the pause gate again: a pause that landed during the capture, even one
//!    already lifted, discards it;
//! 7. redaction **in memory**: every secure field's bounds and every window
//!    in front of the focused one are blanked. Pixels are withheld entirely
//!    when a secure field's bounds are unknown or the tree was truncated
//!    (an unread part of the tree may hold a secure field);
//! 8. text: the tree's text, secure subtrees removed. Only when that has no
//!    usable text does OCR read the **redacted** frame.
//!
//! Raw frames never leave this module: [`CapturedFrame`] goes in,
//! [`RedactedFrame`] (constructible only here) comes out, and OCR, SSIM and
//! encoding take only the latter.

use ah_desktop_guiassert::contract::{Node, TreeData, Window};
use serde::Serialize;

use crate::accessibility::{FlatNode, reduce};
use crate::exclusions::{
    ADDRESS_BAR_NAMES, ExclusionPolicy, ExclusionReason, PauseGate, UrlFact, WindowFacts,
    WindowVerdict, is_secure_field,
};
use crate::frame::{FrameError, Placement, RgbaFrame};

/// The most tree nodes a snapshot reads (the SDS14 benchmark's bound).
pub const DEFAULT_MAX_NODES: u32 = 5_000;

/// Image pixels added around every blanked rectangle, for antialiased edges
/// and focus rings.
pub const REDACTION_MARGIN_PX: i64 = 2;

/// Roles whose name is the window or application title, not content.
const FRAME_ROLES: &[&str] = &["application", "window", "dialog", "frame"];

/// What went wrong reading a [`SnapshotSource`]. Messages never carry window
/// content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// The platform did not answer in time (an AT-SPI call to a hung
    /// application).
    #[error("timed out: {0}")]
    Timeout(String),
    /// The platform cannot do this (no pixel capture, no OCR).
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Failed(String),
}

/// A frame as captured, **before** redaction. Only a [`SnapshotSource`]
/// makes one and only this module consumes one.
pub struct CapturedFrame {
    pub frame: RgbaFrame,
    pub placement: Placement,
}

/// A frame with every exclusion applied. Only this module makes one, so a
/// value of this type is proof that the redaction ran.
#[derive(Debug, Clone)]
pub struct RedactedFrame {
    frame: RgbaFrame,
    placement: Placement,
}

impl RedactedFrame {
    /// The pixels.
    pub fn frame(&self) -> &RgbaFrame {
        &self.frame
    }

    /// Where the frame sits on the desktop.
    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// The frame as PNG.
    pub fn encode_png(&self) -> Result<Vec<u8>, FrameError> {
        self.frame.encode_png()
    }
}

/// OCR output, boxes in desktop coordinates.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct OcrWord {
    pub text: String,
    pub confidence: f64,
    pub bounds: [f64; 4],
}

/// What OCR read from a redacted frame.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OcrText {
    pub text: String,
    pub words: Vec<OcrWord>,
}

/// Where a snapshot reads the desktop from.
pub trait SnapshotSource {
    /// Every on-screen window, **front to back** (GuiAssert's order).
    fn windows(&mut self) -> Result<Vec<Window>, SourceError>;
    /// The accessibility tree of `window`, at most `max_nodes` nodes.
    fn window_tree(&mut self, window: &Window, max_nodes: u32) -> Result<TreeData, SourceError>;
    /// The pixels of `window`'s rectangle (which, without compositing, may
    /// include windows in front of it).
    fn capture_window(&mut self, window: &Window) -> Result<CapturedFrame, SourceError>;
    /// The pixels of the primary display.
    fn capture_display(&mut self) -> Result<CapturedFrame, SourceError>;
    /// OCR over a redacted frame.
    fn ocr(&mut self, frame: &RedactedFrame) -> Result<OcrText, SourceError>;
    /// Whether the platform protects `window` from capture; `None` when it
    /// cannot say (which excludes the window).
    fn capture_protected(&mut self, window: &Window) -> Option<bool>;
    /// Every identity of `window`'s application (see
    /// [`default_identities`]).
    fn identities(&mut self, window: &Window) -> Vec<String> {
        default_identities(window)
    }
}

/// The application id and the application name of a window, without
/// duplicates or empties.
pub fn default_identities(window: &Window) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for candidate in [window.app_id.as_deref(), Some(window.app.as_str())].into_iter().flatten() {
        let candidate = candidate.trim();
        if !candidate.is_empty() && !out.iter().any(|o| o == candidate) {
            out.push(candidate.to_string());
        }
    }
    out
}

/// What a snapshot reads and produces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotOptions {
    /// Capture the window's (redacted) pixels.
    pub pixels: bool,
    /// Run OCR when the tree has no usable text (needs `pixels`).
    pub ocr: bool,
    /// The most tree nodes read.
    pub max_nodes: u32,
    /// The fewest letters or digits the tree must carry, beyond the window
    /// title, for its text to count as usable.
    pub min_usable_chars: usize,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            pixels: true,
            ocr: true,
            max_nodes: DEFAULT_MAX_NODES,
            min_usable_chars: 1,
        }
    }
}

/// Where a snapshot's text came from (SAA-AREQ3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum TextSource {
    Accessibility,
    Ocr,
    None,
}

/// Why a snapshot carries no pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum PixelsWithheld {
    /// The caller did not ask for pixels.
    NotRequested,
    /// The platform could not capture them.
    CaptureUnavailable,
    /// A secure field is showing but its bounds are unknown, so it cannot be
    /// blanked.
    SecureFieldWithoutBounds,
    /// The tree was truncated: an unread part may hold a secure field.
    TreeTruncated,
}

/// What was removed from a snapshot.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Redactions {
    /// Secure fields removed from the text and blanked in the pixels.
    pub secure_fields: u32,
    /// Windows in front of the captured one that were blanked.
    pub covering_windows: u32,
    pub pixels_withheld: Option<PixelsWithheld>,
}

/// The snapshot of an allowed window.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowSnapshot {
    pub window_id: String,
    pub app_id: Option<String>,
    pub app_name: String,
    pub title: Option<String>,
    /// The browser address bar's text, for a browser window.
    pub url: Option<String>,
    pub bounds: [i64; 4],
    /// The tree's nodes in reading order, secure fields removed.
    pub nodes: Vec<FlatNode>,
    /// The visible text: the tree's, or OCR's when the tree has none.
    pub text: String,
    pub text_source: TextSource,
    pub ocr_words: Vec<OcrWord>,
    pub tree_truncated: bool,
    pub redactions: Redactions,
    /// The redacted pixels, when asked for and capturable.
    #[serde(skip)]
    pub image: Option<RedactedFrame>,
}

/// Why a snapshot was dropped whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscardReason {
    /// Focus moved to another window during the capture.
    FocusChanged,
    /// The window moved or was resized during the capture.
    WindowMoved,
    /// A field turned secure between the two reads at a path the first read
    /// cannot be matched with (no node of the same role and bounds there):
    /// the first read's text, which the snapshot keeps, may hold that
    /// field's last plain text under another path.
    TreeChanged,
}

/// The outcome of one snapshot.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Snapshot {
    Captured(Box<WindowSnapshot>),
    /// Nothing about the window but the rule that excluded it.
    Excluded {
        reason: ExclusionReason,
    },
    /// Nothing at all; the next capture tries again.
    Discarded {
        reason: DiscardReason,
    },
    NoFocusedWindow,
}

/// A failure that produced nothing.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error("listing windows: {0}")]
    Windows(SourceError),
    #[error("capturing the display: {0}")]
    Display(SourceError),
    #[error(transparent)]
    Frame(#[from] FrameError),
}

// ---------------------------------------------------------------------------
// Tree helpers
// ---------------------------------------------------------------------------

fn walk<'a>(node: &'a Node, out: &mut Vec<&'a Node>) {
    out.push(node);
    for child in &node.children {
        walk(child, out);
    }
}

fn all_nodes(root: &Node) -> Vec<&Node> {
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

/// A secure field found in a tree.
#[derive(Debug, Clone)]
struct SecureField {
    path: String,
    role: String,
    bounds: Option<[i64; 4]>,
    showing: bool,
}

fn secure_fields(root: &Node) -> Vec<SecureField> {
    all_nodes(root)
        .into_iter()
        .filter(|n| is_secure_field(n))
        .map(|n| SecureField {
            path: n.path.clone(),
            role: n.role.clone(),
            bounds: n.bounds,
            // GuiAssert maps AT-SPI `showing` onto `visible` and reports an
            // element that is not showing as `offscreen` with no bounds.
            showing: !n.states.iter().any(|s| s == "offscreen"),
        })
        .collect()
}

/// Whether `root` has a node of `field`'s role and bounds at its path: the
/// same field, as far as a second read can tell.
fn same_node_at(root: &Node, field: &SecureField) -> bool {
    all_nodes(root)
        .into_iter()
        .any(|n| n.path == field.path && n.role == field.role && n.bounds == field.bounds)
}

/// Whether `path` is `secure` or inside it.
fn under(path: &str, secure: &str) -> bool {
    path == secure || (path.starts_with(secure) && path.as_bytes().get(secure.len()) == Some(&b'/'))
}

/// `root` without the subtrees at `removed` paths.
fn pruned(root: &Node, removed: &[String]) -> Option<Node> {
    if removed.iter().any(|r| under(&root.path, r)) {
        return None;
    }
    let mut node = root.clone();
    node.children = root.children.iter().filter_map(|c| pruned(c, removed)).collect();
    Some(node)
}

/// The accessible name of the window node.
fn window_name(root: &Node) -> Option<String> {
    all_nodes(root)
        .into_iter()
        .find(|n| n.role == "window")
        .and_then(|n| n.name.clone())
}

/// The text of a browser's address bar, if the tree has one.
fn address_bar(root: &Node) -> Option<String> {
    all_nodes(root).into_iter().find_map(|n| {
        let name = n.name.as_deref()?.trim().to_lowercase();
        let editable = matches!(n.role.as_str(), "text-field" | "combo-box");
        (editable && ADDRESS_BAR_NAMES.contains(&name.as_str()))
            .then(|| n.text.clone().or_else(|| n.value.clone()).unwrap_or_default())
    })
}

fn facts(
    source: &mut dyn SnapshotSource,
    policy: &ExclusionPolicy,
    window: &Window,
    tree: Option<&Node>,
) -> WindowFacts {
    let identities = source.identities(window);
    let url = match tree.and_then(address_bar) {
        Some(shown) => UrlFact::Shown(shown),
        None if policy.is_browser(&identities) => UrlFact::Unknown,
        None => UrlFact::NotABrowser,
    };
    WindowFacts {
        identities,
        title: window.title.clone(),
        accessible_name: tree.and_then(window_name),
        url,
        capture_protected: source.capture_protected(window),
    }
}

/// Reading-order text of the tree: each node's text (or value), else its
/// name, consecutive repeats dropped; window and application names (the
/// title) are not content.
fn reading_text(nodes: &[FlatNode]) -> String {
    let mut lines: Vec<&str> = Vec::new();
    for node in nodes {
        let piece = match &node.text {
            Some(text) => Some(text.as_str()),
            None if FRAME_ROLES.contains(&node.role.as_str()) => None,
            None => node.name.as_deref(),
        };
        if let Some(piece) = piece.map(str::trim).filter(|p| !p.is_empty()) {
            if lines.last() != Some(&piece) {
                lines.push(piece);
            }
        }
    }
    lines.join("\n")
}

/// Letters and digits of `text` outside the window title.
fn usable_chars(text: &str, title: Option<&str>) -> usize {
    text.lines()
        .filter(|line| Some(line.trim()) != title.map(str::trim))
        .flat_map(str::chars)
        .filter(|c| c.is_alphanumeric())
        .count()
}

fn overlaps(a: [i64; 4], b: [i64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

fn find_focused(windows: &[Window]) -> Option<&Window> {
    windows.iter().find(|w| w.focused && w.on_screen && !w.minimized)
}

// ---------------------------------------------------------------------------
// The focused-window snapshot
// ---------------------------------------------------------------------------

/// Snapshot the focused window with every exclusion applied (see the module
/// documentation for the order of reads and why).
pub fn capture_focused(
    source: &mut dyn SnapshotSource,
    policy: &ExclusionPolicy,
    pause: &PauseGate,
    options: &SnapshotOptions,
) -> Result<Snapshot, SnapshotError> {
    use ExclusionReason as R;
    let enforce = policy.enforces();
    if policy.paused() {
        return Ok(Snapshot::Excluded { reason: R::Paused });
    }
    // A negative control ignores the pause like every other rule.
    let ticket = pause.ticket();
    if enforce && ticket.is_none() {
        return Ok(Snapshot::Excluded { reason: R::Paused });
    }

    // First read: the window, its tree, the verdict.
    let windows = source.windows().map_err(SnapshotError::Windows)?;
    let Some(window) = find_focused(&windows).cloned() else {
        return Ok(Snapshot::NoFocusedWindow);
    };
    let first = match source.window_tree(&window, options.max_nodes) {
        Ok(tree) => tree,
        // An unreadable tree hides whatever the rules would have found in
        // it: excluded before a single pixel is taken.
        Err(_) => {
            return Ok(Snapshot::Excluded {
                reason: R::UnknownState,
            });
        }
    };
    let first_facts = facts(source, policy, &window, Some(&first.root));
    if let WindowVerdict::Excluded(reason) = policy.assess(&first_facts) {
        return Ok(Snapshot::Excluded { reason });
    }

    // A pause that landed while the first read ran stops the capture before
    // a single pixel is read, not only before anything is released.
    if enforce && !ticket.is_some_and(|t| pause.still_valid(t)) {
        return Ok(Snapshot::Excluded { reason: R::Paused });
    }

    // Pixels, between the two reads.
    let raw = if options.pixels {
        Some(source.capture_window(&window))
    } else {
        None
    };

    // Second read: the same window still focused, still allowed, and any
    // field that turned secure meanwhile.
    let windows_after = source.windows().map_err(SnapshotError::Windows)?;
    let window_now = match find_focused(&windows_after) {
        Some(now) if now.id == window.id => now.clone(),
        _ => {
            return Ok(Snapshot::Discarded {
                reason: DiscardReason::FocusChanged,
            });
        }
    };
    if window_now.bounds != window.bounds {
        // The pixels and the rectangles to blank would be in two places.
        return Ok(Snapshot::Discarded {
            reason: DiscardReason::WindowMoved,
        });
    }
    let second = match source.window_tree(&window_now, options.max_nodes) {
        Ok(tree) => tree,
        Err(_) if enforce => {
            return Ok(Snapshot::Excluded {
                reason: R::UnknownState,
            });
        }
        Err(_) => first.clone(),
    };
    // Judged on the window as it is now: its title may have turned private.
    let second_facts = facts(source, policy, &window_now, Some(&second.root));
    if let WindowVerdict::Excluded(reason) = policy.assess(&second_facts) {
        return Ok(Snapshot::Excluded { reason });
    }

    // A pause during the capture discards it, even if already lifted.
    if enforce && !ticket.is_some_and(|t| pause.still_valid(t)) {
        return Ok(Snapshot::Excluded { reason: R::Paused });
    }

    // Secure fields of either read.
    let mut secure: Vec<SecureField> = Vec::new();
    if policy.removes_secure_fields() {
        secure = secure_fields(&first.root);
        let later = secure_fields(&second.root);
        // The text is the first read's, pruned by path. A field that turned
        // secure only in the second read is pruned from the first read by
        // its second-read path, which names the same field only if the tree
        // did not shift in between (paths are role indices, so a node
        // inserted before the field renumbers it). Unless the first read has
        // a node of the same role and bounds at that path, the field's plain
        // text from the first read could survive under its old path.
        if later
            .iter()
            .filter(|f| !secure.iter().any(|s| s.path == f.path))
            .any(|f| !same_node_at(&first.root, f))
        {
            return Ok(Snapshot::Discarded {
                reason: DiscardReason::TreeChanged,
            });
        }
        secure.extend(later);
    }
    let mut secure_paths: Vec<String> = secure.iter().map(|f| f.path.clone()).collect();
    secure_paths.sort();
    secure_paths.dedup();
    let truncated = first.truncated || second.truncated;

    // Pixels, redacted in memory.
    let mut redactions = Redactions {
        secure_fields: u32::try_from(secure_paths.len()).unwrap_or(u32::MAX),
        ..Redactions::default()
    };
    let image = match raw {
        None => {
            redactions.pixels_withheld = Some(PixelsWithheld::NotRequested);
            None
        }
        Some(Err(_)) => {
            redactions.pixels_withheld = Some(PixelsWithheld::CaptureUnavailable);
            None
        }
        // A frame whose scale is not a positive number cannot be mapped to
        // the desktop rectangles to blank (`Placement::image_rect` would
        // assume 1, under-redacting a HiDPI frame): unusable, as if it had
        // not been captured.
        Some(Ok(captured)) if enforce && !captured.placement.has_valid_scale() => {
            redactions.pixels_withheld = Some(PixelsWithheld::CaptureUnavailable);
            None
        }
        Some(Ok(_)) if enforce && truncated => {
            redactions.pixels_withheld = Some(PixelsWithheld::TreeTruncated);
            None
        }
        Some(Ok(_)) if secure.iter().any(|f| f.showing && f.bounds.is_none()) => {
            redactions.pixels_withheld = Some(PixelsWithheld::SecureFieldWithoutBounds);
            None
        }
        Some(Ok(captured)) => {
            let CapturedFrame {
                mut frame,
                placement,
            } = captured;
            if enforce {
                for bounds in secure.iter().filter_map(|f| f.bounds) {
                    frame.blank_image_rect(placement.image_rect(bounds, REDACTION_MARGIN_PX));
                }
                // Windows in front of the captured one show through its
                // rectangle; they are not its content, whatever they are.
                // Both reads count: a window that closed or opened while the
                // pixels were taken may be in them.
                let mut covering: Vec<&Window> = Vec::new();
                for list in [&windows, &windows_after] {
                    let position = list.iter().position(|w| w.id == window.id);
                    for w in list.iter().take(position.unwrap_or(list.len())) {
                        if w.id != window.id
                            && w.on_screen
                            && !w.minimized
                            && overlaps(w.bounds, window.bounds)
                            && !covering.iter().any(|c| c.id == w.id && c.bounds == w.bounds)
                        {
                            covering.push(w);
                        }
                    }
                }
                for w in covering {
                    frame.blank_image_rect(placement.image_rect(w.bounds, REDACTION_MARGIN_PX));
                    redactions.covering_windows += 1;
                }
            }
            Some(RedactedFrame { frame, placement })
        }
    };

    // Text: the first read's tree without any secure subtree of either read.
    let kept = pruned(&first.root, &secure_paths);
    let nodes: Vec<FlatNode> = kept
        .as_ref()
        .map(|root| all_nodes(root).into_iter().map(reduce).collect())
        .unwrap_or_default();
    let mut text = reading_text(&nodes);
    let mut text_source = TextSource::Accessibility;
    let mut ocr_words = Vec::new();
    if usable_chars(&text, window.title.as_deref()) < options.min_usable_chars {
        text_source = TextSource::None;
        let read = match (&image, options.ocr) {
            (Some(redacted), true) => source.ocr(redacted).ok(),
            _ => None,
        };
        if let Some(read) = read {
            text = read.text;
            ocr_words = read.words;
            text_source = TextSource::Ocr;
        }
    }
    let url = match &second_facts.url {
        UrlFact::Shown(shown) => Some(shown.clone()),
        _ => None,
    };

    Ok(Snapshot::Captured(Box::new(WindowSnapshot {
        window_id: window.id.clone(),
        app_id: window.app_id.clone(),
        app_name: window.app.clone(),
        title: window.title.clone(),
        url,
        bounds: window.bounds,
        nodes,
        text,
        text_source,
        ocr_words,
        tree_truncated: truncated,
        redactions,
        image,
    })))
}

// ---------------------------------------------------------------------------
// The redacted display frame
// ---------------------------------------------------------------------------

/// A display frame with every window's exclusions applied.
#[derive(Debug, Clone)]
pub enum DisplayCapture {
    Captured {
        frame: RedactedFrame,
        /// Windows blanked whole (excluded, or their state unknown).
        excluded_windows: u32,
        /// Secure fields blanked in allowed windows.
        secure_fields: u32,
    },
    Excluded {
        reason: ExclusionReason,
    },
}

/// Capture the primary display for pixel-only work (window detection, SSIM),
/// with every on-screen window judged and redacted: an excluded window, or
/// one whose tree cannot be read or was truncated, or that shows a secure
/// field of unknown bounds, is blanked whole; an allowed window's secure
/// fields are blanked. A window blanked whole may cover part of an allowed
/// window in front of it: over-redaction, never under-.
pub fn capture_display(
    source: &mut dyn SnapshotSource,
    policy: &ExclusionPolicy,
    pause: &PauseGate,
    options: &SnapshotOptions,
) -> Result<DisplayCapture, SnapshotError> {
    let enforce = policy.enforces();
    if policy.paused() {
        return Ok(DisplayCapture::Excluded {
            reason: ExclusionReason::Paused,
        });
    }
    let ticket = pause.ticket();
    if enforce && ticket.is_none() {
        return Ok(DisplayCapture::Excluded {
            reason: ExclusionReason::Paused,
        });
    }
    let before = source.windows().map_err(SnapshotError::Windows)?;
    // As in `capture_focused`: a pause that landed while the windows were
    // listed stops the capture before the display is grabbed.
    if enforce && !ticket.is_some_and(|t| pause.still_valid(t)) {
        return Ok(DisplayCapture::Excluded {
            reason: ExclusionReason::Paused,
        });
    }
    let CapturedFrame {
        mut frame,
        placement,
    } = source.capture_display().map_err(SnapshotError::Display)?;
    if enforce && !placement.has_valid_scale() {
        // See `capture_focused`: the rectangles to blank cannot be placed.
        return Err(SnapshotError::Display(SourceError::Failed(
            "the capture's scale is not a positive number".into(),
        )));
    }
    let after = source.windows().map_err(SnapshotError::Windows)?;
    let mut excluded_windows = 0u32;
    let mut secure_count = 0u32;
    if enforce {
        // Every window seen before or after the grab: one that appeared or
        // vanished meanwhile may be in the frame.
        let mut seen: Vec<Window> = Vec::new();
        for window in before.iter().chain(after.iter()) {
            if window.on_screen
                && !window.minimized
                && !seen.iter().any(|w| w.id == window.id && w.bounds == window.bounds)
            {
                seen.push(window.clone());
            }
        }
        for window in &seen {
            let blank_whole = match source.window_tree(window, options.max_nodes) {
                Err(_) => true,
                Ok(tree) => {
                    let window_facts = facts(source, policy, window, Some(&tree.root));
                    let secure = secure_fields(&tree.root);
                    if matches!(policy.assess(&window_facts), WindowVerdict::Excluded(_))
                        || tree.truncated
                        || secure.iter().any(|f| f.showing && f.bounds.is_none())
                    {
                        true
                    } else {
                        for bounds in secure.iter().filter_map(|f| f.bounds) {
                            frame.blank_image_rect(
                                placement.image_rect(bounds, REDACTION_MARGIN_PX),
                            );
                            secure_count += 1;
                        }
                        false
                    }
                }
            };
            if blank_whole {
                frame.blank_image_rect(placement.image_rect(window.bounds, REDACTION_MARGIN_PX));
                excluded_windows += 1;
            }
        }
        if !ticket.is_some_and(|t| pause.still_valid(t)) {
            return Ok(DisplayCapture::Excluded {
                reason: ExclusionReason::Paused,
            });
        }
    }
    Ok(DisplayCapture::Captured {
        frame: RedactedFrame { frame, placement },
        excluded_windows,
        secure_fields: secure_count,
    })
}

#[cfg(test)]
mod tests;
