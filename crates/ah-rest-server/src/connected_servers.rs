// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workstation's connected-servers catalog (`[servers.<name>]`) as the REST
//! stack sees it: where it is read from, and who is told when the `servers`
//! config-reload subsystem re-reads it (`specs/Remote-Mode.md` §3.1).
//!
//! The REST stack does not own the daemon's upstream connections. The resident
//! daemon's connection pool (`ah_server::server_pool`, Federated-Remote-Daemon
//! M1) does, and it lives in a crate that depends on this one, so the reload
//! handler reaches it through [`ServersCatalogObserver`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use ah_config_types::server::ServerEntry;

/// The config file the connected-servers catalog is read from:
/// `AH_SERVERS_CONFIG` when set (used by tests and non-standard deployments),
/// else the standard user-scope config file discovered by `config_core`.
///
/// The daemon's startup and the `servers` config-reload subsystem both call
/// this, so they always read the same file.
pub fn servers_config_path() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_SERVERS_CONFIG") {
        return PathBuf::from(path);
    }
    config_core::paths::discover_paths(None).user
}

/// Told the catalog's new contents whenever the `servers` config-reload
/// subsystem re-reads it (`ah servers add|remove`, or a hand edit followed by
/// a reload). Implemented by the daemon's upstream connection pool, which
/// connects to added or enabled entries and disconnects from removed or
/// disabled ones.
///
/// `catalog` holds every entry, enabled or not, already validated by the
/// reload. Implementations must not block: the call runs on the reload
/// request's task.
pub trait ServersCatalogObserver: Send + Sync {
    fn servers_catalog_changed(&self, catalog: &BTreeMap<String, ServerEntry>);
}
