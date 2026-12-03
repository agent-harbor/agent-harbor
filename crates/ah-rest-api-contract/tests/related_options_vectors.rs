// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The related-options rules against the shared test vectors
//! (`tests/fixtures/related_options_vectors.json`), which the WebUI's mirror of
//! the same rules runs too (`webui/shared/src/viewmodel/related-options.test.ts`).
//! No mocks: the vectors are plain data and the rules are pure functions.

use std::collections::HashSet;

use ah_rest_api_contract::related_options::{
    ChoiceIndex, FeedbackQuestion, RelatedOptions, choice_reference,
};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("fixtures/related_options_vectors.json"))
        .expect("the vectors are JSON")
}

fn choice_of(questions: &[FeedbackQuestion], reference: &str) -> ChoiceIndex {
    for (q, question) in questions.iter().enumerate() {
        for (o, option) in question.options.iter().enumerate() {
            if choice_reference(&question.header, &option.label) == reference {
                return (q, o);
            }
        }
    }
    panic!("the vector names an unknown choice: {reference}");
}

#[test]
fn every_vector_resolves_answers_and_reports_availability_as_recorded() {
    let vectors = vectors();
    let requests = vectors["requests"].as_array().expect("requests");
    assert!(requests.len() >= 5, "the vectors cover the rules");
    for vector in requests {
        let name = vector["name"].as_str().unwrap_or_default();
        let questions: Vec<FeedbackQuestion> =
            serde_json::from_value(vector["questions"].clone()).expect("questions parse");
        let resolved = RelatedOptions::resolve(&questions);
        if let Some(expected) = vector["resolveError"].as_str() {
            assert_eq!(resolved.err().as_deref(), Some(expected), "{name}");
            continue;
        }
        let related = resolved.unwrap_or_else(|error| panic!("{name}: {error}"));

        for case in vector["availability"].as_array().into_iter().flatten() {
            let chosen: HashSet<ChoiceIndex> = case["chosen"]
                .as_array()
                .unwrap()
                .iter()
                .map(|reference| choice_of(&questions, reference.as_str().unwrap()))
                .collect();
            let mut available = Vec::new();
            for (q, question) in questions.iter().enumerate() {
                for (o, option) in question.options.iter().enumerate() {
                    if related.is_available((q, o), &chosen) {
                        available.push(choice_reference(&question.header, &option.label));
                    }
                }
            }
            let expected: Vec<String> = case["available"]
                .as_array()
                .unwrap()
                .iter()
                .map(|reference| reference.as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                available, expected,
                "{name}: availability beside {}",
                case["chosen"]
            );
        }

        for case in vector["responses"].as_array().into_iter().flatten() {
            let response = serde_json::json!({ "answers": case["answers"] });
            let outcome = related.check_answers(&response);
            match case["error"].as_str() {
                Some(expected) => assert_eq!(
                    outcome.err().as_deref(),
                    Some(expected),
                    "{name}: {}",
                    case["answers"]
                ),
                None => {
                    outcome.unwrap_or_else(|error| panic!("{name}: {}: {error}", case["answers"]));
                }
            }
        }
    }
}

#[test]
fn a_response_without_answers_is_refused() {
    let questions: Vec<FeedbackQuestion> = serde_json::from_value(serde_json::json!([
        { "header": "A", "question": "?", "options": [{ "label": "x" }] }
    ]))
    .unwrap();
    let related = RelatedOptions::resolve(&questions).unwrap();
    assert_eq!(
        related
            .check_answers(&serde_json::json!({ "selectedOptions": ["x"] }))
            .err()
            .as_deref(),
        Some("A related-options response must include response.answers")
    );
}

#[test]
fn the_widest_search_stays_fast() {
    // Four single-select questions of 26 options, each option of the last
    // three requiring one of the previous question: the search must still
    // settle every option without walking all 27^4 answers one by one.
    let mut questions = Vec::new();
    for q in 0..4 {
        let header = format!("Q{q}");
        let options: Vec<Value> = (0..26)
            .map(|o| {
                let label = format!("o{o}");
                if q == 0 {
                    serde_json::json!({ "label": label })
                } else {
                    serde_json::json!({ "label": label, "requires": format!("Q{}: o{o}", q - 1) })
                }
            })
            .collect();
        questions
            .push(serde_json::json!({ "header": header, "question": "?", "options": options }));
    }
    let questions: Vec<FeedbackQuestion> = serde_json::from_value(Value::Array(questions)).unwrap();
    let started = std::time::Instant::now();
    RelatedOptions::resolve(&questions).expect("every option is possible");
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}
