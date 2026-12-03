// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Related options: an `options` feedback request that asks up to four
//! questions together, whose options may require choices in other questions
//! (`specs/Agent-Feedback.md` § "Related options").
//!
//! The surface an agent writes is the one its own question tool writes (a
//! `header`, the `question` text, `multiSelect` and options with a `label` and
//! a `description`) plus one field: `requires` on an option, naming the choices
//! it needs as `"<header>: <label>"`, or a list of them when any one will do.
//!
//! This module is the one place the rules behind that surface are decided, so
//! the server's two checks cannot drift apart:
//!
//! - [`RelatedOptions::resolve`] reads a request's questions, resolves every
//!   `requires` reference and refuses a request in which some option can never
//!   be chosen, naming it (the check at create).
//! - [`RelatedOptions::check_answers`] refuses a response that breaks a
//!   requirement, naming the requirement (the check at respond).
//! - [`RelatedOptions::is_available`] says whether an option can be chosen next
//!   to a set of choices, which every surface that draws the questions needs.
//!
//! The WebUI decides the same rules on the client so the form reacts without a
//! round trip (`webui/shared/src/viewmodel/related-options.ts`); both
//! implementations run the same test vectors
//! (`tests/fixtures/related_options_vectors.json`), and every error message
//! below is spelled identically in both.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// The most questions one request asks together (the bound the terminal
/// agents' question tools use: Claude Code's `AskUserQuestion` asks 1–4).
pub const MAX_RELATED_QUESTIONS: usize = 4;

/// The most options one question offers: the CLI, the TUI, chat channels and
/// voice letter the options of a question (`a`–`z`), so a question cannot offer
/// more options than there are letters.
pub const MAX_OPTIONS_PER_QUESTION: usize = 26;

/// One question of a related-options request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FeedbackQuestion {
    /// A short name for the question, unique in the request; `requires`
    /// references and the response's `answers` name the question by it.
    pub header: String,
    /// The question text.
    pub question: String,
    /// Whether more than one option may be chosen.
    #[serde(rename = "multiSelect", default, skip_serializing_if = "is_false")]
    pub multi_select: bool,
    /// The options offered, in the order they are shown.
    pub options: Vec<FeedbackQuestionOption>,
}

/// One option of a [`FeedbackQuestion`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct FeedbackQuestionOption {
    /// The option's label, unique within its question.
    pub label: String,
    /// What choosing it implies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The choices this option needs: one `"<header>: <label>"`, or a list of
    /// them of which any one will do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<FeedbackRequires>,
}

/// The `requires` of an option: one reference, or a list of which any one will do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(untagged)]
pub enum FeedbackRequires {
    /// A single required choice, `"<header>: <label>"`.
    One(String),
    /// Several choices, any one of which satisfies the requirement.
    AnyOf(Vec<String>),
}

impl FeedbackRequires {
    /// The references, in the order the agent wrote them.
    #[must_use]
    pub fn references(&self) -> &[String] {
        match self {
            Self::One(reference) => std::slice::from_ref(reference),
            Self::AnyOf(references) => references,
        }
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde's skip_serializing_if passes a reference
fn is_false(value: &bool) -> bool {
    !*value
}

/// How a choice is written: `"<header>: <label>"`.
#[must_use]
pub fn choice_reference(header: &str, label: &str) -> String {
    format!("{header}: {label}")
}

/// The answers of a response: the chosen labels per header
/// (`{ "answers": { "<header>": ["<label>", ...] } }`).
pub type FeedbackAnswers = BTreeMap<String, Vec<String>>;

/// A choice: the index of a question and of one of its options.
pub type ChoiceIndex = (usize, usize);

/// The questions of a request with every `requires` resolved to the choices
/// it names.
#[derive(Debug, Clone)]
pub struct RelatedOptions<'a> {
    questions: &'a [FeedbackQuestion],
    /// `requirements[q][o]`: the choices any one of which option `o` of
    /// question `q` needs; empty when it needs none.
    requirements: Vec<Vec<Vec<ChoiceIndex>>>,
}

impl<'a> RelatedOptions<'a> {
    /// Read a request's questions: check their shape, resolve every
    /// `requires`, and refuse a request in which some option can never be
    /// chosen, naming that option.
    pub fn resolve(questions: &'a [FeedbackQuestion]) -> Result<Self, String> {
        if questions.is_empty() {
            return Err("A related-options request asks at least one question".to_string());
        }
        if questions.len() > MAX_RELATED_QUESTIONS {
            return Err(format!(
                "A related-options request asks at most {MAX_RELATED_QUESTIONS} questions"
            ));
        }
        let mut headers = HashSet::new();
        for question in questions {
            if question.header.trim().is_empty() {
                return Err("Every question needs a header".to_string());
            }
            if !headers.insert(question.header.as_str()) {
                return Err(format!("Duplicate question header: {}", question.header));
            }
            if question.question.trim().is_empty() {
                return Err(format!("Question {} has no text", question.header));
            }
            if question.options.is_empty() {
                return Err(format!("Question {} offers no options", question.header));
            }
            if question.options.len() > MAX_OPTIONS_PER_QUESTION {
                return Err(format!(
                    "Question {} offers more than {MAX_OPTIONS_PER_QUESTION} options",
                    question.header
                ));
            }
            let mut labels = HashSet::new();
            for option in &question.options {
                if option.label.trim().is_empty() {
                    return Err(format!(
                        "An option of question {} has no label",
                        question.header
                    ));
                }
                if !labels.insert(option.label.as_str()) {
                    return Err(format!(
                        "Duplicate option in question {}: {}",
                        question.header, option.label
                    ));
                }
            }
        }

        // Every reference names a choice by its exact `"<header>: <label>"`
        // spelling. Matching the whole string against the choices that exist
        // (rather than splitting at the first ": ") keeps a header or label
        // that itself contains ": " addressable.
        let by_reference: HashMap<String, ChoiceIndex> = questions
            .iter()
            .enumerate()
            .flat_map(|(q, question)| {
                question.options.iter().enumerate().map(move |(o, option)| {
                    (choice_reference(&question.header, &option.label), (q, o))
                })
            })
            .collect();
        let mut requirements = Vec::with_capacity(questions.len());
        for question in questions {
            let mut per_option = Vec::with_capacity(question.options.len());
            for option in &question.options {
                let mut needs = Vec::new();
                if let Some(requires) = &option.requires {
                    if requires.references().is_empty() {
                        return Err(format!(
                            "Option {} has an empty requires",
                            choice_reference(&question.header, &option.label)
                        ));
                    }
                    for reference in requires.references() {
                        let Some(&choice) = by_reference.get(reference) else {
                            return Err(format!(
                                "Option {} requires {reference}, which is not an option of this \
                                 request",
                                choice_reference(&question.header, &option.label)
                            ));
                        };
                        needs.push(choice);
                    }
                }
                per_option.push(needs);
            }
            requirements.push(per_option);
        }

        let related = Self {
            questions,
            requirements,
        };
        let possible = related.possible_choices();
        for (q, question) in questions.iter().enumerate() {
            for (o, option) in question.options.iter().enumerate() {
                if !possible.contains(&(q, o)) {
                    return Err(format!(
                        "Option {} can never be chosen: no answer meets its requirement ({})",
                        choice_reference(&question.header, &option.label),
                        option
                            .requires
                            .as_ref()
                            .map(|requires| requires.references().join(" or "))
                            .unwrap_or_default()
                    ));
                }
            }
        }
        Ok(related)
    }

    /// The questions this was resolved from.
    #[must_use]
    pub fn questions(&self) -> &'a [FeedbackQuestion] {
        self.questions
    }

    /// The choices any one of which `choice` needs (empty: it needs none).
    #[must_use]
    pub fn requirement(&self, choice: ChoiceIndex) -> &[ChoiceIndex] {
        &self.requirements[choice.0][choice.1]
    }

    /// Whether `choice` can be chosen beside `chosen`: its requirement is met
    /// by a choice in `chosen`. (Whether choosing it replaces the other answer
    /// of a single-select question is the surface's business.)
    #[must_use]
    pub fn is_available(&self, choice: ChoiceIndex, chosen: &HashSet<ChoiceIndex>) -> bool {
        let needs = self.requirement(choice);
        needs.is_empty() || needs.iter().any(|need| chosen.contains(need))
    }

    /// Every choice that some valid answer contains.
    ///
    /// A valid answer chooses at most one option of a single-select question,
    /// any options of a multi-select one, and only options whose requirement it
    /// meets. For each option not yet known to be possible, a depth-first
    /// search grows an answer from that option alone: while some choice in it
    /// has an unmet requirement, it tries each choice that would meet it and
    /// does not contradict a single-select answer already made. The search is
    /// complete (every valid answer containing the option is reachable by
    /// always adding a requirement that answer contains), and every valid
    /// answer it finds marks all its choices possible. Choices are bits of a
    /// `u128`, which [`MAX_RELATED_QUESTIONS`] × [`MAX_OPTIONS_PER_QUESTION`]
    /// (104) fits.
    fn possible_choices(&self) -> HashSet<ChoiceIndex> {
        let choices: Vec<ChoiceIndex> = self
            .questions
            .iter()
            .enumerate()
            .flat_map(|(q, question)| (0..question.options.len()).map(move |o| (q, o)))
            .collect();
        let bit_of: HashMap<ChoiceIndex, u32> =
            choices.iter().enumerate().map(|(i, &choice)| (choice, i as u32)).collect();
        let needs: Vec<u128> = choices
            .iter()
            .map(|&choice| {
                self.requirement(choice)
                    .iter()
                    .fold(0u128, |mask, need| mask | 1u128 << bit_of[need])
            })
            .collect();
        // The other options of a choice's single-select question: choosing
        // any of them beside it is a contradiction. Zero for a multi-select one.
        let rivals: Vec<u128> = choices
            .iter()
            .enumerate()
            .map(|(i, &(q, _))| {
                if self.questions[q].multi_select {
                    return 0;
                }
                choices
                    .iter()
                    .enumerate()
                    .filter(|&(j, &(other, _))| other == q && j != i)
                    .fold(0u128, |mask, (j, _)| mask | 1u128 << j)
            })
            .collect();

        fn grow(
            answer: u128,
            needs: &[u128],
            rivals: &[u128],
            seen: &mut HashSet<u128>,
        ) -> Option<u128> {
            if !seen.insert(answer) {
                return None;
            }
            let unmet = (0..needs.len())
                .find(|&i| answer & (1u128 << i) != 0 && needs[i] != 0 && needs[i] & answer == 0);
            let Some(unmet) = unmet else {
                return Some(answer);
            };
            (0..needs.len())
                .filter(|&n| needs[unmet] & (1u128 << n) != 0 && rivals[n] & answer == 0)
                .find_map(|n| grow(answer | 1u128 << n, needs, rivals, seen))
        }

        let mut possible: u128 = 0;
        let mut seen = HashSet::new();
        for target in 0..choices.len() {
            if possible & (1u128 << target) != 0 {
                continue;
            }
            if let Some(answer) = grow(1u128 << target, &needs, &rivals, &mut seen) {
                possible |= answer;
            }
        }
        (0..choices.len())
            .filter(|&i| possible & (1u128 << i) != 0)
            .map(|i| choices[i])
            .collect()
    }

    /// Check a response payload `{ "answers": { "<header>": ["<label>", ...] } }`
    /// against the questions: it names only their headers and labels, answers
    /// a single-select question at most once, chooses something, and meets the
    /// requirement of every choice — a broken one is refused naming the
    /// requirement.
    pub fn check_answers(&self, response: &serde_json::Value) -> Result<FeedbackAnswers, String> {
        let Some(raw) = response.get("answers").and_then(serde_json::Value::as_object) else {
            return Err("A related-options response must include response.answers".to_string());
        };
        let mut answers = FeedbackAnswers::new();
        let mut chosen: Vec<ChoiceIndex> = Vec::new();
        for (header, labels) in raw {
            let Some(q) = self.questions.iter().position(|question| &question.header == header)
            else {
                return Err(format!("Unknown question in answers: {header}"));
            };
            let question = &self.questions[q];
            let Some(labels) = labels.as_array() else {
                return Err(format!("The answer to {header} must be a list of labels"));
            };
            let mut seen = HashSet::new();
            let mut list = Vec::new();
            for label in labels {
                let Some(label) = label.as_str() else {
                    return Err(format!("The answer to {header} must be a list of labels"));
                };
                let Some(o) = question.options.iter().position(|option| option.label == label)
                else {
                    return Err(format!(
                        "Unknown option in answers: {}",
                        choice_reference(header, label)
                    ));
                };
                if !seen.insert(o) {
                    return Err(format!(
                        "Duplicate option in answers: {}",
                        choice_reference(header, label)
                    ));
                }
                list.push(label.to_string());
                chosen.push((q, o));
            }
            if !question.multi_select && list.len() > 1 {
                return Err(format!("Question {header} takes one answer"));
            }
            if !list.is_empty() {
                answers.insert(header.clone(), list);
            }
        }
        if chosen.is_empty() {
            return Err("A related-options response must answer at least one question".to_string());
        }
        let chosen_set: HashSet<ChoiceIndex> = chosen.iter().copied().collect();
        // Report in the order the questions and options were asked, so the
        // refusal names the same requirement however the client ordered keys.
        let mut ordered = chosen;
        ordered.sort_unstable();
        for choice in ordered {
            if !self.is_available(choice, &chosen_set) {
                let question = &self.questions[choice.0];
                let option = &question.options[choice.1];
                let needs = self
                    .requirement(choice)
                    .iter()
                    .map(|&(q, o)| {
                        choice_reference(
                            &self.questions[q].header,
                            &self.questions[q].options[o].label,
                        )
                    })
                    .collect::<Vec<_>>();
                return Err(format!(
                    "{} requires {}, which is not chosen",
                    choice_reference(&question.header, &option.label),
                    if needs.len() == 1 {
                        needs[0].clone()
                    } else {
                        format!("one of {}", needs.join(", "))
                    }
                ));
            }
        }
        Ok(answers)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn questions(value: serde_json::Value) -> Vec<FeedbackQuestion> {
        serde_json::from_value(value).expect("questions parse")
    }

    #[test]
    fn requires_reads_one_reference_or_a_list() {
        let parsed = questions(json!([
            { "header": "A", "question": "a?", "options": [
                { "label": "x", "requires": "B: y" },
                { "label": "z", "requires": ["B: y", "B: w"] }
            ]},
        ]));
        assert_eq!(
            parsed[0].options[0].requires.as_ref().unwrap().references(),
            ["B: y".to_string()]
        );
        assert_eq!(
            parsed[0].options[1].requires.as_ref().unwrap().references().len(),
            2
        );
    }

    #[test]
    fn a_header_containing_the_separator_stays_addressable() {
        let parsed = questions(json!([
            { "header": "Store: where", "question": "?", "options": [{ "label": "Hub" }] },
            { "header": "B", "question": "?", "options": [
                { "label": "x", "requires": "Store: where: Hub" }
            ]},
        ]));
        RelatedOptions::resolve(&parsed).expect("resolves");
    }

    #[test]
    fn a_requirement_cycle_across_multi_select_questions_is_possible() {
        let parsed = questions(json!([
            { "header": "A", "question": "?", "multiSelect": true, "options": [
                { "label": "x", "requires": "B: y" }
            ]},
            { "header": "B", "question": "?", "multiSelect": true, "options": [
                { "label": "y", "requires": "A: x" }
            ]},
        ]));
        RelatedOptions::resolve(&parsed).expect("both can be chosen together");
    }

    #[test]
    fn a_single_select_option_needing_its_sibling_is_impossible() {
        let parsed = questions(json!([
            { "header": "A", "question": "?", "options": [
                { "label": "x" },
                { "label": "y", "requires": "A: x" }
            ]},
        ]));
        let error = RelatedOptions::resolve(&parsed).unwrap_err();
        assert!(error.contains("Option A: y can never be chosen"), "{error}");
    }
}
