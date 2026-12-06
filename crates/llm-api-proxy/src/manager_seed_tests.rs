// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The seed script's step rule and wire form. No mock: requests are the
//! shapes Claude Code sends, built here.

use super::*;

fn script() -> SeedScript {
    serde_json::from_value(json!({
        "version": 1,
        "agent": "claude",
        "steps": [
            {"calls": [{"name": "Read", "input": {"file_path": "/w/behaviour.md"}}]},
            {"text": "The journal's last entries.",
             "calls": [{"name": "Read", "input": {"file_path": "/w/journal.org", "offset": 10}},
                       {"name": "Bash", "input": {"command": "cat /w/index.md"}}]}
        ],
        "handoff": {"text": "Seeded."}
    }))
    .expect("a script")
}

fn tools() -> Value {
    json!([{"name": "Read", "input_schema": {}}, {"name": "Bash", "input_schema": {}},
           {"name": "Edit", "input_schema": {}}])
}

fn request(messages: Vec<Value>) -> Value {
    json!({"model": "claude-opus-4-7", "stream": true, "tools": tools(), "messages": messages})
}

fn prompt() -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": "Start."}]})
}

/// The assistant message step `step` was answered with.
fn step_message(step: usize) -> Value {
    json!({"role": "assistant", "content": step_content(&script(), step)})
}

/// The agent's results of step `step`, each ok unless listed in `errors`.
fn results(step: usize, errors: &[usize]) -> Value {
    let calls = script().steps[step].calls.len();
    let blocks: Vec<Value> = (0..calls)
        .map(|call| {
            json!({"type": "tool_result", "tool_use_id": seed_tool_use_id(step, call),
                   "content": format!("bytes of call {call}"), "is_error": errors.contains(&call)})
        })
        .collect();
    json!({"role": "user", "content": blocks})
}

fn handoff() -> Value {
    json!({"role": "assistant", "content": [{"type": "text", "text": "Seeded."}]})
}

const FRESH: SeedState = SeedState {
    handed_off: false,
    failed: false,
};
const HANDED_OFF: SeedState = SeedState {
    handed_off: true,
    failed: false,
};

#[test]
fn the_first_main_turn_gets_step_one_and_a_side_request_the_fixed_reply() {
    assert_eq!(
        decide(&script(), FRESH, &request(vec![prompt()])),
        SeedDecision::Step(0)
    );
    let mut side = request(vec![prompt()]);
    side.as_object_mut().unwrap().remove("tools");
    assert_eq!(decide(&script(), FRESH, &side), SeedDecision::FixedReply);
    side["tools"] = json!([]);
    assert_eq!(decide(&script(), FRESH, &side), SeedDecision::FixedReply);
}

#[test]
fn each_step_follows_the_previous_steps_results_and_retries_repeat() {
    let after_one = request(vec![prompt(), step_message(0), results(0, &[])]);
    assert_eq!(decide(&script(), FRESH, &after_one), SeedDecision::Step(1));
    assert_eq!(
        decide(&script(), FRESH, &after_one),
        SeedDecision::Step(1),
        "a retry"
    );
    let after_two = request(vec![
        prompt(),
        step_message(0),
        results(0, &[]),
        step_message(1),
        results(1, &[]),
    ]);
    assert_eq!(decide(&script(), FRESH, &after_two), SeedDecision::Handoff);
    // A retry of the request the hand-off answered, after it was recorded.
    assert_eq!(
        decide(&script(), HANDED_OFF, &after_two),
        SeedDecision::Handoff
    );
}

#[test]
fn after_the_hand_off_every_turn_gets_the_fixed_reply() {
    let operator = request(vec![
        prompt(),
        step_message(0),
        results(0, &[]),
        step_message(1),
        results(1, &[]),
        handoff(),
        json!({"role": "user", "content": [{"type": "text", "text": "Edit the journal."}]}),
    ]);
    assert_eq!(
        decide(&script(), HANDED_OFF, &operator),
        SeedDecision::FixedReply
    );
    // From the history alone, when the kept state was lost.
    assert_eq!(
        decide(&script(), FRESH, &operator),
        SeedDecision::FixedReply
    );
    // A compacted conversation holds no seed ids: the kept state decides.
    let compacted = request(vec![prompt()]);
    assert_eq!(
        decide(&script(), HANDED_OFF, &compacted),
        SeedDecision::FixedReply
    );
}

#[test]
fn a_tool_error_or_a_missing_result_fails_the_seed_at_that_call() {
    let failed = decide(
        &script(),
        FRESH,
        &request(vec![
            prompt(),
            step_message(0),
            results(0, &[]),
            step_message(1),
            results(1, &[1]),
        ]),
    );
    let SeedDecision::Fail(failure) = failed else {
        panic!("{failed:?}")
    };
    assert_eq!(
        (failure.step, failure.call, failure.tool.as_deref()),
        (1, Some(1), Some("Bash"))
    );
    assert_eq!(failure.reason, SeedFailureReason::ToolError);
    assert_eq!(failure.excerpt.as_deref(), Some("bytes of call 1"));
    assert!(failure_text(&failure).contains("step 2, call 2 (Bash)"));

    let mut partial = results(1, &[]);
    partial["content"].as_array_mut().unwrap().remove(0);
    let missing = decide(
        &script(),
        FRESH,
        &request(vec![
            prompt(),
            step_message(0),
            results(0, &[]),
            step_message(1),
            partial,
        ]),
    );
    assert!(
        matches!(&missing, SeedDecision::Fail(f) if f.reason == SeedFailureReason::MissingResult && f.call == Some(0)),
        "{missing:?}"
    );
}

#[test]
fn an_interrupted_seed_fails_and_a_failed_seed_refuses_everything() {
    let interrupted = request(vec![
        prompt(),
        step_message(0),
        json!({"role": "user", "content": [{"type": "text", "text": "stop"}]}),
    ]);
    assert!(matches!(
        decide(&script(), FRESH, &interrupted),
        SeedDecision::Fail(SeedFailure {
            step: 0,
            reason: SeedFailureReason::Interrupted,
            ..
        })
    ));
    let failed = SeedState {
        handed_off: false,
        failed: true,
    };
    assert_eq!(
        decide(&script(), failed, &request(vec![prompt()])),
        SeedDecision::Refuse
    );
}

#[test]
fn a_step_whose_tool_is_not_offered_fails() {
    let mut no_bash = request(vec![prompt(), step_message(0), results(0, &[])]);
    no_bash["tools"] = json!([{"name": "Read"}]);
    assert!(matches!(
        decide(&script(), FRESH, &no_bash),
        SeedDecision::Fail(SeedFailure {
            step: 1,
            call: Some(1),
            reason: SeedFailureReason::ToolNotOffered,
            ..
        })
    ));
}

/// Under Claude Code's `mid-conversation-tool-changes` and `inline-tools`
/// betas, a tool can be offered or withdrawn mid-conversation by a
/// system-role message, also one trailing the conversation (m4's step-0
/// smoke, 2026-12-04: a step was failed as "not offered" while Claude Code
/// sent Read). The step is played when the change offers the tool, and a
/// failure names what the request did offer.
#[test]
fn tools_offered_mid_conversation_count() {
    let change = |kind: &str, tool: Value| json!({"role": "system", "content": [{"type": kind, "tool": tool}]});
    // The subscription shape: `tools` without Read; Bash added by definition
    // mid-conversation; a trailing system message that adds Read by
    // reference, then adds and withdraws Edit.
    let mut added = request(vec![
        prompt(),
        change(
            "tool_addition",
            json!({"type": "tool_definition", "definition": {"name": "Bash", "input_schema": {}}}),
        ),
        step_message(0),
        results(0, &[]),
        json!({"role": "system", "content": [
            {"type": "tool_addition", "tool": {"type": "tool_reference", "name": "Read"}},
            {"type": "tool_addition", "tool": {"type": "tool_reference", "name": "Edit"}},
            {"type": "tool_removal", "tool": {"type": "tool_reference", "name": "Edit"}}
        ]}),
    ]);
    added["tools"] = json!([{"name": "DeferredToolPlaceholder", "defer_loading": true}]);
    assert_eq!(decide(&script(), FRESH, &added), SeedDecision::Step(1));

    // Bash withdrawn: step 1 fails at its Bash call, naming what was offered.
    let mut withdrawn = request(vec![
        prompt(),
        step_message(0),
        results(0, &[]),
        change(
            "tool_removal",
            json!({"type": "tool_reference", "tool_name": "Bash"}),
        ),
    ]);
    withdrawn["tools"] = tools();
    match decide(&script(), FRESH, &withdrawn) {
        SeedDecision::Fail(SeedFailure {
            step: 1,
            call: Some(1),
            reason: SeedFailureReason::ToolNotOffered,
            excerpt: Some(excerpt),
            ..
        }) => assert_eq!(excerpt, "The request offered: Read, Edit."),
        other => panic!("expected the Bash call to fail, got {other:?}"),
    }
}

/// The seeded start's first main-loop turn under a subscription login (m4's
/// step 0 in local mode, 2026-12-05): the request carries no `tools` of its
/// own, or an empty array, and offers every tool by a `tool_addition` in a
/// system-role message. It is the main loop, so it gets step 1, not the fixed
/// reply a side request gets.
#[test]
fn a_first_turn_offering_its_tools_only_inline_gets_step_one() {
    let mut inline = request(vec![
        prompt(),
        json!({"role": "system", "content": [
            {"type": "tool_addition", "tool": {"type": "tool_definition",
                "definition": {"name": "Read", "input_schema": {}}}},
            {"type": "tool_addition", "tool": {"type": "tool_definition",
                "definition": {"name": "Bash", "input_schema": {}}}}
        ]}),
    ]);
    inline.as_object_mut().expect("an object").remove("tools");
    assert_eq!(decide(&script(), FRESH, &inline), SeedDecision::Step(0));
    inline["tools"] = json!([]);
    assert_eq!(decide(&script(), FRESH, &inline), SeedDecision::Step(0));
}

#[test]
fn a_streamed_step_assembles_to_the_json_turn_and_is_stable() {
    let payload = request(vec![prompt()]);
    let first = synthesize_turn(&payload, step_content(&script(), 1), "tool_use");
    let again = synthesize_turn(&payload, step_content(&script(), 1), "tool_use");
    assert!(first.streaming);
    assert_eq!(
        first.message["content"], again.message["content"],
        "same content every time"
    );
    assert_eq!(first.message["stop_reason"], "tool_use");
    let ids: Vec<&str> = first.message["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|block| block["id"].as_str())
        .collect();
    assert_eq!(ids, ["toolu_ahseed_1_0", "toolu_ahseed_1_1"]);
    // Reassemble the stream as a client does.
    let text = String::from_utf8(first.body.clone()).unwrap();
    let mut blocks: Vec<Value> = Vec::new();
    let mut partial: Vec<String> = Vec::new();
    for data in text.lines().filter_map(|line| line.strip_prefix("data: ")) {
        let event: Value = serde_json::from_str(data).unwrap();
        match event["type"].as_str().unwrap() {
            "content_block_start" => {
                blocks.push(event["content_block"].clone());
                partial.push(String::new());
            }
            "content_block_delta" => {
                let index = event["index"].as_u64().unwrap() as usize;
                match event["delta"]["type"].as_str().unwrap() {
                    "input_json_delta" => {
                        partial[index].push_str(event["delta"]["partial_json"].as_str().unwrap())
                    }
                    _ => blocks[index]["text"] = event["delta"]["text"].clone(),
                }
            }
            _ => {}
        }
    }
    for (block, json) in blocks.iter_mut().zip(&partial) {
        if block["type"] == "tool_use" {
            block["input"] = serde_json::from_str(json).unwrap();
        }
    }
    assert_eq!(Value::Array(blocks), first.message["content"]);
    let unstreamed = {
        let mut payload = payload.clone();
        payload["stream"] = json!(false);
        synthesize_turn(&payload, step_content(&script(), 1), "tool_use")
    };
    let body: Value = serde_json::from_slice(&unstreamed.body).unwrap();
    assert_eq!(body["content"], first.message["content"]);
    assert!(body["id"].as_str().unwrap().starts_with("msg_agentharbor_seed_"));
}

#[test]
fn the_kept_state_round_trips_and_an_unreadable_one_counts_as_failed() {
    let dir = tempfile::tempdir().unwrap();
    let id = "6f9a1c2e-1111-4222-8333-944455556666";
    assert_eq!(read_state(dir.path(), id), SeedState::default());
    write_state(dir.path(), id, HANDED_OFF).unwrap();
    assert_eq!(read_state(dir.path(), id), HANDED_OFF);
    std::fs::write(state_path(dir.path(), id), b"{").unwrap();
    assert!(read_state(dir.path(), id).failed);
}

#[test]
fn ledger_records_name_the_step_and_bound_the_error() {
    let record = ledger_record(&script(), "c", &SeedDecision::Step(1));
    assert_eq!(record["kind"], "manager_seed_turn");
    assert_eq!(record["step"], 2);
    assert_eq!(record["tools"], json!(["Read", "Bash"]));
    let long = "x".repeat(4 * MAX_ERROR_EXCERPT_BYTES);
    let failure = SeedFailure {
        step: 0,
        call: Some(0),
        tool: Some("Read".into()),
        reason: SeedFailureReason::ToolError,
        excerpt: Some(excerpt(Some(&json!(long)))),
    };
    let record = ledger_record(&script(), "c", &SeedDecision::Fail(failure));
    assert_eq!(record["kind"], "manager_seed_failed");
    assert_eq!(record["reason"], "tool_error");
    assert!(record["error"].as_str().unwrap().len() <= MAX_ERROR_EXCERPT_BYTES + 3);
}

#[test]
fn seed_ids_parse_strictly() {
    for (step, call) in [(0, 0), (1, 0), (12, 3)] {
        assert_eq!(
            parse_seed_tool_use_id(&seed_tool_use_id(step, call)),
            Some((step, call))
        );
    }
    for other in [
        "toolu_01ABC",
        "toolu_agentharbor_monitor_1",
        "toolu_ahseed_01_0",
        "toolu_ahseed_1",
        "toolu_ahseed_1_0x",
        "toolu_ahseed_+1_0",
        "toolu_ahseed__0",
        "toolu_ahseed_99999_0",
    ] {
        assert_eq!(parse_seed_tool_use_id(other), None, "{other}");
    }
}

#[test]
fn a_script_without_steps_hands_off_at_once() {
    let mut empty = script();
    empty.steps.clear();
    assert_eq!(
        decide(&empty, FRESH, &request(vec![prompt()])),
        SeedDecision::Handoff
    );
    assert_eq!(
        decide(&empty, HANDED_OFF, &request(vec![prompt()])),
        SeedDecision::FixedReply
    );
}

/// FM20 follow-up 4 (approved 2026-12-05): S's first main-loop request is
/// known by its start prompt, so one that offers no tools fails the seed
/// visibly instead of getting the fixed reply. Found by the m4 smoke of
/// 2026-12-05, where a build that read only the top-level `tools` saw the
/// first turn as a side request and S ended without a hand-off.
#[test]
fn a_tool_less_request_carrying_the_start_prompt_fails_the_seed() {
    use ah_domain_types::manager_seed::SEED_START_PROMPT;
    let first_turn = |content: Value| {
        let mut payload = request(vec![json!({"role": "user", "content": content})]);
        payload.as_object_mut().unwrap().remove("tools");
        payload
    };
    let not_offered = |decision: SeedDecision| match decision {
        SeedDecision::Fail(SeedFailure {
            step: 0,
            call: Some(0),
            tool: Some(tool),
            reason: SeedFailureReason::ToolNotOffered,
            excerpt: Some(excerpt),
        }) => tool == "Read" && excerpt.starts_with("The request offered no tools."),
        _ => false,
    };
    // The prompt as its own text block after Claude Code's reminders, with
    // `tools` absent or empty, or as a string content.
    let blocks = json!([
        {"type": "text", "text": "<system-reminder>\nToday's date is 2026-12-05.\n</system-reminder>"},
        {"type": "text", "text": SEED_START_PROMPT}
    ]);
    let mut payload = first_turn(blocks.clone());
    assert!(not_offered(decide(&script(), FRESH, &payload)));
    payload["tools"] = json!([]);
    assert!(not_offered(decide(&script(), FRESH, &payload)));
    assert!(not_offered(decide(
        &script(),
        FRESH,
        &first_turn(json!(SEED_START_PROMPT))
    )));
    // A script with no steps needs no tool: the hand-off.
    let mut empty = script();
    empty.steps.clear();
    assert_eq!(
        decide(&empty, FRESH, &first_turn(blocks)),
        SeedDecision::Handoff
    );
    // Side requests that quote the prompt stay side requests: Claude Code
    // 2.1.322's title request wraps it (crates/ah-llm-cost/tests/fixtures/
    // side-calls/claude-code/2.1.322/title.json), and a quota probe.
    let title = format!(
        "<session>\n{SEED_START_PROMPT}\n</session>\n\nWrite the title in the predominant \
         language of the session."
    );
    let mut side = first_turn(json!([{"type": "text", "text": title}]));
    side["tools"] = json!([]);
    assert_eq!(decide(&script(), FRESH, &side), SeedDecision::FixedReply);
    assert_eq!(
        decide(&script(), FRESH, &first_turn(json!("quota"))),
        SeedDecision::FixedReply
    );
}

/// A request that offers no tools the stage reads fails with its structure in
/// the excerpt: keys, how `tools` is set, roles and block types (a tool
/// change's tool type and keys), never text, so a form of offering tools the
/// stage does not read shows in the ledger record.
#[test]
fn a_tool_not_offered_failure_shows_the_request_structure() {
    let secret = "the operator's private journal line";
    let payload = json!({
        "model": "claude-opus-4-7",
        "system": [{"type": "text", "text": secret}],
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": secret}, {"type": "text", "text": secret}]},
            step_message(0),
            results(0, &[]),
            {"role": "system", "content": [
                {"type": "tool_declaration", "tools": [{"name": "Read"}]},
                {"type": "tool_addition", "tool": {"type": "tool_spec", "spec": {"name": "Bash"}}}]}
        ]
    });
    let SeedDecision::Fail(failure) = decide(&script(), FRESH, &payload) else {
        panic!("step 2 offers none of its tools");
    };
    assert_eq!(failure.reason, SeedFailureReason::ToolNotOffered);
    let excerpt = failure.excerpt.expect("an excerpt");
    assert!(
        excerpt.starts_with("The request offered no tools. Request keys: "),
        "{excerpt}"
    );
    for part in [
        "tools: absent",
        "system: array",
        "user[text×2]",
        "assistant[",
        "user[tool_result]",
        "system[tool_declaration{",
        "tool_addition(tool tool_spec{",
    ] {
        assert!(excerpt.contains(part), "{part} in {excerpt}");
    }
    assert!(!excerpt.contains(secret), "no text: {excerpt}");
    assert!(excerpt.len() <= MAX_ERROR_EXCERPT_BYTES + "…".len());
}
