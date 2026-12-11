// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The write-coordination mode of a deployment and the identity of one replica
//! in it (`specs/Durable-Execution-State-and-HA.md` § 10, FHA-AREQ1 and
//! FHA-AREQ8; milestone FHA-M8), through the public [`CoordinationMode`] and
//! [`ReplicaIdentity`] API. The module's own unit tests cover the refusals of
//! a multi-replica start without identities; these cover the spelling of the
//! modes, the bounds of the lease lifetime and what a replica derives from it.
//!
//! # Mocks
//!
//! None: the environment lookup is injected, so no test touches the process
//! environment.

#[path = "support/test_log.rs"]
mod test_log;

use std::collections::HashMap;
use std::time::Duration;

use ah_local_db::coordination_mode::{
    COORDINATION_MODE_ENV, DEFAULT_DEPLOYMENT_ID, DEFAULT_NODE_LEASE_TTL, DEPLOYMENT_ID_ENV,
    NODE_ID_ENV, NODE_LEASE_TTL_ENV,
};
use ah_local_db::{CoordinationMode, ReplicaIdentity, ReplicaIdentityError};
use test_log::TestLog;

fn resolve(vars: &[(&str, &str)]) -> Result<ReplicaIdentity, ReplicaIdentityError> {
    let vars: HashMap<String, String> =
        vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    ReplicaIdentity::from_lookup(|name| vars.get(name).cloned(), || "host-42".to_string())
}

fn db_claimed(extra: &[(&str, &str)]) -> Result<ReplicaIdentity, ReplicaIdentityError> {
    let mut vars = vec![
        (COORDINATION_MODE_ENV, "db-claimed"),
        (NODE_ID_ENV, "node-a"),
        (DEPLOYMENT_ID_ENV, "deploy-1"),
    ];
    vars.extend_from_slice(extra);
    resolve(&vars)
}

/// Fails if a mode's spelling stops being the value `AH_COORDINATION_MODE`
/// takes for it, or if the parser stops accepting what `as_str` prints (with
/// surrounding whitespace, as an environment file may leave it).
#[test]
fn each_mode_parses_from_its_own_spelling() {
    let mut log = TestLog::new("coordination_mode_spelling");
    for (mode, spelling) in [
        (CoordinationMode::SingleNode, "single-node"),
        (CoordinationMode::DbClaimed, "db-claimed"),
    ] {
        log.record(format!("{mode:?} -> {:?}", mode.as_str()));
        assert_eq!(mode.as_str(), spelling);
        assert_eq!(spelling.parse::<CoordinationMode>(), Ok(mode));
        assert_eq!(
            format!("  {spelling}\n").parse::<CoordinationMode>(),
            Ok(mode)
        );
        let identity = db_claimed(&[(COORDINATION_MODE_ENV, mode.as_str())])
            .expect("a mode named by its spelling resolves");
        assert_eq!(identity.mode, mode);
    }
    assert_eq!(
        "".parse::<CoordinationMode>(),
        Ok(CoordinationMode::SingleNode)
    );
    assert_eq!(CoordinationMode::default(), CoordinationMode::SingleNode);
    assert_eq!(
        "DB-CLAIMED".parse::<CoordinationMode>(),
        Err(ReplicaIdentityError::UnknownMode("DB-CLAIMED".to_string()))
    );
}

/// Fails if the lease lifetime's lower bound moves: three seconds is the
/// shortest lifetime a replica may run with, two is refused.
#[test]
fn the_shortest_lease_lifetime_is_three_seconds() {
    let mut log = TestLog::new("coordination_mode_lease_bound");
    let identity = db_claimed(&[(NODE_LEASE_TTL_ENV, "3")]).expect("three seconds is allowed");
    log.record(format!("three seconds: {identity:?}"));
    assert_eq!(identity.node_lease_ttl, Duration::from_secs(3));
    assert_eq!(identity.renew_interval(), Duration::from_secs(1));
    assert_eq!(
        db_claimed(&[(NODE_LEASE_TTL_ENV, "2")]),
        Err(ReplicaIdentityError::BadLeaseTtl("2".to_string()))
    );
    assert_eq!(
        db_claimed(&[(NODE_LEASE_TTL_ENV, "-5")]),
        Err(ReplicaIdentityError::BadLeaseTtl("-5".to_string()))
    );
}

/// Fails if the lifetime handed to the lease stores (whole seconds) or the
/// renewal interval (a third of the lifetime) stops following the resolved
/// lifetime, the default one included.
#[test]
fn lease_seconds_and_renewal_follow_the_lifetime() {
    let mut log = TestLog::new("coordination_mode_lease_derivations");
    let default = resolve(&[]).expect("single node");
    log.record(format!("default: {default:?}"));
    assert_eq!(default.node_lease_ttl, DEFAULT_NODE_LEASE_TTL);
    assert_eq!(
        default.node_lease_ttl_secs(),
        i64::try_from(DEFAULT_NODE_LEASE_TTL.as_secs()).expect("fits")
    );
    assert_eq!(default.renew_interval(), DEFAULT_NODE_LEASE_TTL / 3);

    let custom = db_claimed(&[(NODE_LEASE_TTL_ENV, " 45 ")]).expect("45 seconds");
    log.record(format!("45 seconds: {custom:?}"));
    assert_eq!(custom.node_lease_ttl_secs(), 45);
    assert_eq!(custom.renew_interval(), Duration::from_secs(15));

    // A lifetime beyond i64 seconds saturates rather than wrapping negative.
    let huge = ReplicaIdentity {
        node_lease_ttl: Duration::from_secs(u64::MAX),
        ..custom
    };
    assert_eq!(huge.node_lease_ttl_secs(), i64::MAX);
}

/// Fails if a single-node server stops honouring identities it is given, or
/// starts recording a session owner, which only a shared database needs.
#[test]
fn a_single_node_keeps_given_identities_and_records_no_session_owner() {
    let mut log = TestLog::new("coordination_mode_single_node_identity");
    let identity = resolve(&[
        (COORDINATION_MODE_ENV, "single-node"),
        (NODE_ID_ENV, "node-z"),
        (DEPLOYMENT_ID_ENV, "deploy-z"),
    ])
    .expect("single node");
    log.record(format!("named single node: {identity:?}"));
    assert_eq!(identity.mode, CoordinationMode::SingleNode);
    assert!(!identity.mode.is_multi_replica());
    assert_eq!(identity.node_id, "node-z");
    assert_eq!(identity.deployment_id, "deploy-z");
    assert_eq!(identity.session_owner(), None);

    let defaults = resolve(&[(DEPLOYMENT_ID_ENV, "   ")]).expect("single node");
    assert_eq!(defaults.node_id, "host-42");
    assert_eq!(
        defaults.deployment_id, DEFAULT_DEPLOYMENT_ID,
        "a blank id is no id"
    );

    let shared = db_claimed(&[]).expect("db-claimed");
    assert!(shared.mode.is_multi_replica());
    assert_eq!(shared.session_owner(), Some("node-a".to_string()));
}
