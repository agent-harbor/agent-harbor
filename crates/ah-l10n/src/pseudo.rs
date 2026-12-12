// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pseudo-locales (specs/Localization.md § Pseudo-locales): `en-XA`
//! (accented, expanded, bracketed) and `ar-XB` (right to left). Each is the
//! English source with a transform applied to Fluent's text elements only,
//! never to placeable values. `l10n/pseudo-vectors.toml` pins both.
//!
//! Fluent's transform is a plain function pointer, so the number of text
//! characters `en-XA` expands by is counted in a thread-local while one
//! message formats; formatting is synchronous on the calling thread.

use std::borrow::Cow;
use std::cell::Cell;

/// A pseudo-locale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pseudo {
    /// Expansion: accented letters, about 40% longer, in `[` and `]`.
    EnXA,
    /// Right to left: text in U+202E … U+202C, placeables bidi-isolated.
    ArXB,
}

impl Pseudo {
    /// The pseudo-locale a tag names, if any.
    pub fn from_tag(tag: &str) -> Option<Pseudo> {
        match tag {
            "en-XA" => Some(Pseudo::EnXA),
            "ar-XB" => Some(Pseudo::ArXB),
            _ => None,
        }
    }

    /// The tag of the pseudo-locale.
    pub fn tag(self) -> &'static str {
        match self {
            Pseudo::EnXA => "en-XA",
            Pseudo::ArXB => "ar-XB",
        }
    }

    pub(crate) fn transform(self) -> fn(&str) -> Cow<'_, str> {
        match self {
            Pseudo::EnXA => accent_text,
            Pseudo::ArXB => mirror_text,
        }
    }
}

/// The letters `en-XA` replaces, and their look-alikes, in alphabet order.
const PLAIN: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const ACCENTED: &str = "åƀçðéƒĝĥîĵķļɱñöþǫŕšţûṽŵẋýžÅƁÇÐÉƑĜĤÎĴĶĻḾÑÖÞǪŔŠŢÛṼŴẊÝŽ";

/// The filler `en-XA` grows a message with.
pub const FILLER: &str = "one two three four five six seven eight nine ten ";

thread_local! {
    static TEXT_CHARS: Cell<usize> = const { Cell::new(0) };
}

/// The look-alike of one character (itself when it is not an ASCII letter).
pub fn accent(c: char) -> char {
    match PLAIN.find(c) {
        Some(index) if c.is_ascii_alphabetic() => ACCENTED.chars().nth(index).unwrap_or(c),
        _ => c,
    }
}

fn accent_text(text: &str) -> Cow<'_, str> {
    TEXT_CHARS.with(|count| count.set(count.get() + text.chars().count()));
    Cow::Owned(text.chars().map(accent).collect())
}

fn mirror_text(text: &str) -> Cow<'_, str> {
    if text.is_empty() {
        return Cow::Borrowed(text);
    }
    Cow::Owned(format!("\u{202E}{text}\u{202C}"))
}

/// Characters `en-XA` adds for `n` characters of message text: about 40%,
/// more when short (`ceil(2n/5) + 2`), none for a message without text.
pub fn expansion(n: usize) -> usize {
    if n == 0 { 0 } else { (2 * n).div_ceil(5) + 2 }
}

/// Starts counting the text characters of one message.
pub(crate) fn begin_message() {
    TEXT_CHARS.with(|count| count.set(0));
}

/// Finishes a formatted `en-XA` message: filler and brackets.
pub(crate) fn finish_en_xa(formatted: &str) -> String {
    let n = TEXT_CHARS.with(Cell::get);
    let pad = expansion(n);
    if pad == 0 {
        return format!("[{formatted}]");
    }
    let filler: String = FILLER.chars().cycle().take(pad).collect();
    format!("[{formatted} {}]", filler.trim_end_matches(' '))
}

/// One part of a message for [`transform_parts`]: text the transform
/// changes, or a placeholder (or its value) it leaves as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part<'a> {
    Text(&'a str),
    Placeholder(&'a str),
}

/// Applies a pseudo-locale to a message given as parts, by the one rule of
/// L10N-AREQ5 that `l10n/pseudo-vectors.toml` pins: `en-XA` accents the text
/// and pads the whole message inside `[` `]`; `ar-XB` wraps each text run in
/// U+202E … U+202C and isolates each placeholder in U+2068 … U+2069, except a
/// message that is a lone placeholder. For formats with no transform hook of
/// their own (Slint's gettext catalogs); Fluent messages use the bundle's.
pub fn transform_parts(pseudo: Pseudo, parts: &[Part<'_>]) -> String {
    match pseudo {
        Pseudo::EnXA => {
            let mut body = String::new();
            let mut n = 0;
            for part in parts {
                match part {
                    Part::Text(text) => {
                        n += text.chars().count();
                        body.extend(text.chars().map(accent));
                    }
                    Part::Placeholder(value) => body.push_str(value),
                }
            }
            let pad = expansion(n);
            if pad == 0 {
                return format!("[{body}]");
            }
            let filler: String = FILLER.chars().cycle().take(pad).collect();
            format!("[{body} {}]", filler.trim_end_matches(' '))
        }
        Pseudo::ArXB => {
            if let [Part::Placeholder(value)] = parts {
                return (*value).to_string();
            }
            parts
                .iter()
                .map(|part| match part {
                    Part::Text("") => String::new(),
                    Part::Text(text) => format!("\u{202E}{text}\u{202C}"),
                    Part::Placeholder(value) => format!("\u{2068}{value}\u{2069}"),
                })
                .collect()
        }
    }
}
