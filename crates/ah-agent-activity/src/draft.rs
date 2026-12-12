// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The draft capture of a safe checkpoint (Live-Upgrades.md § Safe checkpoint,
//! OD-4): the half-typed input line is read from the screen, kept in a private
//! file outside the capture, and typed back after the resume.

use std::io;
use std::path::{Path, PathBuf};

use crate::declaration::{DraftSource, LiveUpgradeDeclaration};
use crate::record::Draft;
use crate::screen::{
    PromptFrame, boxed_composer_end, is_rule, last_prompt_row, padded_composer_row,
};

/// Marks a paste the agent collapsed into a placeholder. The text behind it is
/// not on the screen, so the draft cannot be restored whole (OD-4).
const COLLAPSED_PASTE: &str = "[Pasted text";

/// The bracketed-paste markers. A terminal that wraps input in them tells the
/// agent it is one paste, so a newline inside it does not submit the line.
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Reads the draft from the input line of `screen`: the last line that starts
/// with the declaration's `idle_prompt`. An empty line after the prompt is an
/// empty draft; a collapsed paste, or no prompt at all, is not readable.
///
/// A draft of more than one row is not readable either, in a composer the
/// frame lets this tell (between two rules): the screen cannot say whether a
/// row break is a newline the person typed or the agent's wrapping of a long
/// line, so reading the first row alone would restore a truncated draft and
/// joining the rows could restore a changed one (OD-4: a draft that cannot be
/// read whole is reported, not restored).
pub fn read_screen_draft(screen: &[&str], idle_prompt: &str, frame: PromptFrame) -> Draft {
    read_input_row(screen, None, idle_prompt, frame)
}

/// [`read_screen_draft`], with the input row's text read from `undimmed` (the
/// rows of `screen` with every dim cell blank, row for row) when it is given.
/// The prompt and the composer's frame are found in `screen` either way: the
/// agent may draw its rules dim, and only the text typed after the prompt is
/// told from a dim suggestion.
fn read_input_row(
    screen: &[&str],
    undimmed: Option<&[&str]>,
    idle_prompt: &str,
    frame: PromptFrame,
) -> Draft {
    // The input row is the last one that starts with the prompt and is no menu
    // option. The terminal model drops the blank cells after an empty prompt, so
    // an empty composer is the bare glyph: matching the prompt with its trailing
    // space would skip it and read the stale echo of an earlier message instead.
    // In a boxed composer (Grok) the prompt follows the box's wall, `│ ❯ …│`,
    // and the history's unboxed echoes of earlier messages are not candidates.
    // In a padded one (Cursor CLI) it follows the row's indentation, and the
    // row is the composer's only between the block's blank padding rows, so a
    // menu's pointer row or a draft of several rows is not readable.
    let boxed = matches!(frame, PromptFrame::Boxed);
    let glyph = idle_prompt.trim_end();
    let found = match frame {
        PromptFrame::Padded => padded_composer_row(screen, glyph),
        _ => last_prompt_row(screen, idle_prompt, boxed),
    };
    let Some(index) = found else {
        return Draft::Unreadable;
    };
    // A boxed composer is read only when it is one: the box's walls run from
    // the input row to its closing `╰` row with no menu row inside (a picker's
    // pointer row is not a draft). A box that holds more rows than the input
    // row is a draft of several rows, which the screen cannot read whole.
    if boxed && boxed_composer_end(screen, index, glyph) != Some(index + 2) {
        return Draft::Unreadable;
    }
    // An undimmed row that does not start with the glyph (the glyph itself
    // drawn dim, or a row the two texts do not share) cannot tell typed text
    // from a suggestion, so the line is not readable: the safe side, which
    // costs an upgrade (`composer-not-cleared`) and never a prompt.
    let row = match undimmed {
        None => screen[index],
        Some(undimmed) => match undimmed.get(index) {
            Some(row) if input_line(row, glyph, frame).is_some() => *row,
            _ => return Draft::Unreadable,
        },
    };
    let Some(after_glyph) = input_line(row, glyph, frame) else {
        return Draft::Unreadable;
    };
    let text = after_glyph.strip_prefix(' ').unwrap_or(after_glyph).trim_end();
    // The box's right wall closes the row; it is not typed text.
    let text = if boxed {
        text.strip_suffix('│').unwrap_or(text).trim_end()
    } else {
        text
    };
    // The first row can be empty while the draft is not (it starts with a
    // newline): rows below the bare glyph, still inside the composer, are text.
    if text.is_empty() {
        if continues_below(screen, index, frame) {
            Draft::Unreadable
        } else {
            Draft::Empty
        }
    } else if text.contains(COLLAPSED_PASTE) || continues_below(screen, index, frame) {
        Draft::Unreadable
    } else {
        Draft::Text(text.to_string())
    }
}

/// The text of an input `row` after the prompt's `glyph`: the row starts with
/// the glyph; in a boxed composer, with the box's wall `│` and then the glyph
/// (each after the row's indentation); in a padded one, with the glyph after
/// the row's indentation. `None` for any other row.
fn input_line<'a>(row: &'a str, glyph: &str, frame: PromptFrame) -> Option<&'a str> {
    match frame {
        PromptFrame::Boxed => row.trim_start().strip_prefix('│')?.trim_start().strip_prefix(glyph),
        PromptFrame::Padded => row.trim_start().strip_prefix(glyph),
        PromptFrame::Bare | PromptFrame::Ruled | PromptFrame::BarBlock => row.strip_prefix(glyph),
    }
}

/// Reads the draft the way `declaration` says it can be read. An agent whose
/// screen cannot show a draft whole ([`DraftSource::EmptyOnly`], codex) has an
/// empty composer (or its placeholder) read as empty and any other text as not
/// readable, so a draft is reported and never restored truncated; a reading
/// the screen cannot make at all stays unreadable. An agent that draws a
/// placeholder in its empty composer ([`DraftSource::ScreenPlaceholder`],
/// Cursor CLI) has an input line that is exactly the placeholder read as
/// empty. This is the reading of a
/// caller that has only the screen's text: a dim suggestion
/// ([`DraftSource::ScreenDimSuggestion`]) reads as text here, and
/// [`read_draft_undimmed`] is the reading that tells it apart.
pub fn read_draft(declaration: &LiveUpgradeDeclaration, screen: &[&str]) -> Draft {
    let read = read_screen_draft(screen, declaration.idle_prompt, declaration.prompt_frame);
    let placeholder = match declaration.draft {
        DraftSource::EmptyOnly { placeholder } => placeholder,
        // The placeholder alone on the input line is the empty composer; any
        // other reading stands.
        DraftSource::ScreenPlaceholder { placeholder } => {
            return match read {
                Draft::Text(text) if text == placeholder => Draft::Empty,
                read => read,
            };
        }
        DraftSource::Screen | DraftSource::ScreenDimSuggestion => return read,
    };
    match read {
        Draft::Text(text) if text != placeholder => Draft::Unreadable,
        // An empty first row hides a draft whose text is on the rows below, so
        // an empty reading holds only when nothing but the footer follows.
        Draft::Empty | Draft::Text(_) if footer_only_below(screen, declaration.idle_prompt) => {
            Draft::Empty
        }
        Draft::Empty | Draft::Text(_) => Draft::Unreadable,
        Draft::Unreadable => Draft::Unreadable,
    }
}

/// Reads the draft as [`read_draft`] does, given also `undimmed`: the rows of
/// `screen` with every dim (faint, SGR 2) cell blank, row for row, as the
/// terminal model gives them.
///
/// An agent whose declaration says its empty composer may show a dim
/// suggestion ([`DraftSource::ScreenDimSuggestion`], Claude Code) has the input
/// row's text read from `undimmed`: the suggestion is not typed text, so an
/// empty composer showing one reads as empty (else it would be kept as a draft
/// at the checkpoint and typed back after the resume, and the line would never
/// read empty after it is cleared for the quit), and text typed before a dim
/// tail is read alone. Every other agent reads `screen` as [`read_draft`] does,
/// so codex's placeholder keeps its `EmptyOnly` rule.
pub fn read_draft_undimmed(
    declaration: &LiveUpgradeDeclaration,
    screen: &[&str],
    undimmed: &[&str],
) -> Draft {
    match declaration.draft {
        DraftSource::ScreenDimSuggestion => read_input_row(
            screen,
            Some(undimmed),
            declaration.idle_prompt,
            declaration.prompt_frame,
        ),
        DraftSource::Screen
        | DraftSource::ScreenPlaceholder { .. }
        | DraftSource::EmptyOnly { .. } => read_draft(declaration, screen),
    }
}

/// Whether the rows below the input row are blank rows and then the agent's
/// footer, with no blank row after text. That is the idle composer of an agent
/// with no composer edge (codex 0.165.0: a blank row, then its status rows). A
/// draft's text is followed by a blank row before the footer, so text after a
/// blank row, or a blank row after text, is not the footer.
fn footer_only_below(screen: &[&str], idle_prompt: &str) -> bool {
    let Some(index) = last_prompt_row(screen, idle_prompt, false) else {
        return false;
    };
    let below = &screen[index + 1..];
    let text_from = below.iter().position(|row| !row.trim().is_empty());
    text_from.is_none_or(|from| below[from..].iter().all(|row| !row.trim().is_empty()))
}

/// Whether the composer that starts at the input row `index` has rows below it
/// before its closing rule. Only a composer between rules shows that: codex
/// draws no edge, and its footer is indented like a draft's rows.
fn continues_below(screen: &[&str], index: usize, frame: PromptFrame) -> bool {
    matches!(frame, PromptFrame::Ruled)
        && index > 0
        && is_rule(Some(screen[index - 1]))
        && !screen.get(index + 1).is_some_and(|below| is_rule(Some(below)))
}

/// The bytes that type `text` back as one paste, without submitting it.
///
/// An end marker in the text would close the paste early, and what follows
/// it would arrive as typed keys (a newline among them submitting the line).
/// The marker is stripped from the text until none is left: also the one a
/// removal joins from the text around it (`ESC[20` + `ESC[201~` + `1~`), so
/// the only end marker typed is the paste's own, at its end.
pub fn bracketed_paste(text: &str) -> Vec<u8> {
    let body = without_paste_end(text.as_bytes());
    let mut bytes = Vec::with_capacity(PASTE_START.len() + body.len() + PASTE_END.len());
    bytes.extend_from_slice(PASTE_START);
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(PASTE_END);
    bytes
}

/// `text` with the paste end marker stripped to a fixed point: no run of
/// the bytes left is the marker.
///
/// One pass reaches the fixed point. The bytes kept so far never hold the
/// marker, so a byte added to them can only complete a marker that ends at
/// it, and that marker is dropped at once; a marker a removal joins from
/// the bytes around it is dropped when its last byte arrives. No proper
/// prefix of the marker is also a suffix of it, so the markers cannot
/// overlap: whatever order they are removed in leaves the same bytes, the
/// ones that repeating `str::replace` until nothing changes would leave,
/// here in linear time. Nor can the paste's own markers combine with these
/// bytes into another end marker before the paste's own end.
fn without_paste_end(text: &[u8]) -> Vec<u8> {
    let mut kept = Vec::with_capacity(text.len());
    for &byte in text {
        kept.push(byte);
        if kept.ends_with(PASTE_END) {
            kept.truncate(kept.len() - PASTE_END.len());
        }
    }
    kept
}

/// The private store of drafts, one file per session in a directory the
/// session owns. A draft is the person's own text, so it is never part of the
/// uploaded capture or the resume summary.
#[derive(Clone, Debug)]
pub struct DraftStore {
    dir: PathBuf,
}

impl DraftStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Writes `text` as the draft of `session` and returns the file's path. The
    /// file is 0600 on Unix.
    pub fn write(&self, session: &str, text: &str) -> io::Result<PathBuf> {
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path(session)?;
        write_private(&path, text.as_bytes())?;
        Ok(path)
    }

    /// The draft of `session`.
    pub fn read(&self, session: &str) -> io::Result<String> {
        std::fs::read_to_string(self.path(session)?)
    }

    /// Deletes the draft of `session` after a successful restore.
    pub fn remove(&self, session: &str) -> io::Result<()> {
        std::fs::remove_file(self.path(session)?)
    }

    /// The file a session's draft lives in. The session id names the file, so
    /// it must be a plain token that cannot leave the directory.
    fn path(&self, session: &str) -> io::Result<PathBuf> {
        let plain = !session.is_empty()
            && session.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !plain {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a session id that names a draft must be a plain token",
            ));
        }
        Ok(self.dir.join(format!("{session}.draft")))
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // The mode applies only when the file is created: set it on an existing one too.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    std::fs::write(path, bytes)
}
