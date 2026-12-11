// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault object ids of the per-credential namespaces
//! (`specs/Vault-Account-Credentials.md` § Data model and vault objects,
//! decisions Q83 and Q87; `ah_vault::object`): a credential entry is
//! `cred/{account}/{agent}/{credential}` and the status object of a
//! non-reusable credential is `credstatus/{account}/{agent}/{credential}`,
//! each sanitized to one filesystem-safe path component like every other
//! object id. The two namespaces never share an id with each other or with
//! the account's own `acct/` object. A named service secret (Extras
//! §"Credential Integration") has the logical id `svc/{name}/{service}`,
//! which a provenance signature covers, and the sanitized object id of it.

use std::path::PathBuf;

use ah_vault::{
    CREDENTIAL_PREFIX, CREDENTIAL_STATUS_PREFIX, credential_object_id, credential_status_object_id,
    object_id, secret_id, svc_object_id, svc_secret_id, validate_object_id,
};

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-object-id-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

#[test]
fn credential_and_status_ids_are_sanitized_single_components() {
    let log = log_file("credential_and_status_ids_are_sanitized_single_components");

    let entry = credential_object_id("work", "codex", "key-1");
    let status = credential_status_object_id("work", "codex", "key-1");
    assert_eq!(entry, "cred_work_codex_key-1");
    assert_eq!(status, "credstatus_work_codex_key-1");
    assert!(entry.starts_with(CREDENTIAL_PREFIX));
    assert!(status.starts_with(CREDENTIAL_STATUS_PREFIX));
    validate_object_id(&entry).expect("a credential entry id is a valid object id");
    validate_object_id(&status).expect("a credential status id is a valid object id");

    // A path separator or any other unsafe character becomes `_`, so a
    // hostile name cannot step out of `vault/objects/`.
    let hostile = credential_status_object_id("../etc", "co dex", "k/1");
    assert_eq!(hostile, "credstatus_.._etc_co_dex_k_1");
    validate_object_id(&hostile).expect("the sanitized id is still one component");

    std::fs::write(&log, format!("{entry}\n{status}\n{hostile}\n")).expect("log");
}

#[test]
fn status_ids_never_collide_with_entries_or_accounts() {
    let log = log_file("status_ids_never_collide_with_entries_or_accounts");

    let status = credential_status_object_id("work", "codex", "key-1");
    assert_ne!(status, credential_object_id("work", "codex", "key-1"));
    assert_ne!(status, object_id("work", "codex"));
    // Each credential of an account has its own status object.
    assert_ne!(
        status,
        credential_status_object_id("work", "codex", "key-2")
    );
    assert_ne!(
        status,
        credential_status_object_id("home", "codex", "key-1")
    );
    assert_ne!(
        status,
        credential_status_object_id("work", "claude", "key-1")
    );

    std::fs::write(&log, format!("{status}\n")).expect("log");
}

/// A named service secret has a logical id, `svc/{name}/{service}` (what a
/// provenance signature covers and a person reads), and an object id that is
/// its sanitized single-component form, parallel to an agent login's
/// `acct/{account}/{agent}`.
#[test]
fn a_service_secrets_logical_id_and_object_id_correspond() {
    let log = log_file("a_service_secrets_logical_id_and_object_id_correspond");
    assert_eq!(svc_secret_id("figma-pat", "figma"), "svc/figma-pat/figma");
    assert_eq!(svc_object_id("figma-pat", "figma"), "svc_figma-pat_figma");
    assert_eq!(secret_id("work", "codex"), "acct/work/codex");
    assert_eq!(object_id("work", "codex"), "acct_work_codex");

    // A separator inside a name stays inside the logical id, and the object
    // id is still one path component.
    assert_eq!(svc_secret_id("team/pat", "figma"), "svc/team/pat/figma");
    let object = svc_object_id("team/pat", "figma");
    assert_eq!(object, "svc_team_pat_figma");
    validate_object_id(&object).expect("one path component");

    // The two namespaces never share a logical id.
    assert_ne!(svc_secret_id("work", "codex"), secret_id("work", "codex"));
    std::fs::write(&log, format!("{object}\n")).expect("log");
}
