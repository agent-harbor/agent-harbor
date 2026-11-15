// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reconciliation, tool sets and the answer's time-dependent fields over
//! captured requests (`just test-rust-package ah-llm-cost context_breakdown`;
//! LRC-AREQ4; milestone M4).
//!
//! One stand-in, justified: the [`Stub`] counter replaces a tokenizer so the
//! reconciliation is exercised with counts that disagree with the provider's
//! total by more than 20% (a proportional estimate for a Claude request is
//! exactly such a case). What the real tokenizers count is covered by
//! `crates/llm-api-proxy/tests/context_breakdown_counting.rs`. Everything else
//! is real: the captured requests of `tests/fixtures/context-requests/`
//! (Claude Code 2.1.312, Codex 0.165.0), the real extractors and the built-in
//! price table.
//!
//! The expected per-part counts are taken from the capture's own sections
//! (its `system`, `tools` and message texts, read here straight from the JSON,
//! not through the extractor), and the prices from the provider's published
//! table, not from the code.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::test_log::TestLog;

/// A counter of `chars * numerator / denominator` tokens (rounded up).
struct Stub {
    numerator: u64,
    denominator: u64,
}

impl TokenCounter for Stub {
    fn count(&self, text: &str) -> u64 {
        (text.chars().count() as u64 * self.numerator).div_ceil(self.denominator)
    }
}

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/context-requests")
        .join(name);
    serde_json::from_str(&std::fs::read_to_string(&path).expect("read the fixture")).expect("JSON")
}

const CLAUDE: &str = "claude-code-2.1.312-sdk-tools-turn4.json";
const CODEX: &str = "codex-0.165.0-exec-command-turn4.json";

fn usage(uncached: u64, read: u64, write_5m: u64, write_1h: u64, output: u64) -> UsageBreakdown {
    UsageBreakdown {
        uncached_input: uncached,
        cache_read: read,
        cache_write_5m: write_5m,
        cache_write_1h: write_1h,
        cache_write_default: 0,
        output,
    }
}

struct Case {
    body: Vec<u8>,
    dialect: UsageDialect,
    agent: Agent,
    model: &'static str,
    usage: UsageBreakdown,
    completed_at_ms: u64,
}

impl Case {
    fn claude(request: &Value, usage: UsageBreakdown) -> Self {
        Self {
            body: serde_json::to_vec(request).expect("serialise"),
            dialect: UsageDialect::AnthropicMessages,
            agent: Agent::ClaudeCode,
            model: "claude-sonnet-4-5",
            usage,
            completed_at_ms: 1_000_000,
        }
    }

    fn codex(request: &Value, usage: UsageBreakdown) -> Self {
        Self {
            body: serde_json::to_vec(request).expect("serialise"),
            dialect: UsageDialect::OpenAiResponses,
            agent: Agent::Codex,
            model: "gpt-5",
            usage,
            completed_at_ms: 1_000_000,
        }
    }

    fn compute(
        &self,
        counter: &dyn TokenCounter,
        reason: CountingReason,
        budget: &Budget,
    ) -> Result<CountedBreakdown, BreakdownError> {
        let input = BreakdownInput {
            session_id: "ses-1",
            request_id: "req_1",
            model: self.model,
            body: &self.body,
            dialect: self.dialect,
            agent: self.agent,
            usage: self.usage,
            window_tokens: 200_000,
            window_basis: WindowBasis::Catalog,
            completed_at_ms: self.completed_at_ms,
            now_ms: self.completed_at_ms + 1_000,
        };
        compute(
            &input,
            Counting {
                counter,
                method: CountingMethod::Estimated,
                reason,
            },
            budget,
        )
    }
}

fn table() -> PriceTable {
    PriceTable::builtin().expect("the built-in table")
}

fn part(answer: &ContextBreakdown, kind: PartKind) -> &Part {
    answer.parts.iter().find(|p| p.kind == kind).expect("a part of every kind")
}

/// The text of the capture's own sections, read straight from the JSON.
struct Sections {
    system: String,
    tools: String,
    memory: String,
    messages: String,
}

fn claude_sections(request: &Value) -> Sections {
    let system = request["system"]
        .as_array()
        .expect("system blocks")
        .iter()
        .map(|b| b["text"].as_str().expect("text").to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let tools = request["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let mut memory = Vec::new();
    let mut messages = Vec::new();
    for message in request["messages"].as_array().expect("messages") {
        match message["content"].as_array() {
            Some(blocks) => {
                for block in blocks {
                    let text = match block["type"].as_str().expect("a block type") {
                        "text" => block["text"].as_str().expect("text").to_string(),
                        "tool_use" => format!(
                            "{} {}",
                            block["name"].as_str().expect("name"),
                            block["input"]
                        ),
                        "tool_result" => match &block["content"] {
                            Value::String(s) => s.clone(),
                            other => other
                                .as_array()
                                .expect("blocks")
                                .iter()
                                .map(|b| b["text"].as_str().unwrap_or_default().to_string())
                                .collect::<Vec<_>>()
                                .join("\n"),
                        },
                        other => panic!("unexpected block {other}"),
                    };
                    // The CLAUDE.md reminder is the memory part.
                    if text.contains("Codebase and user instructions are shown below") {
                        memory.push(text);
                    } else {
                        messages.push(text);
                    }
                }
            }
            None => messages.push(message["content"].as_str().expect("string content").to_string()),
        }
    }
    Sections {
        system,
        tools,
        memory: memory.join("\n"),
        messages: messages.join("\n"),
    }
}

#[test]
fn context_breakdown_the_parts_sum_exactly_to_the_providers_prompt_tokens() {
    let mut log = TestLog::new("context_breakdown_parts_sum");
    let request = fixture(CLAUDE);
    let sections = claude_sections(&request);
    // The provider reported 21,057 prompt tokens (3 uncached, the rest read
    // from the cache); the stub counts one token per 2 characters, which is
    // far more than the provider's total (the scaling must bring it down).
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 287));
    let stub = Stub {
        numerator: 1,
        denominator: 2,
    };
    let counted = case
        .compute(&stub, CountingReason::Proportional, &Budget::default())
        .expect("a breakdown");
    let answer = counted.answer(case.completed_at_ms + 5_000, Some(&table()));
    log.line(serde_json::to_string_pretty(&answer).expect("JSON"));

    // The four parts, in order, sum to the provider's total exactly.
    let kinds: Vec<PartKind> = answer.parts.iter().map(|p| p.kind).collect();
    assert_eq!(
        kinds,
        [
            PartKind::System,
            PartKind::Tools,
            PartKind::Memory,
            PartKind::Messages
        ]
    );
    let sum: u64 = answer.parts.iter().map(|p| p.tokens).sum();
    assert_eq!(sum, 21_057);
    assert_eq!(answer.prompt.tokens, 21_057);
    assert_eq!(answer.output.tokens, 287);

    // The per-part expectations come from the capture's own sections: each
    // part is the stub's count of that section times the factor that brings
    // the total to the provider's, within one token of rounding.
    let counts = [
        &sections.system,
        &sections.tools,
        &sections.memory,
        &sections.messages,
    ]
    .map(|text| stub.count(text));
    let total: u64 = counts.iter().sum();
    assert!(
        total as f64 > 21_057.0 * 1.2,
        "the stub must disagree with the provider by more than 20% (it counted {total})"
    );
    let factor = 21_057.0 / total as f64;
    for (kind, count) in kinds.iter().zip(counts) {
        let expected = count as f64 * factor;
        let got = part(&answer, *kind).tokens as f64;
        assert!(
            (got - expected).abs() <= 1.0,
            "{kind:?}: {got} is not within one token of {expected}"
        );
    }
    assert!(
        (answer.counting.scale - factor).abs() < 0.01,
        "scale {} vs {factor}",
        answer.counting.scale
    );
    assert!(answer.counting.estimated);
    assert_eq!(answer.counting.reason, CountingReason::Proportional);
    assert!(answer.parts.iter().all(|p| p.estimated));

    // The memory part is the CLAUDE.md reminder: it is more than nothing and
    // far less than the tool definitions.
    assert!(part(&answer, PartKind::Memory).tokens > 0);
    assert!(part(&answer, PartKind::Memory).tokens < part(&answer, PartKind::Tools).tokens);
}

#[test]
fn context_breakdown_the_sum_is_exact_whatever_the_counts_were() {
    let request = fixture(CLAUDE);
    // Counters from far too small to far too large, and an awkward total.
    for (numerator, denominator, prompt) in [
        (1, 100, 21_057),
        (1, 3, 1),
        (7, 1, 999_999),
        (1, 4, 13),
        (3, 2, 2),
    ] {
        let case = Case::claude(&request, usage(prompt, 0, 0, 0, 5));
        let stub = Stub {
            numerator,
            denominator,
        };
        let counted = case
            .compute(&stub, CountingReason::Proportional, &Budget::default())
            .expect("a breakdown");
        let answer = counted.answer(case.completed_at_ms, None);
        let sum: u64 = answer.parts.iter().map(|p| p.tokens).sum();
        assert_eq!(
            sum, prompt,
            "stub {numerator}/{denominator} must reconcile to {prompt}"
        );
    }
}

#[test]
fn context_breakdown_without_the_rescale_the_parts_would_not_sum() {
    // The negative control of the exact sum: the raw counts of the stub differ
    // from the provider's total, so a breakdown that skipped the rescale would
    // report parts that do not sum to it.
    let request = fixture(CLAUDE);
    let sections = claude_sections(&request);
    let stub = Stub {
        numerator: 1,
        denominator: 2,
    };
    let raw: u64 = [
        &sections.system,
        &sections.tools,
        &sections.memory,
        &sections.messages,
    ]
    .iter()
    .map(|text| stub.count(text))
    .sum();
    assert_ne!(
        raw, 21_057,
        "the unscaled counts must not already be the total"
    );
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 1));
    let answer = case
        .compute(&stub, CountingReason::Proportional, &Budget::default())
        .expect("a breakdown")
        .answer(1, None);
    assert_eq!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), 21_057);
    assert_ne!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), raw);
}

#[test]
fn context_breakdown_a_provider_total_of_zero_is_refused() {
    let case = Case::claude(&fixture(CLAUDE), usage(0, 0, 0, 0, 12));
    let result = case.compute(
        &Stub {
            numerator: 1,
            denominator: 4,
        },
        CountingReason::Proportional,
        &Budget::default(),
    );
    assert_eq!(result.unwrap_err(), BreakdownError::NoPromptTokens);
}

#[test]
fn context_breakdown_a_body_that_is_not_a_request_is_unparseable() {
    let mut case = Case::claude(&fixture(CLAUDE), usage(5, 0, 0, 0, 1));
    case.body = b"not json at all".to_vec();
    let error = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 4,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        BreakdownError::Unparseable(RequestError::NotJson)
    ));
    case.body = b"{\"hello\": 1}".to_vec();
    case.dialect = UsageDialect::Unknown;
    let error = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 4,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        BreakdownError::Unparseable(RequestError::UnknownDialect)
    ));
}

#[test]
fn context_breakdown_mcp_tools_split_into_one_set_per_server_by_prefix() {
    let mut log = TestLog::new("context_breakdown_mcp_sets");
    let mut request = fixture(CLAUDE);
    let tools = request["tools"].as_array_mut().expect("tools");
    let builtin = tools.len();
    for (name, description) in [
        (
            "mcp__playwright__browser_click",
            "Click on an element of the page",
        ),
        (
            "mcp__playwright__browser_snapshot",
            "Capture an accessibility snapshot of the current page",
        ),
        ("mcp__playwright__browser_navigate", "Navigate to a URL"),
        (
            "mcp__github__create_issue",
            "Create an issue in a repository",
        ),
        // Not a server prefix: no tool part after the server, so built-in.
        ("mcp__broken", "A name that follows no convention"),
    ] {
        tools.push(json!({"name": name, "description": description, "input_schema": {"type": "object", "properties": {}}}));
    }
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 1));
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None);
    log.line(serde_json::to_string_pretty(&answer.tool_sets).expect("JSON"));
    let labels: Vec<(&str, u32)> =
        answer.tool_sets.iter().map(|s| (s.label.as_str(), s.tools)).collect();
    assert_eq!(
        labels,
        [
            ("built-in", u32::try_from(builtin + 1).expect("fits")),
            ("mcp__github", 1),
            ("mcp__playwright", 3)
        ]
    );
    // The overlays never exceed their part.
    let tools_part = part(&answer, PartKind::Tools).tokens;
    assert!(answer.tool_sets.iter().map(|s| s.tokens).sum::<u64>() <= tools_part);
    assert!(answer.tool_sets.iter().all(|s| s.tokens > 0));
}

#[test]
fn context_breakdown_a_request_with_no_tools_has_a_tools_part_of_zero_and_no_tool_sets() {
    let mut request = fixture(CLAUDE);
    request.as_object_mut().expect("an object").remove("tools");
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 1));
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None);
    assert_eq!(part(&answer, PartKind::Tools).tokens, 0);
    assert!(answer.tool_sets.is_empty());
    assert_eq!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), 21_057);
}

#[test]
fn context_breakdown_files_and_contributors_stay_inside_their_parts() {
    let mut log = TestLog::new("context_breakdown_files_inside_parts");
    let request = fixture(CLAUDE);
    // A provider total far below the stub's counts forces the clamp to work.
    let case = Case::claude(&request, usage(400, 0, 0, 0, 1));
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 1,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None);
    log.line(serde_json::to_string_pretty(&answer).expect("JSON"));
    let memory = part(&answer, PartKind::Memory).tokens;
    let messages = part(&answer, PartKind::Messages).tokens;
    assert!(
        answer.files.iter().map(|f| f.tokens).sum::<u64>() + answer.files_omitted.tokens
            <= memory + messages
    );
    assert!(answer.other_tool_results.tokens <= messages);
    for item in &answer.largest_items {
        assert!(item.tokens() <= messages);
    }
    // The files are by descending tokens and the largest items too.
    assert!(answer.files.windows(2).all(|w| w[0].tokens >= w[1].tokens));
    assert!(answer.largest_items.windows(2).all(|w| w[0].tokens() >= w[1].tokens()));
    assert!(answer.largest_items.len() <= LARGEST_ITEMS_MAX);
    // The Bash result is the one other tool result.
    assert_eq!(answer.other_tool_results.count, 1);
}

#[test]
fn context_breakdown_names_files_and_items_but_never_carries_text() {
    let request = fixture(CLAUDE);
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 1));
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, Some(&table()));
    let json = serde_json::to_string(&answer).expect("JSON");
    // Paths and ranges are in; the text of the files and messages is not.
    assert!(json.contains("/tmp/ctxcap/project/src/a.rs"));
    for secret in [
        "alpha_28",
        "hello-from-bash",
        "pub fn beta_2",
        "Inspect the sources",
        "four-space indentation",
        "line one",
    ] {
        assert!(!json.contains(secret), "the answer carries `{secret}`");
    }
    // Largest items are named by tool and turn.
    assert!(answer.largest_items.iter().all(|item| match item {
        LargestItem::ToolResult { tool, turn, .. } => !tool.is_empty() && *turn >= 1,
        LargestItem::Attachment {
            media_type, turn, ..
        } => !media_type.is_empty() && *turn >= 1,
    }));
    // The wire shape: camelCase fields and tagged items.
    let value: Value = serde_json::from_str(&json).expect("JSON");
    for key in [
        "sessionId",
        "requestId",
        "answeredAtMs",
        "computedAtMs",
        "window",
        "prompt",
        "output",
        "counting",
        "parts",
        "toolSets",
        "files",
        "filesOmitted",
        "otherToolResults",
        "largestItems",
        "cache",
    ] {
        assert!(value.get(key).is_some(), "the answer has `{key}`");
    }
    assert_eq!(value["counting"]["method"], "estimated");
    assert_eq!(value["counting"]["reason"], "proportional");
    assert_eq!(value["window"]["source"], "catalog");
    assert_eq!(value["largestItems"][0]["kind"], "toolResult");
}

#[test]
fn context_breakdown_attachments_are_named_by_media_type_and_turn() {
    let mut request = fixture(CLAUDE);
    // A PNG header announcing 1000x800 pixels (24 bytes, base64) in the first
    // user message (turn 1): about 1,067 tokens by the provider's formula,
    // which puts it among the largest items.
    let png = "iVBORw0KGgoAAAANSUhEUgAAA+gAAAMg";
    request["messages"][0]["content"]
        .as_array_mut()
        .expect("blocks")
        .push(json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": png}}));
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 1));
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None);
    let attachment = answer
        .largest_items
        .iter()
        .find_map(|item| match item {
            LargestItem::Attachment {
                media_type,
                turn,
                estimated,
                ..
            } => Some((media_type.clone(), *turn, *estimated)),
            LargestItem::ToolResult { .. } => None,
        })
        .expect("the image is among the largest items");
    assert_eq!(attachment, ("image/png".to_string(), 1, true));
}

#[test]
fn context_breakdown_files_are_bounded_at_200_ranges_at_64_and_the_answer_at_256_kib() {
    let mut log = TestLog::new("context_breakdown_bounds");
    // One Grep over 250 files, each printing 70 distinct lines with a long
    // path: more files than the list holds, more ranges than a file lists,
    // and more bytes than an answer may take.
    let mut result = String::new();
    for file in 0..250 {
        let path = format!("/{}/file-{file:03}.rs", "d".repeat(900));
        for line in (1..=140).step_by(2) {
            result.push_str(&format!("{path}:{line}:text\n"));
        }
    }
    let request = json!({
        "system": "s", "max_tokens": 1,
        "tools": [{"name": "Grep"}],
        "messages": [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Grep",
                "input": {"pattern": "text", "output_mode": "content"}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": result}]}
        ]
    });
    let case = Case::claude(&request, usage(5_000_000, 0, 0, 0, 1));
    let answer = case
        .compute(
            &CharsOverFour,
            CountingReason::NoTokenizer,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None);
    let bytes = serde_json::to_vec(&answer).expect("JSON").len();
    log.line(format!(
        "files {} omitted {:?} bytes {bytes}",
        answer.files.len(),
        answer.files_omitted
    ));
    assert!(bytes <= ANSWER_BYTES_MAX, "the answer is {bytes} bytes");
    assert!(answer.files.len() <= FILES_MAX);
    assert_eq!(
        answer.files.len() as u32 + answer.files_omitted.count,
        250,
        "every file is listed or counted"
    );
    assert!(answer.files_omitted.count >= 50);
    assert!(answer.files_omitted.tokens > 0);
    for file in &answer.files {
        let ranges = file.ranges.as_ref().expect("ranges");
        assert_eq!(ranges.len(), RANGES_PER_FILE_MAX);
        assert!(file.ranges_truncated, "70 ranges existed, 64 are listed");
    }
}

#[test]
fn context_breakdown_a_spent_budget_estimates_what_it_could_not_count_and_says_so() {
    let request = fixture(CLAUDE);
    let case = Case::claude(&request, usage(3, 21_054, 0, 0, 1));
    // The counter must never be asked once the budget is spent.
    struct Panics;
    impl TokenCounter for Panics {
        fn count(&self, _: &str) -> u64 {
            panic!("counted after the budget ran out");
        }
    }
    let answer = case
        .compute(&Panics, CountingReason::Ok, &Budget::spent())
        .expect("a breakdown")
        .answer(1, None);
    assert_eq!(answer.counting.reason, CountingReason::Budget);
    assert!(answer.counting.estimated);
    assert!(answer.parts.iter().all(|p| p.estimated));
    assert_eq!(
        answer.parts.iter().map(|p| p.tokens).sum::<u64>(),
        21_057,
        "the sum is still exact"
    );
    assert!(answer.files.iter().all(|f| f.estimated));
}

#[test]
fn context_breakdown_an_exact_tokenizer_marks_nothing_estimated() {
    let request = fixture(CODEX);
    let usage = UsageBreakdown {
        uncached_input: 100,
        cache_read: 5_000,
        cache_write_5m: 0,
        cache_write_1h: 0,
        cache_write_default: 0,
        output: 30,
    };
    let case = Case::codex(&request, usage);
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 4,
            },
            CountingReason::Ok,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None);
    assert!(!answer.counting.estimated);
    assert_eq!(answer.counting.reason, CountingReason::Ok);
    assert!(answer.parts.iter().all(|p| !p.estimated));
    assert!(answer.files.iter().all(|f| !f.estimated));
    assert_eq!(answer.parts.iter().map(|p| p.tokens).sum::<u64>(), 5_100);
    // Codex: the AGENTS.md instructions are the memory part, `exec_command` and
    // the other tools are built-in.
    assert!(part(&answer, PartKind::Memory).tokens > 0);
    assert_eq!(answer.tool_sets.len(), 1);
    assert_eq!(answer.tool_sets[0].label, "built-in");
}

// ---------------------------------------------------------------------------
// Time-dependent fields
// ---------------------------------------------------------------------------

#[test]
fn context_breakdown_the_cache_fields_are_recomputed_at_each_answer() {
    let mut log = TestLog::new("context_breakdown_cache_fields");
    let request = fixture(CLAUDE);
    // 5-minute writes (the response says so), reads and an uncached remainder.
    let case = Case::claude(&request, usage(3, 20_000, 1_054, 0, 287));
    let counted = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown");
    let table = table();

    let at = |ms: u64| counted.answer(case.completed_at_ms + ms, Some(&table));
    let first = at(60_000);
    let later = at(200_000);
    let after = at(301_000);
    log.line(serde_json::to_string_pretty(&later.cache).expect("JSON"));

    // The tier the response wrote at is the lifetime in use: 5 minutes.
    assert_eq!(first.cache.lifetime, CacheLifetime::FiveMinutes);
    assert_eq!(first.cache.expires_in_ms, Some(240_000));
    assert_eq!(later.cache.expires_in_ms, Some(100_000));
    assert!(!later.cache.expired);
    // Past the lifetime: zero and expired.
    assert_eq!(after.cache.expires_in_ms, Some(0));
    assert!(after.cache.expired);
    // The counted fields did not move; the answer's own clock did.
    assert_eq!(first.parts, after.parts);
    assert_eq!(first.computed_at_ms, after.computed_at_ms);
    assert_eq!(first.answered_at_ms, case.completed_at_ms + 60_000);
    assert_eq!(after.answered_at_ms, case.completed_at_ms + 301_000);
    // The shares are the request's usage categories.
    assert_eq!(
        (
            first.cache.read_tokens,
            first.cache.write5m_tokens,
            first.cache.write1h_tokens,
            first.cache.uncached_tokens
        ),
        (20_000, 1_054, 0, 3)
    );

    // A 1-hour write lasts an hour.
    let hour = Case::claude(&request, usage(3, 0, 0, 21_054, 1))
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(case.completed_at_ms + 60_000, Some(&table));
    assert_eq!(hour.cache.lifetime, CacheLifetime::OneHour);
    assert_eq!(hour.cache.expires_in_ms, Some(3_540_000));
}

#[test]
fn context_breakdown_the_cost_if_cold_prices_the_prefix_at_the_write_rate_of_the_tier() {
    // Claude Sonnet 4.5, published prices per million tokens
    // (https://docs.anthropic.com/en/docs/about-claude/pricing): $3 input,
    // $3.75 for a 5-minute write, $6 for a 1-hour write.
    let request = fixture(CLAUDE);
    let table = table();
    let compute = |breakdown: UsageBreakdown| {
        Case::claude(&request, breakdown)
            .compute(
                &Stub {
                    numerator: 1,
                    denominator: 3,
                },
                CountingReason::Proportional,
                &Budget::default(),
            )
            .expect("a breakdown")
            .answer(1_000_000, Some(&table))
    };

    // 20,000 read + 1,054 written (5m) + 3 uncached: the 21,054-token prefix is
    // rewritten at $3.75 and the 3 uncached tokens cost $3 each.
    let five = compute(usage(3, 20_000, 1_054, 0, 287));
    assert_eq!(
        five.cost_if_cold_micro_usd,
        Some((21_054.0f64 * 3.75 + 3.0 * 3.0).round() as u64)
    );
    let basis = five.price_basis.expect("a priced model has a basis");
    assert_eq!(basis.model, "claude-sonnet-4-5");
    assert!(!basis.table_version.is_empty());

    // The same tokens written to a 1-hour entry are rewritten at $6.
    let hour = compute(usage(3, 20_000, 0, 1_054, 287));
    assert_eq!(
        hour.cost_if_cold_micro_usd,
        Some((21_054.0f64 * 6.0 + 3.0 * 3.0).round() as u64)
    );
    assert!(hour.cost_if_cold_micro_usd > five.cost_if_cold_micro_usd);

    // Output is excluded.
    let no_output = compute(usage(3, 20_000, 1_054, 0, 0));
    assert_eq!(
        no_output.cost_if_cold_micro_usd,
        five.cost_if_cold_micro_usd
    );

    // A model the table does not price has no cost and no basis, never 0.
    let mut case = Case::claude(&request, usage(3, 20_000, 1_054, 0, 1));
    case.model = "some-unpriced-model";
    let unpriced = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, Some(&table));
    assert_eq!(unpriced.cost_if_cold_micro_usd, None);
    assert_eq!(unpriced.price_basis, None);
    let json = serde_json::to_value(&unpriced).expect("JSON");
    assert!(json.get("costIfColdMicroUsd").is_none() && json.get("priceBasis").is_none());
    // Without a table nothing is priced either.
    assert_eq!(five_without_table(&request).cost_if_cold_micro_usd, None);
}

fn five_without_table(request: &Value) -> ContextBreakdown {
    Case::claude(request, usage(3, 20_000, 1_054, 0, 1))
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(1, None)
}

#[test]
fn context_breakdown_an_unknown_lifetime_has_no_expiry_and_openai_has_one_default_lifetime() {
    // A Claude request with no `cache_control` and no cache tokens in the
    // usage: the lifetime is not known and no expiry is invented.
    let mut request = fixture(CLAUDE);
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("cache_control");
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut request);
    let answer = Case::claude(&request, usage(21_057, 0, 0, 0, 1))
        .compute(
            &Stub {
                numerator: 1,
                denominator: 3,
            },
            CountingReason::Proportional,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(5, None);
    assert_eq!(answer.cache.lifetime, CacheLifetime::Unknown);
    assert_eq!(answer.cache.expires_in_ms, None);
    assert!(!answer.cache.expired);
    let json = serde_json::to_value(&answer).expect("JSON");
    assert!(json["cache"].get("expiresInMs").is_none());

    // OpenAI's one automatic lifetime, by the request's cache points.
    let codex = fixture(CODEX);
    let case = Case::codex(&codex, usage(100, 5_000, 0, 0, 30));
    let answer = case
        .compute(
            &Stub {
                numerator: 1,
                denominator: 4,
            },
            CountingReason::Ok,
            &Budget::default(),
        )
        .expect("a breakdown")
        .answer(case.completed_at_ms + 10_000, None);
    assert_eq!(answer.cache.lifetime, CacheLifetime::Default);
    assert_eq!(
        answer.cache.expires_in_ms,
        Some(290_000),
        "the 5-minute default, 10 seconds on"
    );
}

// ---------------------------------------------------------------------------
// Reconciliation
// ---------------------------------------------------------------------------

#[test]
fn context_breakdown_largest_remainder_sums_exactly_and_ties_go_to_the_earlier() {
    assert_eq!(largest_remainder(&[1, 1, 1], 10), [4, 3, 3]);
    assert_eq!(largest_remainder(&[50, 30, 20], 100), [50, 30, 20]);
    assert_eq!(largest_remainder(&[3, 3, 3, 1], 7), [2, 2, 2, 1]);
    assert_eq!(
        largest_remainder(&[0, 0, 0, 0], 9),
        [0, 0, 0, 9],
        "all-zero weights give the last part everything"
    );
    assert_eq!(largest_remainder(&[], 9), Vec::<u64>::new());
    assert_eq!(largest_remainder(&[5, 5], 0), [0, 0]);
    // A large total does not overflow.
    let shares = largest_remainder(&[u64::MAX / 4, u64::MAX / 4, 1], u64::MAX / 2);
    assert_eq!(shares.iter().sum::<u64>(), u64::MAX / 2);
    // Exactness over many shapes.
    for total in [1u64, 2, 17, 1000, 123_457] {
        for weights in [
            vec![1u64, 2, 3, 4],
            vec![7, 0, 0, 1],
            vec![1, 1, 1, 1, 1, 1, 1],
        ] {
            assert_eq!(
                largest_remainder(&weights, total).iter().sum::<u64>(),
                total
            );
        }
    }
}

#[test]
fn context_breakdown_tool_set_labels_follow_the_mcp_convention() {
    assert_eq!(tool_set_label("Read"), "built-in");
    assert_eq!(
        tool_set_label("mcp__playwright__browser_click"),
        "mcp__playwright"
    );
    assert_eq!(tool_set_label("mcp__github__create__issue"), "mcp__github");
    assert_eq!(tool_set_label("mcp__broken"), "built-in");
    assert_eq!(tool_set_label("mcp____x"), "built-in");
    assert_eq!(tool_set_label("exec_command"), "built-in");
}

#[test]
fn context_breakdown_the_scaled_estimate_is_characters_over_four_rounded_up() {
    assert_eq!(CharsOverFour.count(""), 0);
    assert_eq!(CharsOverFour.count("abcd"), 1);
    assert_eq!(CharsOverFour.count("abcde"), 2);
    // Characters, not bytes.
    assert_eq!(CharsOverFour.count("éééé"), 1);
}
