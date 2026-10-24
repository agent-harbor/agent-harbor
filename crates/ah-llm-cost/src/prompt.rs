// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request-side prompt-cache facts: the cache DIRECTIVES a request carries and
//! the FINGERPRINT CHAIN of its cacheable prefix.
//!
//! A miss cannot be explained, nor an expiry predicted, from the response
//! alone: the response says how many tokens were read and written, but not
//! where the breakpoints were or how long the entries were asked to live. Both
//! are on the request, and before EP14 the capture stripped them.
//!
//! ## The fingerprint chain
//!
//! Each provider caches an exact PREFIX of the prompt in a fixed order —
//! Anthropic `tools → system → messages`
//! (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>),
//! OpenAI and Gemini the request's leading items. The request is flattened into
//! that order as a list of BLOCKS (one tool definition, one system block, one
//! message content block …) and a SHA-256 hash chain is taken over them:
//! `h[i] = sha256(h[i-1] ‖ canonical(block[i]))`, seeded with the dialect and
//! the model (each model has its own cache). Two requests share a cached
//! prefix through block `i` exactly when their `h[i]` agree, so the chain
//! answers "would this have hit?" without keeping the prompt.
//!
//! Blocks are serialised canonically (object keys sorted, Anthropic
//! `cache_control` markers removed) so that moving a breakpoint does not
//! change the prefix it marks.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::usage::UsageDialect;

/// Hex characters kept from each chain hash. 48 bits: a collision between two
/// distinct prefixes of one session is negligible, and an observation of a
/// long conversation stays small.
pub const FINGERPRINT_HEX_CHARS: usize = 12;

/// Anthropic's default cache lifetime, and the conservative lifetime assumed
/// for implicit caches whose lifetime the provider does not document.
pub const DEFAULT_LIFETIME_SECS: u64 = 5 * 60;

/// The section of the prompt a block came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSection {
    Tools,
    System,
    Messages,
}

/// One explicit Anthropic `cache_control` breakpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheBreakpoint {
    /// Where the marked block sits.
    pub section: PromptSection,
    /// Index of the marked block in the flattened prompt (the breakpoint
    /// caches blocks `0..=block_index`).
    pub block_index: usize,
    /// The requested `ttl` (`"5m"`, `"1h"`), `None` for the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>,
}

/// Every cache directive a request carried.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheDirectives {
    /// Anthropic `cache_control` markers, in prompt order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub breakpoints: Vec<CacheBreakpoint>,
    /// Anthropic top-level (automatic) `cache_control`, by its `ttl`
    /// (`Some("")` when present without one). It caches through the last block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automatic: Option<String>,
    /// OpenAI `prompt_cache_key` (a routing hint; Codex sends its thread id).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// OpenAI `prompt_cache_retention` (`"in_memory"`, `"24h"`), earlier models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_retention: Option<String>,
    /// OpenAI `prompt_cache_options.ttl` (`"30m"`), current models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_ttl: Option<String>,
    /// OpenAI `prompt_cache_options.mode` (`"implicit"`, `"explicit"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_mode: Option<String>,
    /// Gemini explicit `cachedContent` resource name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_content: Option<String>,
}

impl CacheDirectives {
    /// True when the request said nothing about caching.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Parse a `ttl` string (`"5m"`, `"1h"`, `"30m"`, `"24h"`, `"90s"`) to seconds.
pub fn parse_ttl_secs(ttl: &str) -> Option<u64> {
    let ttl = ttl.trim();
    let (digits, unit) = ttl.split_at(ttl.find(|c: char| !c.is_ascii_digit())?);
    let value: u64 = digits.parse().ok()?;
    match unit {
        "s" => Some(value),
        "m" => value.checked_mul(60),
        "h" => value.checked_mul(3600),
        _ => None,
    }
}

/// The request body a dialect's fields live in: Cloud Code's `v1internal`
/// wraps the Gemini request in `{"request": …}`.
pub(crate) fn request_root(dialect: UsageDialect, request: &Value) -> &Value {
    match dialect {
        UsageDialect::GeminiGenerateContent => {
            request.get("request").filter(|inner| inner.is_object()).unwrap_or(request)
        }
        _ => request,
    }
}

/// A flattened prompt: its blocks in cache order, plus the explicit
/// breakpoints that point into it.
#[derive(Debug, Clone, Default)]
pub struct FlatPrompt {
    pub blocks: Vec<Value>,
    pub directives: CacheDirectives,
}

fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[])
}

/// Flatten a request into its cache-ordered blocks and read its directives.
pub fn flatten_request(dialect: UsageDialect, request: &Value) -> FlatPrompt {
    let root = request_root(dialect, request);
    let mut flat = FlatPrompt::default();
    let push = |flat: &mut FlatPrompt, section: PromptSection, block: Value| {
        if let Some(control) = block.get("cache_control") {
            flat.directives.breakpoints.push(CacheBreakpoint {
                section,
                block_index: flat.blocks.len(),
                ttl: control.get("ttl").and_then(Value::as_str).map(str::to_string),
            });
        }
        flat.blocks.push(block);
    };

    match dialect {
        UsageDialect::AnthropicMessages | UsageDialect::Unknown => {
            for tool in array(root, "tools") {
                push(&mut flat, PromptSection::Tools, tool.clone());
            }
            match root.get("system") {
                Some(Value::String(text)) => {
                    push(
                        &mut flat,
                        PromptSection::System,
                        serde_json::json!({"type": "text", "text": text}),
                    );
                }
                Some(Value::Array(blocks)) => {
                    for block in blocks {
                        push(&mut flat, PromptSection::System, block.clone());
                    }
                }
                _ => {}
            }
            for message in array(root, "messages") {
                let role = message.get("role").cloned().unwrap_or(Value::Null);
                match message.get("content") {
                    Some(Value::Array(blocks)) => {
                        for block in blocks {
                            // The role is part of the block's identity: the same
                            // text from the user and from the assistant is a
                            // different prefix.
                            let mut tagged = block.clone();
                            if let Value::Object(map) = &mut tagged {
                                map.insert("$role".to_string(), role.clone());
                            }
                            push(&mut flat, PromptSection::Messages, tagged);
                        }
                    }
                    Some(content) => {
                        push(
                            &mut flat,
                            PromptSection::Messages,
                            serde_json::json!({"$role": role, "content": content}),
                        );
                    }
                    None => push(&mut flat, PromptSection::Messages, message.clone()),
                }
            }
            if let Some(control) = root.get("cache_control") {
                flat.directives.automatic = Some(
                    control.get("ttl").and_then(Value::as_str).unwrap_or_default().to_string(),
                );
            }
        }
        UsageDialect::OpenAiChatCompletions => {
            for tool in array(root, "tools") {
                push(&mut flat, PromptSection::Tools, tool.clone());
            }
            for message in array(root, "messages") {
                // OpenAI-compatible providers with explicit caching (Alibaba
                // Model Studio for Qwen, MiniMax) put `cache_control` on a
                // content PART, not on the message, so `push` would not see
                // it. The marker caches the prefix through this message.
                // https://www.alibabacloud.com/help/en/model-studio/context-cache
                let part_marker = message
                    .get("cache_control")
                    .is_none()
                    .then(|| message.get("content").and_then(Value::as_array))
                    .flatten()
                    .and_then(|parts| {
                        parts.iter().rev().find_map(|part| part.get("cache_control"))
                    });
                if let Some(control) = part_marker {
                    flat.directives.breakpoints.push(CacheBreakpoint {
                        section: PromptSection::Messages,
                        block_index: flat.blocks.len(),
                        ttl: control.get("ttl").and_then(Value::as_str).map(str::to_string),
                    });
                }
                push(&mut flat, PromptSection::Messages, message.clone());
            }
        }
        UsageDialect::OpenAiResponses => {
            for tool in array(root, "tools") {
                push(&mut flat, PromptSection::Tools, tool.clone());
            }
            if let Some(instructions) = root.get("instructions").filter(|value| !value.is_null()) {
                push(&mut flat, PromptSection::System, instructions.clone());
            }
            match root.get("input") {
                Some(Value::Array(items)) => {
                    for item in items {
                        push(&mut flat, PromptSection::Messages, item.clone());
                    }
                }
                Some(input) => push(&mut flat, PromptSection::Messages, input.clone()),
                None => {}
            }
        }
        UsageDialect::GeminiGenerateContent => {
            for tool in array(root, "tools") {
                push(&mut flat, PromptSection::Tools, tool.clone());
            }
            if let Some(system) =
                root.get("systemInstruction").or_else(|| root.get("system_instruction"))
            {
                push(&mut flat, PromptSection::System, system.clone());
            }
            for content in array(root, "contents") {
                push(&mut flat, PromptSection::Messages, content.clone());
            }
            flat.directives.cached_content = root
                .get("cachedContent")
                .or_else(|| root.get("cached_content"))
                .and_then(Value::as_str)
                .map(str::to_string);
        }
    }

    if matches!(
        dialect,
        UsageDialect::OpenAiChatCompletions | UsageDialect::OpenAiResponses | UsageDialect::Unknown
    ) {
        let text = |key: &str| root.get(key).and_then(Value::as_str).map(str::to_string);
        flat.directives.prompt_cache_key = text("prompt_cache_key");
        flat.directives.prompt_cache_retention = text("prompt_cache_retention");
        if let Some(options) = root.get("prompt_cache_options") {
            flat.directives.prompt_cache_ttl =
                options.get("ttl").and_then(Value::as_str).map(str::to_string);
            flat.directives.prompt_cache_mode =
                options.get("mode").and_then(Value::as_str).map(str::to_string);
        }
    }
    flat
}

/// Serialise a JSON value with sorted object keys and every `cache_control`
/// key removed, so the bytes depend only on the content.
pub(crate) fn canonical(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().filter(|key| *key != "cache_control").collect();
            keys.sort();
            out.push(b'{');
            for (index, key) in keys.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                // Keys are serialised as JSON strings so a key containing a
                // quote cannot collide with another layout.
                out.extend_from_slice(serde_json::to_string(key).unwrap_or_default().as_bytes());
                out.push(b':');
                canonical(&map[*key], out);
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(b',');
                }
                canonical(item, out);
            }
            out.push(b']');
        }
        other => out.extend_from_slice(other.to_string().as_bytes()),
    }
}

fn hex_prefix(digest: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    digest
        .iter()
        .flat_map(|byte| {
            [
                HEX[(byte >> 4) as usize] as char,
                HEX[(byte & 0xf) as usize] as char,
            ]
        })
        .take(FINGERPRINT_HEX_CHARS)
        .collect()
}

/// The fingerprint chain over a flattened prompt: entry `i` identifies the
/// prefix through block `i`.
pub fn fingerprint_chain(dialect: UsageDialect, model: &str, blocks: &[Value]) -> Vec<String> {
    let mut state: [u8; 32] =
        Sha256::digest(format!("ah-prefix-v1\u{0}{dialect:?}\u{0}{model}").as_bytes()).into();
    let mut chain = Vec::with_capacity(blocks.len());
    let mut buffer = Vec::new();
    for block in blocks {
        buffer.clear();
        canonical(block, &mut buffer);
        let mut hasher = Sha256::new();
        hasher.update(state);
        hasher.update(&buffer);
        state = hasher.finalize().into();
        chain.push(hex_prefix(&state));
    }
    chain
}

/// One position at which this request asks the provider to cache (or, for
/// implicit caching, at which the provider caches anyway), and for how long.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachePoint {
    /// The last block the cached prefix covers.
    pub block_index: usize,
    /// Requested lifetime in seconds.
    pub lifetime_secs: u64,
    /// `true` for an explicit breakpoint, `false` for implicit caching.
    pub explicit: bool,
}

/// Where a request's prefix is cached, from its dialect and directives.
///
/// - Anthropic: each `cache_control` breakpoint, plus the automatic one at the
///   last block; with neither the request is not cached at all.
/// - OpenAI and Gemini: caching is implicit, so the whole prompt is a cache
///   point, living for the requested lifetime when one is stated
///   (`prompt_cache_options.ttl`, `prompt_cache_retention: "24h"`) and
///   otherwise for [`DEFAULT_LIFETIME_SECS`] — a deliberately SHORT guess,
///   because "in memory" retention and Gemini's implicit lifetime are not
///   documented, and over-predicting a hit is the worse error.
pub fn cache_points(dialect: UsageDialect, flat: &FlatPrompt) -> Vec<CachePoint> {
    let mut points = Vec::new();
    let Some(last) = flat.blocks.len().checked_sub(1) else {
        return points;
    };
    match dialect {
        UsageDialect::AnthropicMessages | UsageDialect::Unknown => {
            for breakpoint in &flat.directives.breakpoints {
                points.push(CachePoint {
                    block_index: breakpoint.block_index,
                    lifetime_secs: breakpoint
                        .ttl
                        .as_deref()
                        .and_then(parse_ttl_secs)
                        .unwrap_or(DEFAULT_LIFETIME_SECS),
                    explicit: true,
                });
            }
            if let Some(ttl) = flat.directives.automatic.as_deref() {
                points.push(CachePoint {
                    block_index: last,
                    lifetime_secs: parse_ttl_secs(ttl).unwrap_or(DEFAULT_LIFETIME_SECS),
                    explicit: true,
                });
            }
        }
        UsageDialect::OpenAiChatCompletions | UsageDialect::OpenAiResponses => {
            let lifetime = flat
                .directives
                .prompt_cache_ttl
                .as_deref()
                .and_then(parse_ttl_secs)
                .or_else(|| {
                    flat.directives.prompt_cache_retention.as_deref().and_then(parse_ttl_secs)
                })
                .unwrap_or(DEFAULT_LIFETIME_SECS);
            points.push(CachePoint {
                block_index: last,
                lifetime_secs: lifetime,
                explicit: false,
            });
        }
        UsageDialect::GeminiGenerateContent => points.push(CachePoint {
            block_index: last,
            lifetime_secs: DEFAULT_LIFETIME_SECS,
            explicit: false,
        }),
    }
    points.sort_by_key(|point| point.block_index);
    points.dedup_by_key(|point| point.block_index);
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_breakpoints_and_ttls_are_recorded_in_prompt_order() {
        let request = json!({
            "model": "claude-opus-5-5",
            "cache_control": {"type": "ephemeral"},
            "tools": [{"name": "a"}, {"name": "b", "cache_control": {"type": "ephemeral", "ttl": "1h"}}],
            "system": [{"type": "text", "text": "sys", "cache_control": {"type": "ephemeral"}}],
            "messages": [{"role": "user", "content": "hi"}]
        });
        let flat = flatten_request(UsageDialect::AnthropicMessages, &request);
        assert_eq!(flat.blocks.len(), 4);
        assert_eq!(flat.directives.breakpoints.len(), 2);
        assert_eq!(flat.directives.breakpoints[0].block_index, 1);
        assert_eq!(flat.directives.breakpoints[0].ttl.as_deref(), Some("1h"));
        assert_eq!(flat.directives.automatic.as_deref(), Some(""));
        let points = cache_points(UsageDialect::AnthropicMessages, &flat);
        assert_eq!(
            points.iter().map(|p| (p.block_index, p.lifetime_secs)).collect::<Vec<_>>(),
            vec![(1, 3600), (2, 300), (3, 300)]
        );
    }

    #[test]
    fn moving_a_breakpoint_does_not_change_the_prefix_it_marks() {
        let a = json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "x", "cache_control": {"type": "ephemeral"}}]}]});
        let b = json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "x"}]}]});
        let chain = |request: &Value| {
            let flat = flatten_request(UsageDialect::AnthropicMessages, request);
            fingerprint_chain(UsageDialect::AnthropicMessages, "m", &flat.blocks)
        };
        assert_eq!(chain(&a), chain(&b));
    }

    #[test]
    fn the_model_is_part_of_the_prefix() {
        let blocks = vec![json!({"text": "same"})];
        assert_ne!(
            fingerprint_chain(UsageDialect::AnthropicMessages, "claude-opus-5-5", &blocks),
            fingerprint_chain(
                UsageDialect::AnthropicMessages,
                "claude-sonnet-5-5",
                &blocks
            )
        );
    }

    #[test]
    fn openai_directives_are_read() {
        let request = json!({"input": "hi", "prompt_cache_key": "thread-1",
                             "prompt_cache_options": {"ttl": "30m", "mode": "implicit"}});
        let flat = flatten_request(UsageDialect::OpenAiResponses, &request);
        assert_eq!(
            flat.directives.prompt_cache_key.as_deref(),
            Some("thread-1")
        );
        assert_eq!(flat.directives.prompt_cache_ttl.as_deref(), Some("30m"));
        let points = cache_points(UsageDialect::OpenAiResponses, &flat);
        assert_eq!(points[0].lifetime_secs, 1800);
    }

    #[test]
    fn a_cache_control_on_an_openai_compatible_content_part_is_a_breakpoint() {
        // Alibaba Model Studio's explicit cache marks a content part of an
        // OpenAI-compatible message; the marker must be recorded, and the
        // prefix fingerprint must not depend on it.
        let marked = json!({"messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": [{"type": "text", "text": "long", "cache_control": {"type": "ephemeral"}}]}
        ]});
        let unmarked = json!({"messages": [
            {"role": "system", "content": "sys"},
            {"role": "user", "content": [{"type": "text", "text": "long"}]}
        ]});
        let flat = flatten_request(UsageDialect::OpenAiChatCompletions, &marked);
        assert_eq!(flat.directives.breakpoints.len(), 1);
        assert_eq!(flat.directives.breakpoints[0].block_index, 1);
        assert_eq!(
            flat.directives.breakpoints[0].section,
            PromptSection::Messages
        );
        let plain = flatten_request(UsageDialect::OpenAiChatCompletions, &unmarked);
        assert!(plain.directives.breakpoints.is_empty());
        assert_eq!(
            fingerprint_chain(UsageDialect::OpenAiChatCompletions, "m", &flat.blocks),
            fingerprint_chain(UsageDialect::OpenAiChatCompletions, "m", &plain.blocks)
        );
    }

    #[test]
    fn ttl_strings_parse() {
        assert_eq!(parse_ttl_secs("5m"), Some(300));
        assert_eq!(parse_ttl_secs("1h"), Some(3600));
        assert_eq!(parse_ttl_secs("24h"), Some(86_400));
        assert_eq!(parse_ttl_secs("in_memory"), None);
        assert_eq!(parse_ttl_secs(""), None);
    }
}
