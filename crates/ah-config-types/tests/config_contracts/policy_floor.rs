// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::policy_floor`: what a policy-floor refusal
//! reports to the operator (`specs/Configuration.md` § "Security-critical keys
//! and the monotonic policy floor": `ah config --explain-security` shows the
//! requested value next to the effective one, and a third-party grant refuses
//! a repository's host path carve-out).

use ah_config_types::policy_floor::{
    ConfigScopeTier, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue, SessionPolicy,
    apply_policy_floor,
};

/// A refusal reports the requested value as the list the repository wrote:
/// read back as TOML, the rendered value is exactly the requested entries, so
/// the operator sees each entry that was asked for. `specs/Configuration.md`
/// § "Security-critical keys and the monotonic policy floor" (a repository
/// requesting `rw-paths = ["~/.ssh"]` resolves under a third-party grant to a
/// refused launch, and `--explain-security` MUST show the requested value);
/// `FloorRefusal::requested` is "the rendered requested value".
#[test]
fn a_refusal_reports_the_requested_list_as_written() {
    let mut log = crate::TestLog::new("a_refusal_reports_the_requested_list_as_written");
    let requested = ["~/.ssh", "~/.aws"];
    let report = apply_policy_floor(
        &[KeyRequest::single(
            SecurityCriticalKey::SandboxRwPaths,
            ScopeRef::new("repo", ConfigScopeTier::Untrusted),
            SecurityValue::list(requested),
        )],
        SessionPolicy::THIRD_PARTY,
    );
    log.record("report", &report);
    let refusal = report
        .first_refusal()
        .expect("a repository's home-anchored rw-paths are refused under a grant");
    let message = refusal.to_string();
    let read_back =
        toml::from_str::<serde_json::Value>(&format!("rw-paths = {}", refusal.requested));
    log.record("message", &message);
    log.record("requested value read back as TOML", &read_back);

    assert_eq!(
        read_back.as_ref().ok(),
        Some(&serde_json::json!({ "rw-paths": requested })),
        "the refusal must render the requested list entry by entry: {}",
        refusal.requested
    );
    assert!(
        message.contains(&refusal.requested),
        "the refusal's message must quote the requested value: {message}"
    );
}
