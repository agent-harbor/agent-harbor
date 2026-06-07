// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zulip-flavored Markdown helpers for outbound rendering.
//!
//! Zulip extends CommonMark with a handful of inline tokens documented
//! at <https://zulip.com/help/format-your-message-using-markdown>:
//!
//! - **Mentions**: `@**Full Name**` mentions a single user;
//!   `@*stream-name*` mentions a stream.  The double-star variant is
//!   the one AH cares about because mentions of the bot account use
//!   it.
//! - **Spoilers**: a fenced block of the form
//!   ` ```spoiler Title\nhidden body\n``` `.  Title is optional.
//! - **Code blocks**: standard triple-backtick fences; an optional
//!   language tag (`rust`, `python`, ...) syntax-highlights server-side.
//!
//! M1 ships the three helpers the agent's canonical-Markdown renderer
//! needs.  M2's outbound dispatcher composes these for the per-message
//! body.

/// Render a Zulip user-mention from a full name.  Used to address the
/// human in the bot's reply (matching Zulip's `@**Full Name**`
/// convention).  The returned string has no surrounding whitespace.
///
/// # Example
///
/// ```
/// use ah_bot_manager::adapters::zulip::render_mention;
/// assert_eq!(render_mention("Alice Adams"), "@**Alice Adams**");
/// ```
pub fn render_mention(full_name: &str) -> String {
    format!("@**{full_name}**")
}

/// Render a Zulip spoiler block.  When `title` is empty the title line
/// is omitted (Zulip accepts both forms).
///
/// # Example
///
/// ```
/// use ah_bot_manager::adapters::zulip::render_spoiler_block;
/// let s = render_spoiler_block("the answer", "42");
/// assert!(s.starts_with("```spoiler the answer\n"));
/// assert!(s.contains("42"));
/// assert!(s.trim_end().ends_with("```"));
/// ```
pub fn render_spoiler_block(title: &str, body: &str) -> String {
    if title.is_empty() {
        format!("```spoiler\n{body}\n```")
    } else {
        format!("```spoiler {title}\n{body}\n```")
    }
}

/// Render a Zulip code block with an optional language tag.  When
/// `lang` is empty the language line is omitted.
///
/// # Example
///
/// ```
/// use ah_bot_manager::adapters::zulip::render_code_block;
/// let s = render_code_block("rust", "let x = 1;");
/// assert!(s.starts_with("```rust\n"));
/// assert!(s.contains("let x = 1;"));
/// assert!(s.trim_end().ends_with("```"));
/// ```
pub fn render_code_block(lang: &str, body: &str) -> String {
    if lang.is_empty() {
        format!("```\n{body}\n```")
    } else {
        format!("```{lang}\n{body}\n```")
    }
}
