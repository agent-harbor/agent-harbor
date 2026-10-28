// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The OpenAI/ChatGPT gate on the automated enrolment drivers (campaign boundary).
//!
//! No mock. The gate sits before every driver, so these tests need no browser and no
//! provider: an OpenAI intent that would drive a provider page is refused by
//! `perform_enrollment` before anything runs, and the refusal names the operator's own path.
//! Non-OpenAI providers are not affected by the gate.

use ah_credentials::config::CredentialsConfig;
use ah_credentials::enrollment::{
    EnrollFactor, EnrollPurpose, EnrollmentInputs, EnrollmentIntent, is_openai_provider,
    perform_enrollment, refuse_openai_provider_drivers,
};
use ah_credentials::two_factor::AutonomyLevel;

fn intent(provider: &str, enroll: Vec<EnrollFactor>, purpose: EnrollPurpose) -> EnrollmentIntent {
    EnrollmentIntent {
        request_id: "req-1".into(),
        provider: provider.into(),
        account: String::new(),
        profile_path: "/profiles.example.test/codex-work".into(),
        owner: "org-fixture".into(),
        purpose,
        autonomy: AutonomyLevel::StoredFactors,
        enroll,
    }
}

#[test]
fn every_openai_alias_is_refused_for_each_driver() {
    for provider in ["chatgpt", "openai", "codex", "Codex"] {
        for factor in [
            EnrollFactor::Passkey,
            EnrollFactor::Totp,
            EnrollFactor::EmailChannel,
        ] {
            let i = intent(provider, vec![factor], EnrollPurpose::PersistentAccount);
            let err = refuse_openai_provider_drivers(&i).unwrap_err().to_string();
            assert!(
                err.contains("create the factor at the provider by hand"),
                "{provider}: {err}"
            );
        }
        let mint = intent(provider, vec![], EnrollPurpose::MintIssuedToken);
        assert!(
            refuse_openai_provider_drivers(&mint).is_err(),
            "{provider} token mint"
        );
    }
}

#[test]
fn an_openai_intent_that_drives_no_page_is_not_refused() {
    // Recording a request with nothing to enrol drives no page, so the gate does not apply.
    let i = intent("codex", vec![], EnrollPurpose::PersistentAccount);
    assert!(refuse_openai_provider_drivers(&i).is_ok());
}

#[test]
fn other_providers_are_not_affected() {
    for provider in ["claude", "gemini", "grok", "cursor"] {
        let i = intent(
            provider,
            vec![EnrollFactor::Totp],
            EnrollPurpose::PersistentAccount,
        );
        assert!(refuse_openai_provider_drivers(&i).is_ok(), "{provider}");
    }
    assert!(!is_openai_provider("claude"));
}

#[tokio::test]
async fn perform_enrollment_refuses_before_any_driver_runs() {
    // The inputs carry no browser, no ceremony and no minter, so a driver that ran would fail
    // differently. The refusal must come first and name the operator path.
    let dir = tempfile::tempdir().unwrap();
    let config = CredentialsConfig {
        storage_path: Some(dir.path().to_path_buf()),
        ..Default::default()
    };
    let i = intent(
        "codex",
        vec![EnrollFactor::Passkey],
        EnrollPurpose::PersistentAccount,
    );
    let inputs = EnrollmentInputs::default();
    let err = perform_enrollment(&config, &i, &inputs).await.unwrap_err().to_string();
    assert!(err.contains("OpenAI/ChatGPT"), "{err}");
}
