// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one resolution of a process's node and deployment id —
//! `specs/CLI/server.md` § "ENVIRONMENT (hub replicas)", milestone FHA-M8 gap
//! G7 of `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`.
//!
//! Every part of the server that names its node or its deployment (the
//! executor gateway's ownership, the reconcilers, cloud-VM sandbox jobs, ZFS
//! workspace ownership records) resolves the id here, so the rule is in one
//! place: in `db-claimed` mode the id is the configured one or an error,
//! never a default. A replica that ran under `<hostname>-<pid>` or `ah-local`
//! would look like a new node to its peers, and its leases and ownership rows
//! would not be its own after a restart.
//!
//! A single-node server keeps the historical defaults. The server refuses to
//! start in `db-claimed` mode without both ids before anything reads them
//! (`ah_local_db::ReplicaIdentity::from_lookup`), so in a running replica the
//! process-environment readers below never see the missing case.
//!
//! This crate is the lowest one every consumer depends on, so the names live
//! here and `ah_local_db::coordination_mode` re-exports them.

/// The environment variable selecting the coordination mode.
pub const COORDINATION_MODE_ENV: &str = "AH_COORDINATION_MODE";
/// The [`COORDINATION_MODE_ENV`] value of active-active replicas.
pub const DB_CLAIMED: &str = "db-claimed";
/// The environment variable naming this replica.
pub const NODE_ID_ENV: &str = "AH_NODE_ID";
/// The environment variable naming the deployment the replicas form.
pub const DEPLOYMENT_ID_ENV: &str = "AH_DEPLOYMENT_ID";
/// The deployment id of a single-node server that names none.
pub const DEFAULT_DEPLOYMENT_ID: &str = "ah-local";
/// The environment variable naming the URL a replica's peers reach its
/// internal listener at (FHA-M9 G2).
pub const INTERNAL_URL_ENV: &str = "AH_INTERNAL_URL";

/// An id `db-claimed` mode requires and the environment does not carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissingReplicaId {
    /// The environment variable that is unset or empty.
    pub variable: &'static str,
}

impl std::fmt::Display for MissingReplicaId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{COORDINATION_MODE_ENV}={DB_CLAIMED} requires {}; a replica never falls back to a \
             default id",
            self.variable
        )
    }
}

impl std::error::Error for MissingReplicaId {}

/// The trimmed, non-empty value of `name`.
fn configured(lookup: &impl Fn(&str) -> Option<String>, name: &str) -> Option<String> {
    lookup(name)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Whether the lookup selects `db-claimed` coordination. Any other value,
/// including an invalid one, is not `db-claimed` here: the server's own
/// resolution refuses an invalid mode at start.
pub fn is_db_claimed(lookup: impl Fn(&str) -> Option<String>) -> bool {
    configured(&lookup, COORDINATION_MODE_ENV).as_deref() == Some(DB_CLAIMED)
}

/// This process's deployment id: the configured one, else
/// [`DEFAULT_DEPLOYMENT_ID`] on a single node. In `db-claimed` mode a missing
/// id is an error, never the default.
pub fn deployment_id(lookup: impl Fn(&str) -> Option<String>) -> Result<String, MissingReplicaId> {
    resolve(&lookup, DEPLOYMENT_ID_ENV, || {
        DEFAULT_DEPLOYMENT_ID.to_string()
    })
}

/// This process's node id: the configured one, else `single_node_default()`
/// on a single node (hostname plus PID by convention). In `db-claimed` mode a
/// missing id is an error, and `single_node_default` is never called.
pub fn node_id(
    lookup: impl Fn(&str) -> Option<String>,
    single_node_default: impl FnOnce() -> String,
) -> Result<String, MissingReplicaId> {
    resolve(&lookup, NODE_ID_ENV, single_node_default)
}

fn resolve(
    lookup: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
    single_node_default: impl FnOnce() -> String,
) -> Result<String, MissingReplicaId> {
    match configured(lookup, variable) {
        Some(id) => Ok(id),
        None if configured(lookup, COORDINATION_MODE_ENV).as_deref() == Some(DB_CLAIMED) => {
            Err(MissingReplicaId { variable })
        }
        None => Ok(single_node_default()),
    }
}

/// [`deployment_id`] of the process environment, for the readers whose
/// callers take a plain id. A replica refused to start without the id, so the
/// error case is a process that selects `db-claimed` but is not a started
/// server (a misconfigured tool). It gets an empty id rather than
/// `ah-local`, so nothing it records is taken for the single-node
/// deployment's: the GC readers match no owner on it, but a writer would
/// record rows nobody owns, so each such call logs a warning naming the
/// missing variable.
pub fn deployment_id_from_env() -> String {
    deployment_id(|name| std::env::var(name).ok()).unwrap_or_else(warn_missing)
}

/// [`node_id`] of the process environment, for the readers whose callers take
/// a plain id; the missing case is handled as in [`deployment_id_from_env`].
pub fn node_id_from_env(single_node_default: impl FnOnce() -> String) -> String {
    node_id(|name| std::env::var(name).ok(), single_node_default).unwrap_or_else(warn_missing)
}

/// The empty id of a `db-claimed` process missing `missing.variable`, made
/// visible.
fn warn_missing(missing: MissingReplicaId) -> String {
    tracing::warn!(
        variable = missing.variable,
        "{missing}; this process uses an empty id, so anything it records is owned by no \
         deployment or node"
    );
    String::new()
}

/// The endpoint this process records for its node in `server_nodes`: in
/// `db-claimed` mode the internal URL its peers forward requests to (every
/// registration of the node writes the same one, so a peer reads the right
/// address whichever wrote last), else `single_node_default`.
pub fn node_endpoint(single_node_default: &str) -> String {
    let lookup = |name: &str| std::env::var(name).ok();
    match (is_db_claimed(lookup), configured(&lookup, INTERNAL_URL_ENV)) {
        (true, Some(url)) => url,
        _ => single_node_default.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> =
            pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn db_claimed_never_yields_a_default_id() {
        // Neither id set, or set to whitespace: an error naming the variable,
        // and the hostname-pid default is never even computed.
        for blank in [
            &[(COORDINATION_MODE_ENV, DB_CLAIMED)][..],
            &[
                (COORDINATION_MODE_ENV, DB_CLAIMED),
                (NODE_ID_ENV, "  "),
                (DEPLOYMENT_ID_ENV, ""),
            ],
        ] {
            let lookup = env(blank);
            assert_eq!(
                deployment_id(&lookup),
                Err(MissingReplicaId {
                    variable: DEPLOYMENT_ID_ENV
                })
            );
            assert_eq!(
                node_id(&lookup, || panic!("a db-claimed node id never defaults")),
                Err(MissingReplicaId {
                    variable: NODE_ID_ENV
                })
            );
        }
        let lookup = env(&[
            (COORDINATION_MODE_ENV, " db-claimed "),
            (NODE_ID_ENV, "hub-a"),
            (DEPLOYMENT_ID_ENV, "prod"),
        ]);
        assert_eq!(deployment_id(&lookup).as_deref(), Ok("prod"));
        assert_eq!(
            node_id(&lookup, || panic!("configured")).as_deref(),
            Ok("hub-a")
        );
    }

    #[test]
    fn a_single_node_keeps_the_historical_defaults() {
        for mode in [&[][..], &[(COORDINATION_MODE_ENV, "single-node")][..]] {
            let lookup = env(mode);
            assert_eq!(deployment_id(&lookup).as_deref(), Ok(DEFAULT_DEPLOYMENT_ID));
            assert_eq!(
                node_id(&lookup, || "host-42".to_string()).as_deref(),
                Ok("host-42")
            );
            assert!(!is_db_claimed(&lookup));
        }
        let lookup = env(&[(DEPLOYMENT_ID_ENV, "lab"), (NODE_ID_ENV, "n1")]);
        assert_eq!(deployment_id(&lookup).as_deref(), Ok("lab"));
        assert_eq!(node_id(&lookup, || unreachable!()).as_deref(), Ok("n1"));
    }
}
