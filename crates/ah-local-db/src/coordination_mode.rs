// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The explicit write-coordination mode of a deployment and the identity of
//! one replica in it — `specs/Durable-Execution-State-and-HA.md` § 10
//! (FHA-AREQ1, FHA-AREQ8), milestone FHA-M8 of
//! `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org` (gaps G5, G7),
//! pulling forward the typed selector of Durable-HA M14.
//!
//! Exactly one write model is active per deployment, chosen explicitly and
//! never inferred from the database URL:
//!
//! - [`CoordinationMode::SingleNode`], the default: one server owns the
//!   database. It owns every session and runs every background job itself.
//! - [`CoordinationMode::DbClaimed`]: several active-active replicas share
//!   one PostgreSQL database. Each owns the sessions it inserted
//!   ([`crate::SessionOwnerStore`]), holds a node lease in `server_nodes`
//!   (database time), and runs a singleton job only while it holds that
//!   job's lease.
//!
//! The actor-owned model of Durable-HA M11 is a per-shard opt-in under the
//! DB-claimed model (`PostgresShardCoordinator::enable_if_load_justifies`), not
//! a deployment mode, so it is not offered here.
//!
//! In [`CoordinationMode::DbClaimed`] the replica's identity is part of every
//! lease and ownership row, so it must be stable across restarts and distinct
//! between replicas: `AH_NODE_ID` and `AH_DEPLOYMENT_ID` are required and a
//! start without them is refused (G7). A single-node server keeps the
//! historical defaults (hostname plus PID, and `ah-local`).

use std::time::Duration;

/// The environment variable selecting the [`CoordinationMode`].
pub const COORDINATION_MODE_ENV: &str = "AH_COORDINATION_MODE";
/// The environment variable naming this replica.
pub const NODE_ID_ENV: &str = "AH_NODE_ID";
/// The environment variable naming the deployment the replicas form.
pub const DEPLOYMENT_ID_ENV: &str = "AH_DEPLOYMENT_ID";
/// The environment variable overriding [`DEFAULT_NODE_LEASE_TTL`], in seconds.
pub const NODE_LEASE_TTL_ENV: &str = "AH_NODE_LEASE_TTL_SECS";

/// The deployment id of a single-node server that names none.
pub const DEFAULT_DEPLOYMENT_ID: &str = "ah-local";

/// How long a replica's node lease (and each singleton lease it holds) lives
/// without renewal. A replica renews at a third of it, so one missed renewal
/// does not cost the lease, and a dead replica's work moves within this time.
pub const DEFAULT_NODE_LEASE_TTL: Duration = Duration::from_secs(30);

/// The write model of a deployment (Durable-HA M14's explicit selector).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CoordinationMode {
    /// One server owns the database.
    #[default]
    SingleNode,
    /// Active-active replicas on one PostgreSQL database, coordinated by
    /// database-claimed leases.
    DbClaimed,
}

impl CoordinationMode {
    /// The value [`COORDINATION_MODE_ENV`] takes for this mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SingleNode => "single-node",
            Self::DbClaimed => "db-claimed",
        }
    }

    /// Whether replicas share the database (and so must coordinate).
    pub fn is_multi_replica(self) -> bool {
        matches!(self, Self::DbClaimed)
    }
}

impl std::str::FromStr for CoordinationMode {
    type Err = ReplicaIdentityError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "" | "single-node" => Ok(Self::SingleNode),
            "db-claimed" => Ok(Self::DbClaimed),
            other => Err(ReplicaIdentityError::UnknownMode(other.to_string())),
        }
    }
}

/// A refusal to resolve the replica identity. Fatal at startup.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReplicaIdentityError {
    #[error(
        "{COORDINATION_MODE_ENV}={0:?} is not a coordination mode; use `single-node` (the \
         default) or `db-claimed`"
    )]
    UnknownMode(String),
    #[error(
        "{COORDINATION_MODE_ENV}=db-claimed requires {0}: each replica needs a stable identity \
         of its own, or a restart would look like a new replica and the old one's sessions and \
         leases would wait for its lease to expire"
    )]
    MissingIdentity(&'static str),
    #[error("{NODE_LEASE_TTL_ENV}={0:?} must be a whole number of seconds, at least 3")]
    BadLeaseTtl(String),
}

/// Who this replica is, and how it coordinates with its peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplicaIdentity {
    pub mode: CoordinationMode,
    /// Stable across restarts and distinct between replicas in
    /// [`CoordinationMode::DbClaimed`]; hostname plus PID otherwise.
    pub node_id: String,
    pub deployment_id: String,
    /// The node lease's lifetime ([`DEFAULT_NODE_LEASE_TTL`] by default).
    pub node_lease_ttl: Duration,
}

impl ReplicaIdentity {
    /// Resolve from an environment lookup (injectable, so tests need not touch
    /// the process environment). `default_node_id` is called only when a
    /// single-node server names no node.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
        default_node_id: impl FnOnce() -> String,
    ) -> Result<Self, ReplicaIdentityError> {
        let set = |name: &str| lookup(name).map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let mode: CoordinationMode = set(COORDINATION_MODE_ENV).unwrap_or_default().parse()?;
        let node_lease_ttl = match set(NODE_LEASE_TTL_ENV) {
            None => DEFAULT_NODE_LEASE_TTL,
            Some(raw) => match raw.parse::<u64>() {
                Ok(secs) if secs >= 3 => Duration::from_secs(secs),
                _ => return Err(ReplicaIdentityError::BadLeaseTtl(raw)),
            },
        };
        let (node_id, deployment_id) = if mode.is_multi_replica() {
            (
                set(NODE_ID_ENV).ok_or(ReplicaIdentityError::MissingIdentity(NODE_ID_ENV))?,
                set(DEPLOYMENT_ID_ENV)
                    .ok_or(ReplicaIdentityError::MissingIdentity(DEPLOYMENT_ID_ENV))?,
            )
        } else {
            (
                set(NODE_ID_ENV).unwrap_or_else(default_node_id),
                set(DEPLOYMENT_ID_ENV).unwrap_or_else(|| DEFAULT_DEPLOYMENT_ID.to_string()),
            )
        };
        Ok(Self {
            mode,
            node_id,
            deployment_id,
            node_lease_ttl,
        })
    }

    /// The node lease's lifetime in whole seconds, as the lease stores take it.
    pub fn node_lease_ttl_secs(&self) -> i64 {
        i64::try_from(self.node_lease_ttl.as_secs()).unwrap_or(i64::MAX)
    }

    /// How often a holder renews its node and singleton leases: a third of
    /// the lifetime, so one missed renewal does not lose them.
    pub fn renew_interval(&self) -> Duration {
        self.node_lease_ttl / 3
    }

    /// The node id recorded as the owner of the sessions this replica
    /// inserts: `Some` only when replicas share the database.
    pub fn session_owner(&self) -> Option<String> {
        self.mode.is_multi_replica().then(|| self.node_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn resolve(vars: &[(&str, &str)]) -> Result<ReplicaIdentity, ReplicaIdentityError> {
        let vars: HashMap<String, String> =
            vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        ReplicaIdentity::from_lookup(|name| vars.get(name).cloned(), || "host-42".to_string())
    }

    /// Fails if an unconfigured server stops being a single node with the
    /// historical defaults.
    #[test]
    fn an_unconfigured_server_is_a_single_node_with_the_historical_defaults() {
        let identity = resolve(&[]).unwrap();
        assert_eq!(identity.mode, CoordinationMode::SingleNode);
        assert_eq!(identity.node_id, "host-42");
        assert_eq!(identity.deployment_id, "ah-local");
        assert_eq!(identity.node_lease_ttl, DEFAULT_NODE_LEASE_TTL);
        assert_eq!(identity.session_owner(), None);
    }

    /// Fails if a replica starts in multi-replica mode without a stable node
    /// id or deployment id (G7).
    #[test]
    fn multi_replica_mode_requires_node_and_deployment_ids() {
        assert_eq!(
            resolve(&[(COORDINATION_MODE_ENV, "db-claimed")]),
            Err(ReplicaIdentityError::MissingIdentity(NODE_ID_ENV))
        );
        assert_eq!(
            resolve(&[(COORDINATION_MODE_ENV, "db-claimed"), (NODE_ID_ENV, "a")]),
            Err(ReplicaIdentityError::MissingIdentity(DEPLOYMENT_ID_ENV))
        );
        assert_eq!(
            resolve(&[
                (COORDINATION_MODE_ENV, "db-claimed"),
                (NODE_ID_ENV, "  "),
                (DEPLOYMENT_ID_ENV, "d")
            ]),
            Err(ReplicaIdentityError::MissingIdentity(NODE_ID_ENV)),
            "a blank id is no id"
        );
        let identity = resolve(&[
            (COORDINATION_MODE_ENV, "db-claimed"),
            (NODE_ID_ENV, "a"),
            (DEPLOYMENT_ID_ENV, "d"),
            (NODE_LEASE_TTL_ENV, "9"),
        ])
        .unwrap();
        assert_eq!(identity.node_id, "a");
        assert_eq!(identity.deployment_id, "d");
        assert_eq!(identity.session_owner().as_deref(), Some("a"));
        assert_eq!(identity.renew_interval(), Duration::from_secs(3));
    }

    /// Fails if a misspelt mode or lease lifetime is silently ignored.
    #[test]
    fn an_unknown_mode_or_lease_lifetime_is_refused() {
        assert!(matches!(
            resolve(&[(COORDINATION_MODE_ENV, "actor-owned")]),
            Err(ReplicaIdentityError::UnknownMode(_))
        ));
        assert!(matches!(
            resolve(&[(NODE_LEASE_TTL_ENV, "1")]),
            Err(ReplicaIdentityError::BadLeaseTtl(_))
        ));
        assert!(matches!(
            resolve(&[(NODE_LEASE_TTL_ENV, "soon")]),
            Err(ReplicaIdentityError::BadLeaseTtl(_))
        ));
    }
}
