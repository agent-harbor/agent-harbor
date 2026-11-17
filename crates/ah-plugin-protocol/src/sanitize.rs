// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-owned text sanitization for plugin-contributed item content (X3).
//!
//! The `activity-feed` (and, defensively, the `inbox-item` and `slot`) surfaces
//! render text a plugin supplied. The host — never the plugin — owns
//! sanitization, extending the existing
//! [`activity_feed_sanitization`](../../ah-tui/tests/activity_feed_sanitization.rs)
//! discipline to plugin content. Two hazards are neutralized here:
//!
//! - **Escape / control content.** ANSI escape sequences (CSI/OSC/charset/simple)
//!   and C0 control characters corrupt a terminal or the layout. The stripping
//!   algorithm mirrors `ah-tui`'s `text_utils::sanitize_display_text` char-scanner
//!   (ported rather than depended-on: `ah-tui` already depends on this crate, so a
//!   reverse dependency would be circular).
//! - **Script / markup content.** Because a sanitized string may be injected into
//!   the WebUI's HTML, the host additionally **HTML-escapes** it, so any
//!   `<script>`/`onerror=`/`javascript:` a plugin embeds becomes inert text rather
//!   than live markup. The escaped form is safe on both surfaces (a terminal shows
//!   the literal `&lt;`, which is harmless).
//!
//! The single [`sanitize_item_text`] entry point applies both passes and an
//! optional display-width truncation, yielding one string that is safe to place in
//! either surface.

/// Strip ANSI escape sequences and C0 control characters (except `\n`/`\t`).
///
/// Ported from `ah-tui::view::text_utils` so plugin content gets the identical
/// discipline the core activity feed already applies to agent output.
fn strip_problematic_sequences(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '\x1b' => match chars.peek() {
                Some('[') => {
                    // CSI: ESC [ ... final-byte
                    chars.next();
                    while let Some(&next_ch) = chars.peek() {
                        if next_ch.is_ascii_alphabetic() || next_ch == '@' {
                            chars.next();
                            break;
                        } else if next_ch.is_ascii_control() && next_ch != '\n' && next_ch != '\t' {
                            break;
                        } else {
                            chars.next();
                        }
                    }
                }
                Some(']') => {
                    // OSC: ESC ] ... (BEL | ESC \)
                    chars.next();
                    while let Some(next_ch) = chars.next() {
                        if next_ch == '\x07' {
                            break;
                        } else if next_ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                        if result.len() > text.len() + 1000 {
                            break;
                        }
                    }
                }
                Some('(') | Some(')') => {
                    chars.next();
                    chars.next();
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\n' | '\t' => result.push(ch),
            ch if ch.is_ascii_control() => { /* drop BEL/BS/NUL/... */ }
            _ => result.push(ch),
        }
    }
    result
}

/// HTML-escape a string so embedded markup cannot become live DOM in the WebUI.
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Truncate to a maximum display width, appending `...` when it overflows.
fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= max_width {
        return text.to_string();
    }
    let mut result = String::with_capacity(max_width + 3);
    let mut w = 0usize;
    for ch in text.chars() {
        let ch_w = ch.width().unwrap_or(0);
        if w + ch_w > max_width {
            break;
        }
        result.push(ch);
        w += ch_w;
    }
    result.push_str("...");
    result
}

/// Sanitize one line of plugin item text (title/body) for safe display on either
/// surface: strip ANSI/control, collapse newlines/tabs to spaces, HTML-escape, and
/// optionally width-truncate.
///
/// The order matters: strip escapes first (so `<script>` hidden behind an ANSI
/// sequence is exposed), collapse whitespace, then escape (so no `<`/`>` survives
/// as live markup), then truncate the safe string.
pub fn sanitize_item_text(text: &str, max_width: Option<usize>) -> String {
    let stripped = strip_problematic_sequences(text);
    let one_line = stripped.replace(['\n', '\t'], " ");
    let escaped = html_escape(&one_line);
    match max_width {
        Some(w) => truncate_with_ellipsis(&escaped, w),
        None => escaped,
    }
}

/// Sanitize one line of plugin text for a **terminal** surface only: strip
/// ANSI escape sequences and control characters and collapse newlines and
/// tabs to spaces, so the text cannot move the cursor, restyle the screen or
/// break the row it is drawn in. Unlike [`sanitize_item_text`] it does not
/// HTML-escape: the result is never placed in HTML, and a terminal would show
/// the entities literally (`&amp;`).
pub fn sanitize_terminal_text(text: &str) -> String {
    strip_problematic_sequences(text)
        .replace(['\n', '\t'], " ")
        .chars()
        // C1 controls and the Unicode line/paragraph separators move or
        // break lines on some terminals too. The bidirectional formatting
        // characters (embeddings, overrides, isolates and marks; UAX #9,
        // https://www.unicode.org/reports/tr9/#Explicit_Directional_Formatting_Characters)
        // are dropped as well: on a terminal that reorders text they could
        // make a widget's text read differently from what is stored, or spill
        // a reversal into the cells after it.
        .filter(|ch| {
            !matches!(
                *ch,
                '\u{80}'..='\u{9f}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{061c}'
                    | '\u{200e}'
                    | '\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}'
            )
        })
        .collect()
}

/// Hard-clamp a string to a maximum display width **without** an ellipsis (for
/// tiny inline surfaces like slots, where an ellipsis would waste the whole box).
pub fn clamp_display_width(text: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if text.width() <= max_width {
        return text.to_string();
    }
    let mut result = String::new();
    let mut w = 0usize;
    for ch in text.chars() {
        let ch_w = ch.width().unwrap_or(0);
        if w + ch_w > max_width {
            break;
        }
        result.push(ch);
        w += ch_w;
    }
    result
}

/// Whether `s` still contains any escape or C0 control byte, or any live-markup
/// angle bracket. Used by tests (and defensively by the host) to assert an item is
/// truly neutralized, not merely visually cleaned.
pub fn is_neutralized(s: &str) -> bool {
    !s.chars()
        .any(|c| c == '\x1b' || (c.is_ascii_control() && c != '\n' && c != '\t'))
        && !s.contains('<')
        && !s.contains('>')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ansi_and_control() {
        assert_eq!(strip_problematic_sequences("\x1b[31mRed\x1b[0m"), "Red");
        assert_eq!(strip_problematic_sequences("a\x07b\x08c\x00d"), "abcd");
        assert_eq!(strip_problematic_sequences("\x1b]0;title\x07keep"), "keep");
    }

    #[test]
    fn neutralizes_script_markup() {
        let out = sanitize_item_text("<script>alert('xss')</script>", None);
        assert!(!out.contains("<script>"));
        assert!(!out.contains('<') && !out.contains('>'));
        assert!(out.contains("alert")); // text survives, inert
        assert!(is_neutralized(&out));
    }

    #[test]
    fn combined_escape_control_and_script() {
        let payload = "\x1b[31m<img src=x onerror=alert(1)>\x07\nrow2";
        let out = sanitize_item_text(payload, None);
        assert!(is_neutralized(&out));
        assert!(!out.contains('\x1b') && !out.contains('\x07') && !out.contains('\n'));
    }

    #[test]
    fn terminal_text_keeps_markup_characters_and_drops_controls() {
        assert_eq!(
            sanitize_terminal_text("\x1b[31mCI\x1b[0m <ok> & \x07done\nnow\u{9b}2J"),
            "CI <ok> & done now2J"
        );
        assert_eq!(
            sanitize_terminal_text("\u{202e}gnp.exe\u{202c} \u{2067}ok\u{2069}\u{200f}\u{061c}"),
            "gnp.exe ok"
        );
    }

    #[test]
    fn truncates_by_width() {
        let out = sanitize_item_text(&"a".repeat(100), Some(10));
        assert!(out.ends_with("..."));
        assert_eq!(out.len(), 13);
    }
}
