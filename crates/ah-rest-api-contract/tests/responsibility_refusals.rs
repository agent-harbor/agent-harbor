// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The refusals of a `responsibility:<label>` reference
//! (`specs/Session-Handles.md` SH-AREQ9): a label bound to nothing answers
//! `404`, a bound handle no live session holds `410`, a label found in more
//! than one source `409` with every candidate, and a label that names only a
//! person `422`. A client reads such a body back with
//! `ResponsibilityRefusal::from_body`, which must recognize every one of the
//! four codes and no other body, the other `409` (an ambiguous session
//! reference, SH-AREQ7) included.
//!
//! No test doubles: the refusal is plain data.

use ah_rest_api_contract::{
    AMBIGUOUS_RESPONSIBILITY_CODE, AMBIGUOUS_SESSION_REFERENCE_CODE, AmbiguousSessionReference,
    RESPONSIBILITY_NAMES_A_PERSON_CODE, RESPONSIBILITY_NOT_BOUND_CODE,
    RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE, ResponsibilityRefusal,
};
use serde_json::json;

#[test]
fn each_responsibility_refusal_is_answered_with_the_status_sh_areq9_names() {
    for (code, status) in [
        (RESPONSIBILITY_NOT_BOUND_CODE, 404),
        (AMBIGUOUS_RESPONSIBILITY_CODE, 409),
        (RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE, 410),
        (RESPONSIBILITY_NAMES_A_PERSON_CODE, 422),
    ] {
        assert_eq!(
            ResponsibilityRefusal::status_for_code(code),
            Some(status),
            "{code}"
        );
    }
    assert_eq!(
        ResponsibilityRefusal::status_for_code(AMBIGUOUS_SESSION_REFERENCE_CODE),
        None,
        "an ambiguous session reference is not a responsibility refusal"
    );
    assert_eq!(ResponsibilityRefusal::status_for_code("not_found"), None);
}

#[test]
fn a_label_found_in_several_sources_reads_back_with_every_candidate() {
    let body = json!({
        "code": "ambiguous_responsibility",
        "message": "the label 'main-manager' is found in 2 sources",
        "label": "main-manager",
        "candidates": [
            {"source": "binding", "sessionId": "01HSESSIONAAAA"},
            {"source": "person", "person": "acct-7"}
        ]
    });
    let refusal = ResponsibilityRefusal::from_body(&body.to_string())
        .expect("a 409 ambiguous_responsibility body is a responsibility refusal");
    assert_eq!(refusal.code, AMBIGUOUS_RESPONSIBILITY_CODE);
    assert_eq!(refusal.label, "main-manager");
    assert_eq!(refusal.candidates.len(), 2);
}

#[test]
fn every_responsibility_refusal_body_reads_back() {
    for code in [
        RESPONSIBILITY_NOT_BOUND_CODE,
        AMBIGUOUS_RESPONSIBILITY_CODE,
        RESPONSIBILITY_WITHOUT_LIVE_HOLDER_CODE,
        RESPONSIBILITY_NAMES_A_PERSON_CODE,
    ] {
        let body = json!({"code": code, "message": "refused", "label": "ops"});
        let refusal = ResponsibilityRefusal::from_body(&body.to_string());
        assert_eq!(refusal.map(|r| r.code), Some(code.to_string()), "{code}");
    }
}

#[test]
fn an_ambiguous_session_reference_is_not_read_as_a_responsibility_refusal() {
    let other_409 = serde_json::to_string(&AmbiguousSessionReference::new(Vec::new()))
        .expect("the body serializes");
    assert_eq!(ResponsibilityRefusal::from_body(&other_409), None);
    // The same shape with an unknown code is not one either.
    let unknown = json!({"code": "gone", "message": "m", "label": "ops"}).to_string();
    assert_eq!(ResponsibilityRefusal::from_body(&unknown), None);
}
