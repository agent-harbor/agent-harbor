// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What an AH-managed home's native credential file holds, against the
//! stored account it was projected from: whether a credential found there
//! may replace the stored one ([`AgentStartArgs::credential_shapes_compatible`]),
//! and the agents whose file is a document of its own rather than the stored
//! payload.
//!
//! Muse Code (`specs/Credential-Automation.md` CRED-AREQ14 and § Muse Code: an
//! API key and a Meta-account login; SAC-M15) is the one such agent. A stored
//! `muse` account is Muse's `providers.meta` entry
//! ([`ah_credentials::muse_login`]), while Muse's file credential backend reads
//! a whole document, `$XDG_CONFIG_HOME/muse/auth.json`. The adapter launches
//! Muse with `XDG_CONFIG_HOME=<HOME>/.config` and `TBH_CREDENTIAL_BACKEND=file`
//! (`ah_agents::muse::credential_paths`), so the projection writes
//! [`MUSE_CREDENTIAL_PATH`], wrapped, and the managed-home freshness rules
//! re-import the entry Muse rewrote after minting its key, unwrapped.
//!
//! The operator's own Muse login is an import source only
//! (`ah credentials import muse`, `specs/3rd-Party-Agents/Muse.md`
//! § Credentials): a launch never reads, copies or refreshes it, so
//! `ah agent start` lists no host-side candidate path for Muse.

use std::path::Path;

use ah_agents::AgentLaunchConfig;
use ah_credentials::muse_login;
use ah_domain_types::AgentSoftware;
use serde_json::Value;

use super::AgentStartArgs;

/// Muse's credential file relative to an AH-managed home.
pub(super) const MUSE_CREDENTIAL_PATH: &str = ".config/muse/auth.json";

impl AgentStartArgs {
    pub(super) fn credential_shapes_compatible(
        agent: AgentSoftware,
        registry_credentials: &serde_json::Value,
        agent_home_credentials: &serde_json::Value,
    ) -> bool {
        match (
            ah_credentials::provider_headers::credential_info_from_stored(
                agent,
                registry_credentials,
            ),
            ah_credentials::provider_headers::credential_info_from_stored(
                agent,
                agent_home_credentials,
            ),
        ) {
            (
                Some((registry_provider, registry_credential)),
                Some((home_provider, home_credential)),
            ) => Self::proxy_alternate_is_compatible(
                registry_provider,
                registry_credential.auth_mode,
                home_provider,
                home_credential.auth_mode,
            ),
            // A Muse API-key account never takes a Meta-account login from its
            // home, nor the reverse: the two are different credentials.
            (None, None) if agent == AgentSoftware::Muse => {
                let registry_shape = muse_login::shape_of(registry_credentials);
                registry_shape.is_some()
                    && registry_shape == muse_login::shape_of(agent_home_credentials)
            }
            // For agents whose stored credential shape is not proxy-compatible,
            // fall back to the projection marker and mtime rules. This preserves
            // agent-native refreshes without pretending the proxy can use them.
            (None, None) => true,
            _ => false,
        }
    }

    /// The contents of `agent`'s credential file in an AH-managed home for
    /// `stored`, a stored account's credential, when that file is not the
    /// stored payload itself: Muse's `auth.json` holds the stored entry under
    /// `providers.meta` ([`muse_login::auth_file_from_meta_entry`]). `None`
    /// for every other agent, whose file is the stored payload (or is shaped
    /// by the launch's own per-agent rules).
    pub(super) fn agent_home_file_from_stored(
        agent: AgentSoftware,
        stored: &Value,
    ) -> Option<Value> {
        (agent == AgentSoftware::Muse).then(|| muse_login::auth_file_from_meta_entry(stored))
    }

    /// The stored-payload form of `file`, `agent`'s credential file read
    /// from an AH-managed home at `path`: the inverse of
    /// [`Self::agent_home_file_from_stored`]. `None` (logged) when the file
    /// holds no credential of the stored kind (Muse logged out there, or a
    /// document of another `schema_version`), so it is never re-imported.
    pub(super) fn stored_from_agent_home_file(
        agent: AgentSoftware,
        file: Value,
        path: &Path,
    ) -> Option<Value> {
        if agent != AgentSoftware::Muse {
            return Some(file);
        }
        let stored = muse_login::meta_entry_from_auth_file(&file).ok();
        if stored.is_none() {
            tracing::warn!(
                agent = ?agent,
                path = %path.display(),
                "Ignoring agent-home credential file that holds no stored-kind credential"
            );
        }
        stored
    }
}

/// `config` for a launch of `agent` with a projected account: for Muse, an
/// inherited `META_API_KEY` is blanked. Muse always prefers the variable to
/// its stored credential, so an inherited key would replace the projected
/// account; Muse treats an empty value as unset (measured with Muse 1.4.15),
/// and the adapter applies the launch environment after the inherited one. A
/// key configured for this launch (`config.api_key`) still wins, as it does
/// for every agent.
pub(super) fn mask_inherited_api_key(
    agent: AgentSoftware,
    config: AgentLaunchConfig,
) -> AgentLaunchConfig {
    if agent == AgentSoftware::Muse && config.api_key.is_none() {
        return config.env(ah_agents::muse::META_API_KEY, "");
    }
    config
}
