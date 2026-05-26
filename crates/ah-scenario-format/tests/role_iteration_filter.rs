// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_scenario_format::{ContentBlock, ResponseElement, Scenario, TimelineEvent};

fn live_texts_for_role(scenario_yaml: &str, role: &str) -> Vec<String> {
    let scenario: Scenario = serde_yaml::from_str(scenario_yaml).expect("scenario should parse");
    let timeline = scenario.partition_by_session_start_for_role(Some(role));
    timeline
        .historical
        .iter()
        .chain(timeline.live.iter())
        .filter_map(|event| match event {
            TimelineEvent::LlmResponse { llm_response, .. } => {
                llm_response.iter().find_map(|element| match element {
                    ResponseElement::Assistant { assistant } => {
                        assistant.first().and_then(|step| {
                            if let ContentBlock::Text(text) = &step.content {
                                Some(text.clone())
                            } else {
                                None
                            }
                        })
                    }
                    _ => None,
                })
            }
            _ => None,
        })
        .collect()
}

#[test]
fn iteration_role_filter_prefers_exact_iteration_events() {
    let texts = live_texts_for_role(
        r#"
name: role-filter
timeline:
  - role: implementation_m0
    llmResponse:
      - assistant:
          - relativeTime: 1
            content: base response
  - role: implementation_m0_iter0
    llmResponse:
      - assistant:
          - relativeTime: 1
            content: first iteration response
  - role: implementation_m0_iter1
    llmResponse:
      - assistant:
          - relativeTime: 1
            content: second iteration response
"#,
        "implementation_m0_iter0",
    );

    assert_eq!(texts, vec!["first iteration response"]);
}

#[test]
fn iteration_role_filter_falls_back_to_base_role_for_legacy_scenarios() {
    let texts = live_texts_for_role(
        r#"
name: role-filter
timeline:
  - role: implementation_m0
    llmResponse:
      - assistant:
          - relativeTime: 1
            content: base response
  - role: implementation_m1
    llmResponse:
      - assistant:
          - relativeTime: 1
            content: other milestone response
"#,
        "implementation_m0_iter0",
    );

    assert_eq!(texts, vec!["base response"]);
}
