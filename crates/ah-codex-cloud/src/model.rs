// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The wire types of `/v1/environment-configs` (spec § Environment
//! operations).
//!
//! The shapes follow the `chatgpt.com/codex` web app's own request schemas and
//! the answers observed on 2026-12-16 (milestone CODEX-M1 notes). Read types
//! are lenient: unknown fields are ignored, and a network policy of an unknown
//! type reads as [`NetworkPolicy::Other`], so a new server field never breaks
//! a read. Request types serialize only the fields that are set, because the
//! draft endpoint keeps every field a request leaves out.

use serde::{Deserialize, Serialize};

/// Which configurations a list returns: the user's own or the workspace's
/// shared ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListScope {
    /// Configurations the user owns.
    User,
    /// Configurations shared with the workspace.
    Workspace,
}

impl ListScope {
    /// The `scope` query value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Workspace => "workspace",
        }
    }
}

/// Who can use a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareSettings {
    /// Only its owner.
    Private,
    /// Everyone in the ChatGPT workspace.
    Workspace,
}

/// One repository checked out in the environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    /// `github-<numeric repository id>` (or the bare numeric id).
    pub repository_id: String,
    /// The branch or ref checked out.
    #[serde(rename = "ref")]
    pub git_ref: String,
    /// The directory under the workspace it is checked out in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mount_path: Option<String>,
    /// The account's GitHub link to read it through, when not the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_link_id: Option<String>,
}

/// One host a restricted network policy allows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressRule {
    /// The host name.
    pub host: String,
}

/// The agent's network access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum NetworkPolicy {
    /// No egress.
    Disabled,
    /// Any host.
    Unrestricted,
    /// Only the listed hosts (and the presets, such as `package_managers`).
    Restricted {
        /// Named host sets.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        presets: Vec<String>,
        /// The allowed hosts.
        egress_rules: Vec<EgressRule>,
    },
    /// A type this client does not know; read only, never written.
    #[serde(other)]
    Other,
}

/// The settings a create writes (the web app's create schema).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EnvironmentSettings {
    /// The configuration's name.
    pub name: String,
    /// Its description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The repositories checked out.
    pub repositories: Vec<Repository>,
    /// The install script (stored; Codex runs it only in the web app's
    /// onboarding thread).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_script: Option<String>,
    /// The agent's working directory (absolute).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// The network policy.
    pub network_policy: NetworkPolicy,
    /// Who can use it.
    pub share_settings: ShareSettings,
}

/// The versioned settings an edit changes. A field left `None` keeps its
/// value; [`SettingsChange::is_empty`] is true when nothing changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct SettingsChange {
    /// Replaces the repository list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<Repository>>,
    /// Replaces the install script.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub install_script: Option<String>,
    /// Replaces the working directory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Replaces the network policy.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_policy: Option<NetworkPolicy>,
}

impl SettingsChange {
    /// Whether the change sets nothing.
    pub fn is_empty(&self) -> bool {
        self.repositories.is_none()
            && self.install_script.is_none()
            && self.cwd.is_none()
            && self.network_policy.is_none()
    }
}

/// The unversioned fields: edited in place, no publication.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MetadataChange {
    /// Replaces the name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Replaces the description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Replaces the sharing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub share_settings: Option<ShareSettings>,
}

impl MetadataChange {
    /// Whether the change sets nothing.
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.description.is_none() && self.share_settings.is_none()
    }
}

/// What an update changes: unversioned fields and versioned settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EnvironmentUpdate {
    /// Name, description, sharing.
    pub metadata: MetadataChange,
    /// The settings a published version carries.
    pub settings: SettingsChange,
}

/// A configuration's unpublished draft.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct EnvironmentDraft {
    /// The draft id.
    pub id: String,
    /// The version it was written on.
    pub base_version_id: String,
    /// The draft's revision, the `expected_revision` of its approve.
    pub revision: u64,
    /// Its repositories.
    #[serde(default)]
    pub repositories: Vec<Repository>,
    /// Its install script.
    #[serde(default)]
    pub install_script: Option<String>,
    /// Its working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Its network policy.
    pub network_policy: Option<NetworkPolicy>,
}

/// A configuration as `GET /v1/environment-configs/{id}` and the writes
/// answer it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct EnvironmentConfig {
    /// `<uuid>~asenvcfg_<hex>`.
    pub id: String,
    /// The name.
    pub name: String,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// Whether the caller owns it.
    #[serde(default)]
    pub is_owner: Option<bool>,
    /// The published repositories.
    #[serde(default)]
    pub repositories: Vec<Repository>,
    /// The published install script.
    #[serde(default)]
    pub install_script: Option<String>,
    /// The published working directory.
    #[serde(default)]
    pub cwd: Option<String>,
    /// The published network policy.
    pub network_policy: Option<NetworkPolicy>,
    /// Who can use it.
    pub share_settings: Option<ShareSettings>,
    /// The current version, `<uuid>~cecfgver_<hex>`.
    pub version_id: String,
    /// The current version's revision; selectable from 2.
    #[serde(default)]
    pub version_revision: Option<u64>,
    /// `ready`, `pending` or `failed`.
    pub status: String,
    /// The newest version that is ready.
    #[serde(default)]
    pub latest_ready_version_id: Option<String>,
    /// The unpublished draft, if any.
    #[serde(default)]
    pub draft: Option<EnvironmentDraft>,
}

impl EnvironmentConfig {
    /// Whether the configuration holds a draft whose settings differ from
    /// the published ones.
    pub fn has_divergent_draft(&self) -> bool {
        self.draft.as_ref().is_some_and(|d| {
            d.repositories != self.repositories
                || d.install_script != self.install_script
                || d.cwd != self.cwd
                || d.network_policy != self.network_policy
        })
    }

    /// Whether `codex exec --cloud --env` can select it: revision 2 or later
    /// and its current version ready.
    pub fn is_selectable(&self) -> bool {
        self.version_revision.is_some_and(|r| r >= 2)
            && self.status == "ready"
            && self.latest_ready_version_id.as_deref() == Some(self.version_id.as_str())
    }
}

/// One entry of a list page.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct EnvironmentSummary {
    /// The configuration id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// Whether the caller owns it.
    #[serde(default)]
    pub is_owner: Option<bool>,
    /// Who can use it.
    pub share_settings: Option<ShareSettings>,
    /// The current version.
    pub version_id: String,
    /// The current version's revision.
    #[serde(default)]
    pub version_revision: Option<u64>,
}

/// A list page.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct ListPage {
    pub data: Vec<EnvironmentSummary>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_an_observed_answer_and_ignores_unknown_fields() {
        // Shape of the approve answer observed on 2026-12-16 (ids shortened).
        let json = r#"{"provider_metadata":{},"id":"u~asenvcfg_1","name":"probe",
          "description":"d","is_owner":true,"provider":"caas","repositories":[],
          "install_script":"echo","cwd":"/workspace","portals":{"ssh":true},
          "network_policy":{"type":"disabled"},"secrets":[],"outbound_identity_requirements":[],
          "share_settings":"private","version_id":"u~cecfgver_2","version_revision":2,
          "vpn_connection_id":null,"status":"ready","latest_ready_version_id":"u~cecfgver_2"}"#;
        let c: EnvironmentConfig = serde_json::from_str(json).unwrap();
        assert!(c.is_selectable());
        assert!(!c.has_divergent_draft());
        assert_eq!(c.network_policy, Some(NetworkPolicy::Disabled));
    }

    #[test]
    fn an_unknown_network_policy_reads_as_other() {
        let p: NetworkPolicy = serde_json::from_str(r#"{"type":"zero_trust","x":1}"#).unwrap();
        assert_eq!(p, NetworkPolicy::Other);
        let p: NetworkPolicy = serde_json::from_str(
            r#"{"type":"restricted","egress_rules":[{"host":"a.b"}],"preset_egress_rules":[]}"#,
        )
        .unwrap();
        assert_eq!(
            p,
            NetworkPolicy::Restricted {
                presets: vec![],
                egress_rules: vec![EgressRule { host: "a.b".into() }]
            }
        );
    }

    #[test]
    fn a_change_serializes_only_what_it_sets() {
        let change = SettingsChange {
            install_script: Some("x".into()),
            ..Default::default()
        };
        assert_eq!(
            serde_json::to_value(&change).unwrap(),
            serde_json::json!({"install_script": "x"})
        );
        assert!(SettingsChange::default().is_empty());
    }

    #[test]
    fn a_revision_one_config_is_not_selectable() {
        let c = EnvironmentConfig {
            id: "i".into(),
            name: "n".into(),
            description: None,
            is_owner: None,
            repositories: vec![],
            install_script: None,
            cwd: None,
            network_policy: None,
            share_settings: None,
            version_id: "v".into(),
            version_revision: Some(1),
            status: "ready".into(),
            latest_ready_version_id: Some("v".into()),
            draft: None,
        };
        assert!(!c.is_selectable());
    }
}
