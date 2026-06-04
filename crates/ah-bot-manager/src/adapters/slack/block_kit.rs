// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Markdown → Slack Block Kit renderer.
//!
//! The agent's canonical reply is GFM-flavoured Markdown.  Slack
//! displays a list of "blocks" (typed JSON nodes, see
//! <https://api.slack.com/block-kit>).  This module emits a pragmatic
//! subset that covers the corners enumerated in the M1 spec brief:
//!
//! - ATX headings → `header` blocks (Slack's `header` block accepts
//!   plain_text only; multi-line headings fall back to `section`).
//! - Fenced code blocks → `section` blocks containing a
//!   triple-back-ticked `mrkdwn` body (Slack renders ``` blocks
//!   inline in `mrkdwn`).
//! - Bullet lists → `rich_text` blocks with a `rich_text_list` child.
//! - Inline `code`, `*bold*`, `**bold**`, links `[text](url)`,
//!   `@<user_id>` mentions → `mrkdwn` elements inside `section` blocks.
//!
//! Slack falls back gracefully for elements the renderer doesn't
//! cover (it ignores unknown block fields), so this is forward-safe.
//!
//! No `slack-morphism` dependency — we emit `serde_json::Value`
//! directly so downstream code can splice into outbound payloads
//! without type gymnastics.

use pulldown_cmark::{CodeBlockKind, Event, Parser, Tag, TagEnd};
use serde_json::{Value, json};

/// Render a canonical-Markdown source string into a Block Kit
/// `blocks` array.
///
/// The result is always a `Vec<serde_json::Value>` of objects.  Each
/// block has a `type` field per Slack's documentation.  Empty input
/// yields an empty vec — Slack accepts that and the message reduces
/// to its fallback `text` (which the caller passes alongside).
pub fn render_markdown_to_blocks(markdown: &str) -> Vec<Value> {
    let parser = Parser::new(markdown);
    let mut blocks: Vec<Value> = Vec::new();

    // Accumulator state for the active block under construction.  At
    // most one of these is non-empty between events.
    let mut active_text = String::new();
    let mut in_heading: bool = false;
    let mut in_code_block: bool = false;
    let mut code_buffer = String::new();
    let mut list_items: Vec<String> = Vec::new();
    let mut in_list_item = false;
    let mut list_item_buffer = String::new();
    let mut in_list = false;
    let mut in_link: Option<String> = None; // destination URL
    let mut link_text_buffer = String::new();

    fn flush_section(blocks: &mut Vec<Value>, body: &mut String) {
        let trimmed = body.trim();
        if !trimmed.is_empty() {
            blocks.push(json!({
                "type": "section",
                "text": { "type": "mrkdwn", "text": trimmed }
            }));
        }
        body.clear();
    }

    fn flush_list(blocks: &mut Vec<Value>, items: &mut Vec<String>) {
        if items.is_empty() {
            return;
        }
        // Slack's `rich_text_list` is the canonical bullet-list block;
        // we render each item as a `rich_text_section` carrying a
        // single `text` element.
        let elements: Vec<Value> = items
            .iter()
            .map(|item| {
                json!({
                    "type": "rich_text_section",
                    "elements": [{ "type": "text", "text": item }]
                })
            })
            .collect();
        blocks.push(json!({
            "type": "rich_text",
            "elements": [{
                "type": "rich_text_list",
                "style": "bullet",
                "elements": elements,
            }],
        }));
        items.clear();
    }

    for event in parser {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                flush_section(&mut blocks, &mut active_text);
                flush_list(&mut blocks, &mut list_items);
                in_heading = true;
            }
            Event::End(TagEnd::Heading(_)) => {
                let title = active_text.trim().to_string();
                active_text.clear();
                if !title.is_empty() {
                    let single_line = title.replace('\n', " ");
                    blocks.push(json!({
                        "type": "header",
                        "text": { "type": "plain_text", "text": single_line, "emoji": true }
                    }));
                }
                in_heading = false;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                flush_section(&mut blocks, &mut active_text);
                flush_list(&mut blocks, &mut list_items);
                let _lang = match kind {
                    CodeBlockKind::Fenced(ref lang) => lang.to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                in_code_block = true;
                code_buffer.clear();
            }
            Event::End(TagEnd::CodeBlock) => {
                let body = code_buffer.trim_end_matches('\n').to_string();
                let mrkdwn = format!("```\n{}\n```", body);
                blocks.push(json!({
                    "type": "section",
                    "text": { "type": "mrkdwn", "text": mrkdwn }
                }));
                in_code_block = false;
                code_buffer.clear();
            }
            Event::Start(Tag::List(_)) => {
                flush_section(&mut blocks, &mut active_text);
                in_list = true;
            }
            Event::End(TagEnd::List(_)) => {
                flush_list(&mut blocks, &mut list_items);
                in_list = false;
            }
            Event::Start(Tag::Item) => {
                in_list_item = true;
                list_item_buffer.clear();
            }
            Event::End(TagEnd::Item) => {
                in_list_item = false;
                let item = list_item_buffer.trim().to_string();
                if !item.is_empty() {
                    list_items.push(item);
                }
                list_item_buffer.clear();
            }
            Event::Start(Tag::Emphasis) => {
                push_text(
                    "_",
                    &mut active_text,
                    in_code_block,
                    in_list_item,
                    &mut list_item_buffer,
                    in_link.is_some(),
                    &mut link_text_buffer,
                    &mut code_buffer,
                );
            }
            Event::End(TagEnd::Emphasis) => {
                push_text(
                    "_",
                    &mut active_text,
                    in_code_block,
                    in_list_item,
                    &mut list_item_buffer,
                    in_link.is_some(),
                    &mut link_text_buffer,
                    &mut code_buffer,
                );
            }
            Event::Start(Tag::Strong) => {
                push_text(
                    "*",
                    &mut active_text,
                    in_code_block,
                    in_list_item,
                    &mut list_item_buffer,
                    in_link.is_some(),
                    &mut link_text_buffer,
                    &mut code_buffer,
                );
            }
            Event::End(TagEnd::Strong) => {
                push_text(
                    "*",
                    &mut active_text,
                    in_code_block,
                    in_list_item,
                    &mut list_item_buffer,
                    in_link.is_some(),
                    &mut link_text_buffer,
                    &mut code_buffer,
                );
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                in_link = Some(dest_url.to_string());
                link_text_buffer.clear();
            }
            Event::End(TagEnd::Link) => {
                if let Some(dest) = in_link.take() {
                    // Slack mrkdwn link syntax: <url|text>.
                    let rendered = format!("<{}|{}>", dest, link_text_buffer);
                    if in_list_item {
                        list_item_buffer.push_str(&rendered);
                    } else {
                        active_text.push_str(&rendered);
                    }
                }
                link_text_buffer.clear();
            }
            Event::Code(s) => {
                let inline = format!("`{}`", s);
                if in_list_item {
                    list_item_buffer.push_str(&inline);
                } else if in_link.is_some() {
                    link_text_buffer.push_str(&inline);
                } else {
                    active_text.push_str(&inline);
                }
            }
            Event::Text(text) => {
                let s = text.to_string();
                if in_code_block {
                    code_buffer.push_str(&s);
                } else if in_link.is_some() {
                    link_text_buffer.push_str(&s);
                } else if in_list_item {
                    list_item_buffer.push_str(&s);
                } else {
                    active_text.push_str(&s);
                }
            }
            Event::SoftBreak => {
                if in_code_block {
                    code_buffer.push('\n');
                } else if in_list_item {
                    list_item_buffer.push(' ');
                } else {
                    active_text.push(' ');
                }
            }
            Event::HardBreak => {
                if in_code_block {
                    code_buffer.push('\n');
                } else {
                    active_text.push('\n');
                }
            }
            Event::Rule => {
                flush_section(&mut blocks, &mut active_text);
                flush_list(&mut blocks, &mut list_items);
                blocks.push(json!({ "type": "divider" }));
            }
            _ => {}
        }
    }

    // Flush trailing accumulated state.
    flush_section(&mut blocks, &mut active_text);
    flush_list(&mut blocks, &mut list_items);
    let _ = (in_heading, in_list);

    blocks
}

#[allow(clippy::too_many_arguments)]
fn push_text(
    marker: &str,
    active_text: &mut String,
    in_code_block: bool,
    in_list_item: bool,
    list_item_buffer: &mut String,
    in_link: bool,
    link_text_buffer: &mut String,
    code_buffer: &mut String,
) {
    if in_code_block {
        code_buffer.push_str(marker);
        return;
    }
    if in_link {
        link_text_buffer.push_str(marker);
        return;
    }
    if in_list_item {
        list_item_buffer.push_str(marker);
        return;
    }
    active_text.push_str(marker);
}
