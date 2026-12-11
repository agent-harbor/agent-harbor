// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The disguised data detectors at their documented thresholds
//! (`specs/Breakage-Ingestion-API.md` § Disguised data detectors), milestone
//! BI1.
//!
//! The corpus tests (`corpus.rs`) measure the detectors over every known
//! parser path and 10,000 random tokens. These tests pin individual rules at
//! the boundaries the spec states, each with an input that only the rule
//! under test can trip, so a rule that is loosened or tightened fails here
//! even when the corpus still measures well.
//!
//! # Mocks
//!
//! None. The inputs are invented words; no real token or name appears.

mod common;

use ah_breakage_report::detectors::{Detector, scan_path, scan_segment};
use common::TestLog;

/// Each rule's id is the spec's (`DS1` … `DS8`), so the reason a refusal
/// names and the spec's rule list stay one vocabulary.
#[test]
fn test_bi1_detector_ids_are_the_spec_rule_names() {
    let mut log = TestLog::create("test_bi1_detector_ids_are_the_spec_rule_names");
    let ids = [
        (Detector::DigitRun, "DS1"),
        (Detector::HexRun, "DS2"),
        (Detector::MixedWord, "DS3"),
        (Detector::LongOrHighEntropyWord, "DS4"),
        (Detector::SecretShape, "DS5"),
        (Detector::HostLike, "DS6"),
        (Detector::ForbiddenWord, "DS7"),
        (Detector::LetterNoise, "DS8"),
    ];
    for (detector, id) in ids {
        log.line(format!("{detector:?}: {}", detector.id()));
        assert_eq!(detector.id(), id, "{detector:?}; see {}", log.location());
    }
}

/// DS4 (spec § Disguised data detectors): "a case word longer than 24
/// characters, or a case word of 16 or more characters whose Shannon entropy
/// is at least 3.5 bits per character". The words below are letters only,
/// with enough vowels and no capitals, so no other rule can trip them.
#[test]
fn test_bi1_ds4_refuses_long_or_long_and_random_words_only() {
    let mut log = TestLog::create("test_bi1_ds4_refuses_long_or_long_and_random_words_only");
    // Length: 24 characters is the longest word allowed whatever its entropy;
    // 25 is refused even with an entropy of 1 bit.
    let at_bound = "ab".repeat(12);
    let over = format!("{at_bound}a");
    assert_eq!((at_bound.len(), over.len()), (24, 25));
    let cases = [
        (at_bound.as_str(), None),
        (over.as_str(), Some(Detector::LongOrHighEntropyWord)),
        // A real English word of 28 letters (entropy 3.34 bits): too long.
        (
            "antidisestablishmentarianism",
            Some(Detector::LongOrHighEntropyWord),
        ),
        // Entropy: a 20-letter word with 2.95 bits per character is long
        // enough for the entropy rule but not random enough.
        ("internationalization", None),
        // 12 distinct letters (3.58 bits) is random enough but too short for
        // the entropy rule; 16 distinct letters (4 bits) is refused.
        ("abcdefghijkl", None),
        ("abcdefghijklmnop", Some(Detector::LongOrHighEntropyWord)),
    ];
    for (word, expected) in cases {
        let found = scan_segment(word);
        log.line(format!("{word}: {found:?}"));
        assert_eq!(found, expected, "{word}; see {}", log.location());
        // The whole-path scan reaches the same verdict for a one-segment path.
        assert_eq!(
            scan_path(word),
            expected,
            "{word} as a path; see {}",
            log.location()
        );
    }
}

/// DS8's case-change rule (spec § Disguised data detectors): "a separator
/// word with 6 or more letters, at least a third of them capitals, whose case
/// changes at least twice (`xQwErTy`)". `maxOKRun` is such a word whose case
/// words (`max`, `OK`, `Run`) pass DS8's other shapes (`ok` is a short
/// English word, no run of five capitals), so only this rule can refuse it;
/// `maxRUN` (one case change) and `maxOkRun` (a quarter capitals) are not
/// letter noise.
#[test]
fn test_bi1_ds8_refuses_words_whose_case_changes_twice() {
    let mut log = TestLog::create("test_bi1_ds8_refuses_words_whose_case_changes_twice");
    for (word, expected) in [
        ("maxOKRun", Some(Detector::LetterNoise)),
        ("maxRUN", None),
        ("maxOkRun", None),
    ] {
        let found = scan_segment(word);
        log.line(format!("{word}: {found:?}"));
        assert_eq!(found, expected, "{word}; see {}", log.location());
    }
}
