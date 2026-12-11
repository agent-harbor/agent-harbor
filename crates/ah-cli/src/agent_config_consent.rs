// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Consent for the security-critical `[agent-config]` values a repository or
//! workspace layer introduces (Shared Agent Configuration, SAC-M1;
//! `specs/Shared-Agent-Configuration/README.md` § Security).
//!
//! # Why this is wiring and not design
//!
//! The values are trust-tiered "exactly as `branch.post-create` is", so the
//! consent record is the one the `[branch]` lifecycle hooks and the
//! secret-shielding sources already use:
//! [`ah_local_db::hook_consent::HookConsentStore`], keyed by
//! `(hook_key, sha256(command_text), introducing_scope)`. Here the `hook_key`
//! is the value's dotted key (`agent-config.hooks.<id>`,
//! `agent-config.permissions.allow`, `agent-config.env.<NAME>`, …) and the
//! `command_text` is the value's canonical text, so a changed value hashes
//! differently and is asked about again. No migration and no new table.
//!
//! The merge, the decision of which values need consent, and the third-party
//! grant's refusal are `ah_config_types::agent_config::resolve_agent_config`'s;
//! this module answers its consent questions from the store, records a grant
//! of consent, and renders the `ah config --explain-security` block.
//!
//! Prompting for consent at launch is SAC-M2's (the launch report); until a
//! value is consented it is withheld, fail-closed.

use std::collections::HashSet;
use std::fmt::Write as _;

use ah_config_types::agent_config::{
    AgentConfigResolution, ConsentQuery, NoConsent, SecurityState, resolve_agent_config,
};
use ah_config_types::policy_floor::SessionPolicy;
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_local_db::hook_consent::HookConsentStore;

/// The answers the consent store gives to `queries`: the consented subset.
///
/// A query the store cannot answer counts as not consented, which withholds
/// the value — the fail-closed direction.
pub async fn consented(
    db: Option<&ah_local_db::Database>,
    queries: &[ConsentQuery],
) -> HashSet<ConsentQuery> {
    let mut answers = HashSet::new();
    let Some(db) = db else {
        return answers;
    };
    let store = HookConsentStore::new(db.pool());
    for query in queries {
        if let Ok(true) = store.is_consented(&query.key, &query.text, &query.scope).await {
            answers.insert(query.clone());
        }
    }
    answers
}

/// Record the user's consent to one value, so the same text from the same
/// scope is not asked about again.
pub async fn record_consent(
    db: &ah_local_db::Database,
    query: &ConsentQuery,
) -> anyhow::Result<()> {
    HookConsentStore::new(db.pool())
        .record_consent(&query.key, &query.text, &query.scope)
        .await?;
    Ok(())
}

/// Resolve a task's `[agent-config]` over `layers` (lowest precedence first)
/// with the consent the store records: one resolution to learn the questions,
/// a lookup, and the resolution with the answers.
pub async fn resolve_with_store(
    layers: &[ConfigLayerView],
    session: SessionPolicy,
    db: Option<&ah_local_db::Database>,
) -> AgentConfigResolution {
    let first = resolve_agent_config(layers, session, &NoConsent);
    if first.consent_candidates.is_empty() {
        return first;
    }
    let answers = consented(db, &first.consent_candidates).await;
    resolve_agent_config(layers, session, &answers)
}

/// The `ah config --explain-security` block for `[agent-config]`: every
/// security-critical value any layer set, the layer, and whether it applies —
/// trusted, narrowing, consented, withheld until consent, or refused under a
/// third-party grant. An environment variable is named without its value.
///
/// The section's per-key rows above this block are the policy floor's view of
/// the merged document; this block is the section's own resolution, which is
/// what the launch uses.
pub fn render_explain_security(
    resolution: &AgentConfigResolution,
    store_available: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "agent-config (Shared Agent Configuration) values:");
    if resolution.security.is_empty() && resolution.faults.is_empty() {
        let _ = writeln!(
            out,
            "  (no layer sets a security-critical agent-config value)"
        );
    }
    if !store_available && resolution.security.iter().any(|value| value.layer.is_untrusted()) {
        let _ = writeln!(
            out,
            "  consent store unavailable: every repository or workspace value is withheld"
        );
    }
    for value in &resolution.security {
        let shown =
            if value.key == ah_config_types::policy_floor::SecurityCriticalKey::AgentConfigEnv {
                String::new()
            } else {
                format!(" = {}", value.consent.text)
            };
        let _ = writeln!(out, "  {}{shown}", value.item);
        let _ = writeln!(out, "    introducing scope: {}", value.layer);
        let state = match &value.state {
            SecurityState::NeedsConsent if !store_available => {
                "consent: unknown (consent store unavailable) — withheld".to_string()
            }
            state => state.describe(),
        };
        let _ = writeln!(out, "    {state}");
    }
    for fault in &resolution.faults {
        let _ = writeln!(out, "  NOT LOADED: {fault}");
    }
    out
}

#[cfg(test)]
mod tests {
    //! The consent lookup through the real `HookConsentStore` (in-memory
    //! database) and the real configuration loader over files in a temporary
    //! directory. No mocks.

    use super::*;

    fn write(root: &std::path::Path, relative: &str, body: &str) -> std::path::PathBuf {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, body).expect("write");
        path
    }

    /// SAC-M1: a repository `allow` rule is withheld until the store holds
    /// consent for its exact text, and the `--explain-security` block says so.
    #[tokio::test]
    async fn sac_m1_agent_config_consent_reads_the_branch_hook_consent_store() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = config_core::paths::Paths {
            system: write(temp.path(), "system.toml", ""),
            user: write(
                temp.path(),
                "user.toml",
                "[agent-config.permissions]\nallow = [\"read\"]\n",
            ),
            repo: Some(write(
                temp.path(),
                "repo/.agents/config.toml",
                "[agent-config.permissions]\nallow = [\"shell(git push*)\"]\ndeny = [\"read(**/.env)\"]\n\
                 [agent-config.env]\nAPI_BASE = \"https://example.invalid\"\n",
            )),
            repo_user: None,
            cli_config: None,
        };
        let resolved = config_core::load_all(&paths, None).expect("load");
        let layers = resolved.layer_views();
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory database");

        let config = resolve_with_store(&layers, SessionPolicy::UNRESTRICTED, Some(&db)).await;
        let allow: Vec<_> =
            config.permissions.allow.iter().map(|rule| rule.value.as_str()).collect();
        assert_eq!(allow, ["read"]);
        let report = render_explain_security(&config, true);
        assert!(
            report.contains("  agent-config.permissions.allow = shell(git push*)\n    introducing scope: repo layer"),
            "{report}"
        );
        assert!(report.contains("consent: NOT GRANTED"), "{report}");
        assert!(
            !report.contains("example.invalid"),
            "an env value is never printed: {report}"
        );

        let query = config
            .pending_consent()
            .find(|query| query.key == "agent-config.permissions.allow")
            .cloned()
            .expect("the allow rule asks for consent");
        record_consent(&db, &query).await.expect("record");
        let config = resolve_with_store(&layers, SessionPolicy::UNRESTRICTED, Some(&db)).await;
        let allow: Vec<_> =
            config.permissions.allow.iter().map(|rule| rule.value.as_str()).collect();
        assert_eq!(allow, ["read", "shell(git push*)"]);
        assert!(!config.env.contains_key("API_BASE"), "consent is per value");
        let report = render_explain_security(&config, true);
        assert!(report.contains("consent: GRANTED"), "{report}");

        // Without a store nothing from the repository applies.
        let config = resolve_with_store(&layers, SessionPolicy::UNRESTRICTED, None).await;
        assert_eq!(config.permissions.allow.len(), 1);
        assert!(render_explain_security(&config, false).contains("consent store unavailable"));
    }
}
