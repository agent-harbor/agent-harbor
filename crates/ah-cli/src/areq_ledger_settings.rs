// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's `[areq-ledger]` and Manager-conversation settings, read
//! through the standard precedence chain (`specs/Configuration.md`
//! § `[areq-ledger]` Section and § `[manager]` Section, conversation keys):
//! the `--config` file, the environment, then the repo-user, repo, user and
//! system files. The daemon serves every repository on the host, so it reads
//! the host's own layers ([`crate::config::load_host_config`]).
//!
//! A malformed or zero value is logged naming its layer and the default
//! applies; it never keeps the daemon from starting.

use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use tracing::warn;

use ah_config_types::policy_floor::ConfigScopeTier;
use config_core::provenance::{Provenance, Scope};

use crate::layered_setting::LayeredSetting;

const WORKSPACE_ROOT: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_WORKSPACE_ROOT",
    env_key: "areq-ledger-workspace-root",
    env_label: "AREQ ledger workspace root",
    file_key: "areq-ledger.workspace-root",
    file_label: "[areq-ledger] workspace-root",
    expected: "an absolute path",
};

const STUCK_AFTER: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_STUCK_AFTER",
    env_key: "areq-ledger-stuck-after",
    env_label: "AREQ ledger stuck delay",
    file_key: "areq-ledger.stuck-after",
    file_label: "[areq-ledger] stuck-after",
    expected: "a duration above zero such as 3d",
};

const REFRESH_INTERVAL: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_REFRESH_INTERVAL",
    env_key: "areq-ledger-refresh-interval",
    env_label: "AREQ ledger refresh interval",
    file_key: "areq-ledger.refresh-interval",
    file_label: "[areq-ledger] refresh-interval",
    expected: "a duration above zero such as 5m",
};

const APPROVAL: LayeredSetting = LayeredSetting {
    env_var: "AH_AREQ_LEDGER_APPROVAL",
    env_key: "areq-ledger-approval",
    env_label: "AREQ approval policy",
    file_key: "areq-ledger.approval",
    file_label: "[areq-ledger] approval",
    expected: "manual, judgement or automatic",
};

const SUMMARIZE_ON_EXPIRY: LayeredSetting = LayeredSetting {
    env_var: "AH_MANAGER_CONVERSATION_SUMMARIZE_ON_EXPIRY",
    env_key: "manager-conversation-summarize-on-expiry",
    env_label: "Manager conversation summary on expiry",
    file_key: "manager.conversation-summarize-on-expiry",
    file_label: "[manager] conversation-summarize-on-expiry",
    expected: "true or false",
};

/// A boolean in the configuration syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Flag(bool);

impl FromStr for Flag {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" | "1" => Ok(Self(true)),
            "false" | "no" | "off" | "0" => Ok(Self(false)),
            other => Err(format!("{other:?} is not true or false")),
        }
    }
}

/// The approval policy's default (`specs/Manager-Agent.md` `FM-AREQ50`).
pub const DEFAULT_APPROVAL_POLICY: &str = "judgement";

const HIDE_SETTLED_AFTER: LayeredSetting = LayeredSetting {
    env_var: "AH_MANAGER_CONVERSATION_HIDE_SETTLED_AFTER",
    env_key: "manager-conversation-hide-settled-after",
    env_label: "Manager conversation hide delay",
    file_key: "manager.conversation-hide-settled-after",
    file_label: "[manager] conversation-hide-settled-after",
    expected: "a duration above zero such as 3d",
};

/// A duration above zero in the configuration syntax.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Positive(Duration);

impl FromStr for Positive {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match ah_config_types::duration::parse_config_duration(raw) {
            Ok(value) if value.is_zero() => Err("must be above zero".to_string()),
            Ok(value) => Ok(Self(value)),
            Err(error) => Err(format!("{raw:?} is not a duration: {error}")),
        }
    }
}

/// One of the approval policy's values.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Policy(String);

impl FromStr for Policy {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim() {
            value @ ("manual" | "judgement" | "automatic") => Ok(Self(value.to_string())),
            other => Err(format!("{other:?} is not manual, judgement or automatic")),
        }
    }
}

/// An absolute path.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Absolute(PathBuf);

impl FromStr for Absolute {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let path = PathBuf::from(raw.trim());
        if path.is_absolute() {
            Ok(Self(path))
        } else {
            Err(format!("{raw:?} is not an absolute path"))
        }
    }
}

/// One setting's effective value, or `None` (logged) when it is unset or
/// invalid.
fn read<T>(setting: &LayeredSetting, provenance: &config_core::provenance::Provenance) -> Option<T>
where
    T: FromStr,
    T::Err: std::fmt::Display,
{
    match setting.effective::<T>(provenance) {
        Ok(found) => found.map(|(_, value)| value),
        Err(error) => {
            warn!(setting = setting.file_key, error = %format!("{error:#}"), "ignored; the default applies");
            None
        }
    }
}

/// The AREQ ledger's settings: the environment's, with what the
/// configuration layers set on top.
pub fn configured_areq_ledger() -> ah_rest_server::areq_ledger::AreqLedgerSettings {
    let mut settings = ah_rest_server::areq_ledger::AreqLedgerSettings::from_env();
    let config = match crate::config::load_host_config() {
        Ok(config) => config,
        Err(error) => {
            warn!(error = %format!("{error:#}"), "could not load configuration; [areq-ledger] uses the environment");
            return settings;
        }
    };
    if let Some(Absolute(root)) = read(&WORKSPACE_ROOT, &config.provenance) {
        settings.workspace_root = Some(root);
    }
    if let Some(Positive(value)) = read(&STUCK_AFTER, &config.provenance) {
        settings.stuck_after = value;
    }
    if let Some(Positive(value)) = read(&REFRESH_INTERVAL, &config.provenance) {
        settings.refresh_interval = value;
    }
    settings
}

/// The configuration scopes the approval policy is read from
/// (`specs/Configuration.md` § `[areq-ledger]`, "Who may set the approval
/// policy"): system, managed, user and the workspace root's own file at its
/// enrolled revision, plus the documented environment variable for the
/// top-level key. Never a repository's layer, so an agent working in a
/// repository cannot raise its own approval level (`FM-AREQ50`).
///
/// The workspace file counts by the tier of the layer `provenance` loaded
/// ([`Provenance::trust_tier`]), as the loader decides it for pins: a
/// revision nobody enrolled is untrusted, and so is a workspace file whose
/// tier was not recorded.
fn is_trusted(provenance: &Provenance, scope: Scope, env_allowed: bool) -> bool {
    match scope {
        Scope::System | Scope::Managed | Scope::User => true,
        Scope::WorkspaceFile => provenance.trust_tier(scope) != ConfigScopeTier::Untrusted,
        Scope::Env => env_allowed,
        _ => false,
    }
}

/// The dotted key of the override tables.
const APPROVAL_OVERRIDE_KEY: &str = "areq-ledger.approval-override";

/// One `[[areq-ledger.approval-override]]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Override {
    repo: Option<String>,
    path: Option<glob::Pattern>,
    approval: String,
}

impl Override {
    fn parse(table: &serde_json::Value) -> Result<Self, String> {
        let text = |key: &str| table.get(key).and_then(|v| v.as_str()).map(str::to_string);
        let Policy(approval) = text("approval")
            .ok_or_else(|| "an override names its `approval`".to_string())?
            .parse()?;
        let path = text("path")
            .map(|p| glob::Pattern::new(&p).map_err(|e| format!("`path` {p:?} is not a glob: {e}")))
            .transpose()?;
        Ok(Self {
            repo: text("repo"),
            path,
            approval,
        })
    }

    /// How specific a match is (0: no match). A table naming both the
    /// repository and a path beats one naming only one of them, which beats
    /// one naming neither; the top-level key comes after all of them. The
    /// spec does not rank a path-only table, so it counts as a
    /// repository-only one.
    fn specificity(&self, repo: &str, spec: &str) -> u8 {
        let repo_ok = self.repo.as_deref().is_none_or(|r| r == repo);
        let path_ok = self.path.as_ref().is_none_or(|p| p.matches(spec));
        if !(repo_ok && path_ok) {
            return 0;
        }
        match (self.repo.is_some(), self.path.is_some()) {
            (true, true) => 3,
            (false, false) => 1,
            _ => 2,
        }
    }
}

/// The approval policy for an AREQ written into `spec` of `repo`, from
/// `provenance` (`specs/Configuration.md` § `[areq-ledger]`): the most
/// specific trusted `[[areq-ledger.approval-override]]` that matches, the
/// later of equally specific ones; else the trusted top-level `approval`;
/// else `judgement`. Untrusted and malformed values are logged and skipped.
fn approval_for(provenance: &Provenance, repo: &str, spec: &str) -> String {
    let mut chosen: Option<(u8, String)> = None;
    for (scope, value) in provenance.changes.get(APPROVAL_OVERRIDE_KEY).into_iter().flatten() {
        if !is_trusted(provenance, *scope, false) {
            warn!(
                ?scope,
                "an [[areq-ledger.approval-override]] from an untrusted scope is ignored"
            );
            continue;
        }
        for table in value.as_array().into_iter().flatten() {
            match Override::parse(table) {
                Ok(entry) => {
                    let score = entry.specificity(repo, spec);
                    if score > 0 && chosen.as_ref().is_none_or(|(best, _)| score >= *best) {
                        chosen = Some((score, entry.approval));
                    }
                }
                Err(error) => {
                    warn!(?scope, %error, "an [[areq-ledger.approval-override]] is ignored")
                }
            }
        }
    }
    if let Some((_, approval)) = chosen {
        return approval;
    }
    // The top-level key: the highest-precedence trusted value, the
    // environment's included.
    let mut top: Option<(Scope, String)> = None;
    for key in [APPROVAL.file_key, APPROVAL.env_key] {
        let env = key == APPROVAL.env_key;
        for (scope, value) in provenance.changes.get(key).into_iter().flatten() {
            if env && *scope != Scope::Env {
                continue;
            }
            if !is_trusted(provenance, *scope, env) {
                warn!(
                    ?scope,
                    "[areq-ledger] approval from an untrusted scope is ignored"
                );
                continue;
            }
            match value.as_str().map(str::parse::<Policy>) {
                Some(Ok(Policy(policy))) => {
                    if top.as_ref().is_none_or(|(at, _)| *scope >= *at) {
                        top = Some((*scope, policy));
                    }
                }
                _ => warn!(
                    ?scope,
                    "[areq-ledger] approval is not manual, judgement or automatic; ignored"
                ),
            }
        }
    }
    top.map_or_else(|| DEFAULT_APPROVAL_POLICY.to_string(), |(_, policy)| policy)
}

/// `[areq-ledger] approval` and its overrides (`FM-AREQ50`) for an AREQ an
/// agent writes into `spec` of `repo`, from the host's configuration.
/// `judgement` when nothing trusted sets it.
pub fn configured_approval_policy_for(repo: &str, spec: &str) -> String {
    match crate::config::load_host_config() {
        Ok(config) => approval_for(&config.provenance, repo, spec),
        Err(error) => {
            warn!(error = %format!("{error:#}"), "could not load configuration; the approval policy is judgement");
            DEFAULT_APPROVAL_POLICY.to_string()
        }
    }
}

/// The Manager conversation registry's settings, kept in `dir`.
pub fn configured_conversations(
    dir: PathBuf,
) -> ah_rest_server::manager_conversations::ConversationSettings {
    let mut settings =
        ah_rest_server::manager_conversations::ConversationSettings::from_env(Some(dir));
    match crate::config::load_host_config() {
        Ok(config) => {
            if let Some(Positive(value)) = read(&HIDE_SETTLED_AFTER, &config.provenance) {
                settings.hide_settled_after = value;
            }
            if let Some(Flag(value)) = read(&SUMMARIZE_ON_EXPIRY, &config.provenance) {
                settings.summarize_on_expiry = value;
            }
        }
        Err(error) => {
            warn!(error = %format!("{error:#}"), "could not load configuration; conversations use the environment");
        }
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_validated_as_their_keys_expect() {
        assert_eq!(
            "3d".parse::<Positive>().unwrap().0,
            Duration::from_secs(3 * 24 * 3600)
        );
        assert!("0s".parse::<Positive>().is_err());
        assert!("soon".parse::<Positive>().is_err());
        assert!("/home/u/ah".parse::<Absolute>().is_ok());
        assert_eq!("manual".parse::<Policy>().unwrap().0, "manual");
        assert!("lenient".parse::<Policy>().is_err());
        assert_eq!("true".parse::<Flag>().unwrap(), Flag(true));
        assert_eq!("off".parse::<Flag>().unwrap(), Flag(false));
        assert!("maybe".parse::<Flag>().is_err());
        assert!("ah".parse::<Absolute>().is_err());
    }

    fn provenance(changes: &[(&str, Scope, serde_json::Value)]) -> Provenance {
        let mut provenance = Provenance::default();
        for (key, scope, value) in changes {
            provenance
                .changes
                .entry((*key).to_string())
                .or_default()
                .push((*scope, value.clone()));
        }
        provenance
    }

    #[test]
    fn the_most_specific_trusted_override_decides_the_approval_policy() {
        use serde_json::json;
        let p = provenance(&[
            ("areq-ledger.approval", Scope::User, json!("automatic")),
            (
                APPROVAL_OVERRIDE_KEY,
                Scope::User,
                json!([
                    { "repo": "infra", "approval": "judgement" },
                    { "repo": "infra", "path": "specs/Security/**", "approval": "manual" },
                    { "path": "specs/UX/*.md", "approval": "judgement" }
                ]),
            ),
        ]);
        // Repository and path beat the repository alone.
        assert_eq!(
            approval_for(&p, "infra", "specs/Security/Secrets.md"),
            "manual"
        );
        assert_eq!(approval_for(&p, "infra", "specs/Deploy.md"), "judgement");
        // A path-only table applies in every repository.
        assert_eq!(
            approval_for(&p, "agent-harbor", "specs/UX/Home.md"),
            "judgement"
        );
        // Nothing matches: the top-level key.
        assert_eq!(
            approval_for(&p, "agent-harbor", "specs/CLI.md"),
            "automatic"
        );
        // Nothing set: judgement.
        assert_eq!(
            approval_for(&Provenance::default(), "r", "specs/S.md"),
            DEFAULT_APPROVAL_POLICY
        );
    }

    #[test]
    fn a_repository_layer_cannot_raise_the_approval_policy() {
        use serde_json::json;
        let p = provenance(&[
            ("areq-ledger.approval", Scope::System, json!("manual")),
            ("areq-ledger.approval", Scope::Repo, json!("automatic")),
            (
                APPROVAL_OVERRIDE_KEY,
                Scope::RepoUser,
                json!([{ "approval": "automatic" }]),
            ),
        ]);
        assert_eq!(approval_for(&p, "agent-harbor", "specs/S.md"), "manual");
        // The environment variable is honoured for the top-level key.
        let env = provenance(&[
            ("areq-ledger.approval", Scope::User, json!("manual")),
            ("areq-ledger-approval", Scope::Env, json!("judgement")),
        ]);
        assert_eq!(approval_for(&env, "r", "specs/S.md"), "judgement");
        // Among equally specific trusted tables, the later wins.
        let later = provenance(&[(
            APPROVAL_OVERRIDE_KEY,
            Scope::User,
            json!([
                { "repo": "r", "approval": "manual" },
                { "repo": "r", "approval": "automatic" }
            ]),
        )]);
        assert_eq!(approval_for(&later, "r", "specs/S.md"), "automatic");
    }

    /// The workspace root's own file counts at its enrolled revision only:
    /// the tier the loader recorded for the layer it loaded decides, as for
    /// pins, not the scope.
    #[test]
    fn a_workspace_file_sets_the_approval_policy_only_at_its_enrolled_revision() {
        use serde_json::json;
        let raising = |tier: Option<ConfigScopeTier>| {
            let mut p = provenance(&[
                ("areq-ledger.approval", Scope::System, json!("manual")),
                (
                    "areq-ledger.approval",
                    Scope::WorkspaceFile,
                    json!("automatic"),
                ),
            ]);
            if let Some(tier) = tier {
                p.layer_tiers.insert(Scope::WorkspaceFile, tier);
            }
            p
        };
        let overriding = |tier: ConfigScopeTier| {
            let mut p = provenance(&[
                ("areq-ledger.approval", Scope::User, json!("manual")),
                (
                    APPROVAL_OVERRIDE_KEY,
                    Scope::WorkspaceFile,
                    json!([{ "repo": "r", "approval": "automatic" }]),
                ),
            ]);
            p.layer_tiers.insert(Scope::WorkspaceFile, tier);
            p
        };
        // At a revision nobody enrolled: neither the key nor an override
        // counts, and the system's `manual` stands.
        let unvouched = raising(Some(ConfigScopeTier::Untrusted));
        assert_eq!(approval_for(&unvouched, "r", "specs/S.md"), "manual");
        let unvouched = overriding(ConfigScopeTier::Untrusted);
        assert_eq!(approval_for(&unvouched, "r", "specs/S.md"), "manual");
        // No tier recorded: the scope's own tier, which is untrusted.
        assert_eq!(approval_for(&raising(None), "r", "specs/S.md"), "manual");
        // At its enrolled revision it is the workspace root's own file.
        let enrolled = raising(Some(ConfigScopeTier::Configured));
        assert_eq!(approval_for(&enrolled, "r", "specs/S.md"), "automatic");
        let enrolled = overriding(ConfigScopeTier::Configured);
        assert_eq!(approval_for(&enrolled, "r", "specs/S.md"), "automatic");
    }
}
