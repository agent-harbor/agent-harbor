// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's reading of a machine-wide section of the user's own
//! configuration ([`ah_config_types::host_section`]): the shared steps of
//! `[repository-fetcher]` ([`crate::repository_fetcher_config`]) and
//! `[badges]` ([`crate::badges_config`]).
//!
//! The configuration is the host's ([`crate::config::load_host_config`]: no
//! workspace or repository is detected from the working directory). A
//! system, managed or user file that does not load at all is an error, not
//! an absence: `config-core` drops such a layer whole, and running on what
//! is left would ignore what the user wrote there. A value another layer set
//! is ignored and logged with its scope, never its value.

use std::collections::BTreeSet;

use ah_config_types::host_section::{
    DAEMON_SCOPE_TAGS, HostSection, HostSectionLayer, IgnoredHostKey, ResolvedHostSection,
    resolve_host_section,
};
use anyhow::Context;

use crate::config::ConfigResult;

/// The section `T` of `config`'s layers (lowest precedence first) resolved
/// as the daemon reads it. A layer the daemon reads that failed to load is
/// an error (module documentation).
pub fn resolve<T: HostSection>(
    config: &ConfigResult,
) -> anyhow::Result<ResolvedHostSection<T::Settings>> {
    if let Some(error) = config
        .layer_errors
        .iter()
        .find(|error| DAEMON_SCOPE_TAGS.contains(&error.scope.policy_tag()))
    {
        // `LayerLoadError`'s `Display` names the file and the fault's key or
        // position, never a value from it.
        anyhow::bail!("{error}");
    }
    let layers = config
        .effective
        .layers()
        .iter()
        .filter_map(|view| {
            HostSectionLayer::<T>::from_layer_document(view.scope.clone(), &view.document)
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()
        .with_context(|| format!("reading the [{}] configuration", T::SECTION))?;
    resolve_host_section(&layers).map_err(|error| anyhow::anyhow!("{error}"))
}

/// Log every ignored value of section `T`, one warning per scope naming the
/// keys (never a value).
pub fn log_ignored<T: HostSection>(ignored: &[IgnoredHostKey]) {
    let scopes: BTreeSet<&str> = ignored.iter().map(|ignored| ignored.scope.as_str()).collect();
    for scope in scopes {
        let keys: Vec<&str> = ignored
            .iter()
            .filter(|ignored| ignored.scope == scope)
            .map(|ignored| ignored.key)
            .collect();
        tracing::warn!(
            scope,
            keys = ?keys,
            "ignoring [{}] values from a layer the daemon does not take them from (only the \
             system, managed and user configuration files)",
            T::SECTION
        );
    }
}
