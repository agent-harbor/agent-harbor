// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two format additions M20 carries, at the level of the format itself:
//! per-turn token usage as a DIRECTIVE, and a role that matches a dynamic
//! sibling SET rather than one literal sibling.
//!
//! The proxy-side halves — that the mocked provider emits exactly the scripted
//! usage, and that each matched sibling gets its own playback cursor — are in
//! `llm-api-proxy`'s own tests. What is asserted here is the vocabulary those
//! rest on, because a scenario file is the thing a test author writes.

use ah_scenario_format::{
    PromptMatch, ResponseElement, Scenario, TimelineEvent, TokenUsage, role_base_name,
    role_instance_captures, role_instance_name,
};
use std::collections::BTreeMap;

fn parse(yaml: &str) -> Scenario {
    serde_yaml::from_str(yaml).expect("scenario parses")
}

/// `usage:` is a turn element, beside `think` and `assistant`.
#[test]
fn a_turn_can_declare_what_it_cost() {
    let scenario = parse(
        r#"
name: budgeted
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'done'
      - usage:
          inputTokens: 40000
          outputTokens: 900
"#,
    );
    let TimelineEvent::LlmResponse { llm_response, .. } = &scenario.timeline[0].event else {
        panic!("expected an llmResponse event");
    };
    let usage = llm_response
        .iter()
        .find_map(|element| match element {
            ResponseElement::Usage { usage } => Some(*usage),
            _ => None,
        })
        .expect("the turn declares its usage");
    assert_eq!(usage.input_tokens, Some(40000));
    assert_eq!(usage.output_tokens, Some(900));
    // An unstated total is the two halves added, not a default that would
    // contradict them.
    assert_eq!(usage.resolved((100, 50)), (40000, 900, 40900));
}

/// A `usage` element must not be mistaken for any other turn element, and no
/// other element must be mistaken for it.
#[test]
fn a_usage_element_does_not_collide_with_the_other_turn_elements() {
    let scenario = parse(
        r#"
name: mixed
timeline:
  - llmResponse:
      - think:
          - relativeTime: 0
            content: 'thinking'
      - assistant:
          - relativeTime: 1
            content: 'said'
      - usage:
          totalTokens: 7
"#,
    );
    let TimelineEvent::LlmResponse { llm_response, .. } = &scenario.timeline[0].event else {
        panic!("expected an llmResponse event");
    };
    assert!(matches!(llm_response[0], ResponseElement::Think { .. }));
    assert!(matches!(llm_response[1], ResponseElement::Assistant { .. }));
    let ResponseElement::Usage { usage } = llm_response[2] else {
        panic!("the third element must be the usage directive");
    };
    // An explicit total is honoured even when it disagrees with the defaults —
    // a provider that reports a total including cache reads is a real shape.
    assert_eq!(usage.resolved((100, 50)), (100, 50, 7));
}

/// The defaults are only reached for the fields a scenario left out.
#[test]
fn an_omitted_field_falls_back_and_a_stated_one_does_not() {
    let usage = TokenUsage {
        input_tokens: Some(12),
        output_tokens: None,
        total_tokens: None,
        ..TokenUsage::default()
    };
    assert_eq!(usage.resolved((100, 50)), (12, 50, 62));
    assert_eq!(
        usage.cache(),
        None,
        "no cache field stated means no cache usage"
    );
}

/// A `promptContains` with no placeholder still means exactly `contains`.
#[test]
fn a_plain_literal_keeps_behaving_as_a_substring_test() {
    let matcher = PromptMatch::One("You are a visual design reviewer".to_string());
    assert!(matcher.all_present_in("…\nYou are a visual design reviewer. Critique round 1"));
    assert!(!matcher.all_present_in("You are an implementation agent"));
    assert!(!matcher.is_pattern());
    assert_eq!(
        matcher.captures_in("You are a visual design reviewer"),
        Some(BTreeMap::new()),
        "a literal match captures nothing rather than failing"
    );
}

/// One role definition tells N structurally identical siblings apart.
///
/// This is the whole point: `pipeline` over N milestones produces N nodes
/// differing only by an interpolated id, and a scenario that enumerated them
/// would hardcode the fan-out width — so it could no longer assert that the
/// width came from the INPUT.
#[test]
fn one_pattern_tells_a_dynamic_sibling_set_apart() {
    let matcher = PromptMatch::All(vec![
        "exploring concurrent, deliberately different".to_string(),
        "## Your assigned direction: ${match:style}".to_string(),
    ]);
    assert!(matcher.is_pattern());

    let for_style = |style: &str| {
        matcher
            .captures_in(&format!(
                "You are one of several agents exploring concurrent, deliberately different \
                 directions.\n\n## Your assigned direction: {style}\n\nCommit fully."
            ))
            .expect("the sibling prompt matches the pattern")
    };
    for style in ["Minimalist", "Brutalist", "Editorial"] {
        assert_eq!(
            for_style(style).get("style").map(String::as_str),
            Some(style)
        );
    }

    // A prompt that carries the shared marker but not the pattern is NOT this
    // role — an unbounded capture would have swallowed the rest of the prompt
    // and made every sibling look like the same one.
    assert!(
        matcher
            .captures_in("exploring concurrent, deliberately different directions.")
            .is_none()
    );
}

/// A capture is a bare token, and it stops where the token stops.
#[test]
fn a_capture_is_one_token_and_a_trailing_literal_still_anchors_it() {
    let matcher = PromptMatch::One("Refine the \"${match:style}\" logo concept".to_string());
    let captures = matcher
        .captures_in("Refine the \"Brutalist\" logo concept in `previews/brutalist/`")
        .expect("matches");
    assert_eq!(captures["style"], "Brutalist");

    // The same name in two literals must agree, so two half-matching prompts
    // cannot select one instance between them.
    let paired = PromptMatch::All(vec![
        "milestone ${match:id} implementation".to_string(),
        "review of ${match:id}".to_string(),
    ]);
    assert!(
        paired
            .captures_in("milestone M2 implementation … review of M2")
            .is_some_and(|c| c["id"] == "M2")
    );
    assert!(paired.captures_in("milestone M2 implementation … review of M3").is_none());
}

/// Instance names round-trip, and everything that resolves a role reads the
/// declared name back out of one.
#[test]
fn a_role_instance_names_its_captures_and_resolves_back_to_its_declaration() {
    let captures = BTreeMap::from([
        ("style".to_string(), "Minimalist".to_string()),
        ("round".to_string(), "2".to_string()),
    ]);
    let instance = role_instance_name("review", &captures);
    assert_eq!(instance, "review#round=2;style=Minimalist");
    assert_eq!(role_base_name(&instance), "review");
    assert_eq!(role_instance_captures(&instance), captures);

    // No captures means no new name at all, so a scenario that uses no patterns
    // sees exactly the role names it wrote.
    assert_eq!(role_instance_name("review", &BTreeMap::new()), "review");
    assert_eq!(role_base_name("review"), "review");
    assert!(role_instance_captures("review").is_empty());
}

/// A role says how it is recognised, or it is not a role.
#[test]
fn a_role_declares_how_requests_reach_it() {
    let with_content: ah_scenario_format::RoleConfig =
        serde_yaml::from_str("promptContains: 'a marker'").expect("parses");
    assert!(with_content.declares_routing_predicate());

    let excluding: ah_scenario_format::RoleConfig =
        serde_yaml::from_str("promptExcludes: 'a marker'").expect("parses");
    assert!(excluding.declares_routing_predicate());

    let by_key: ah_scenario_format::RoleConfig =
        serde_yaml::from_str("matchApiKey: true").expect("parses");
    assert!(by_key.declares_routing_predicate());

    let silent: ah_scenario_format::RoleConfig =
        serde_yaml::from_str("llmApiStyle: openai").expect("parses");
    assert!(
        !silent.declares_routing_predicate(),
        "a role that says nothing about how it is matched must be refusable"
    );
}

/// EP14: a turn can script its prompt-cache reads and writes by lifetime tier,
/// and an unstated write total is the sum of its tiers.
#[test]
fn a_turn_can_declare_its_cache_reads_and_writes() {
    let scenario = parse(
        r#"
name: cached
timeline:
  - llmResponse:
      - assistant:
          - relativeTime: 0
            content: 'done'
      - usage:
          inputTokens: 40
          outputTokens: 9
          cacheReadTokens: 7000
          cacheWrite5mTokens: 300
          cacheWrite1hTokens: 200
"#,
    );
    let TimelineEvent::LlmResponse { llm_response, .. } = &scenario.timeline[0].event else {
        panic!("expected an llmResponse event");
    };
    let ResponseElement::Usage { usage } = llm_response[1] else {
        panic!("the second element must be the usage directive");
    };
    let cache = usage.cache().expect("cache fields were stated");
    assert_eq!(cache.read, 7000);
    assert_eq!(cache.write, 500);
    assert_eq!((cache.write_5m, cache.write_1h), (300, 200));
    assert!(cache.tiered);
    // The uncached input and the output are unchanged by the cache fields.
    assert_eq!(usage.resolved((100, 50)), (40, 9, 49));
}
