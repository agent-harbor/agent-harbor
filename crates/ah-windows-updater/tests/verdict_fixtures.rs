// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The helper's half of `windows_update_verdict_parity`: every verdict in
//! `fixtures/expected-verdicts.json` must come out of the helper's logic
//! with the same reason text. The Pester tests of install/install.ps1 read
//! the same file, so the two implementations are compared through it.
//!
//! No mocks: the fixtures are real SHA256SUMS texts, and the signature cases
//! are the facts `Get-AuthenticodeSignature` reports, which is exactly the
//! input of the decision being compared (the Windows-only end-to-end test
//! covers gathering those facts from real signed files).

use ah_windows_updater::cli::sums_verdict;
use ah_windows_updater::sums::Arch;
use ah_windows_updater::verdict::{SignatureFacts, SignerFacts, signature_verdict};
use ah_windows_updater::version::compare_versions_sign;
use serde_json::Value;
use std::path::PathBuf;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

fn expected() -> Value {
    let text = std::fs::read_to_string(fixtures().join("expected-verdicts.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn sha256sums_fixtures_give_the_expected_verdicts() {
    let cases = expected()["sums"].as_array().unwrap().clone();
    assert!(cases.len() >= 15);
    for case in cases {
        let file = case["file"].as_str().unwrap();
        let arch = Arch::parse(case["arch"].as_str().unwrap()).unwrap();
        let text = std::fs::read_to_string(fixtures().join("sha256sums").join(file)).unwrap();
        let got = sums_verdict(&text, arch);
        let what = format!("{file} {arch:?}");
        assert_eq!(got["ok"], case["ok"], "{what}: {got}");
        if case["ok"].as_bool().unwrap() {
            for key in ["fileName", "version", "hash"] {
                assert_eq!(got[key], case[key], "{what}: {key}");
            }
        } else {
            assert_eq!(got["reason"], case["reason"], "{what}");
            assert_eq!(got["noUpdate"], case["noUpdate"], "{what}");
        }
    }
}

#[test]
fn every_sha256sums_fixture_has_an_expected_verdict() {
    let cases = expected();
    let named: Vec<&str> = cases["sums"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["file"].as_str().unwrap())
        .collect();
    for entry in std::fs::read_dir(fixtures().join("sha256sums")).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            named.contains(&name.as_str()),
            "{name} has no expected verdict"
        );
    }
}

#[test]
fn version_comparisons_give_the_expected_results() {
    for case in expected()["compare"].as_array().unwrap() {
        let (l, r) = (
            case["left"].as_str().unwrap(),
            case["right"].as_str().unwrap(),
        );
        assert_eq!(
            i64::from(compare_versions_sign(l, r)),
            case["result"].as_i64().unwrap(),
            "{l} vs {r}"
        );
    }
}

#[test]
fn signature_facts_give_the_expected_verdicts() {
    for case in expected()["signature"].as_array().unwrap() {
        let facts = SignatureFacts {
            status: case["status"].as_str().unwrap().to_string(),
            signer: case["subject"].as_str().map(|s| SignerFacts {
                subject: s.to_string(),
                ekus: case["ekus"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|e| e.as_str().unwrap().to_string())
                    .collect(),
            }),
            timestamped: case["timestamped"].as_bool().unwrap(),
        };
        let v = signature_verdict(
            Some(&facts),
            case["organization"].as_str().unwrap(),
            case["identityEku"].as_str().unwrap(),
            case["noEkuCheck"].as_bool().unwrap(),
        );
        let name = case["name"].as_str().unwrap();
        assert_eq!(v.ok, case["ok"].as_bool().unwrap(), "{name}");
        assert_eq!(v.reason, case["reason"].as_str().unwrap(), "{name}");
    }
}
