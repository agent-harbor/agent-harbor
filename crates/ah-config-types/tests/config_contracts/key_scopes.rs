// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Contracts of `ah_config_types::key_scopes`: the `key scope:` text that
//! `ah config --explain` and `--explain-security` print for a key
//! (`specs/Configuration.md` § "Key scopes: daemon-wide and task-scoped keys":
//! "Daemon-wide keys a task may narrow (`host-narrowable`)" and "Reporting").

use ah_config_types::key_scopes::{KeyScope, Narrowing, entry_for};

/// A `host-narrowable` key's `key scope:` text states the narrowing direction
/// its declaration gives it, in the specification's words: the account-limits
/// probe switch may only be turned off (`false` wins), and the repository
/// fetcher's exclusion list may only add entries (a union).
/// `specs/Configuration.md` § "Daemon-wide keys a task may narrow
/// (`host-narrowable`)" (the table of `host-narrowable` keys and their
/// directions) and § "Reporting"; `Narrowing::describe` gives "the direction,
/// as the specification states it".
#[test]
fn a_narrowable_key_scope_states_its_narrowing_direction() {
    let mut log = crate::TestLog::new("a_narrowable_key_scope_states_its_narrowing_direction");
    let probe = entry_for("credentials.account-limits.probe.enabled");
    let exclusions = entry_for("repository-fetcher.exclude");
    let probe_scope = probe.describe();
    let exclusions_scope = exclusions.describe();
    log.record("probe entry", probe);
    log.record("probe key scope", &probe_scope);
    log.record("exclusions entry", exclusions);
    log.record("exclusions key scope", &exclusions_scope);

    // The directions the specification's table declares for these two keys.
    assert_eq!(
        (probe.scope, probe.narrowing),
        (KeyScope::HostNarrowable, Some(Narrowing::TurnOff)),
        "the probe switch is host-narrowable by turning it off"
    );
    assert_eq!(
        (exclusions.scope, exclusions.narrowing),
        (KeyScope::HostNarrowable, Some(Narrowing::AddExclusions)),
        "the fetcher's exclusions are host-narrowable by adding entries"
    );
    // The report states each direction.
    assert!(
        probe_scope.contains("off") && probe_scope.contains("false wins"),
        "the probe's key scope must say it may only be turned off: {probe_scope}"
    );
    assert!(
        exclusions_scope.contains("add entries") && exclusions_scope.contains("union"),
        "the exclusions' key scope must say they may only add entries: {exclusions_scope}"
    );
}
