// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted `[plugin-host]` policy: schema, defaults, hard bounds and the
//! tighten-never-widen merge.

mod support;

use std::time::Duration;

use ah_plugin_host::{
    Knob, PluginHostPolicy, PluginHostPolicyConfig, PolicyError, RestartPolicy, Tighter,
};
use support::*;

/// The documented table (`specs/Plugin-Framework.md`), restated here so a
/// change to a default or bound is a deliberate, reviewed edit in both places.
const DOCUMENTED: &[(&str, u64, u64, u64, Tighter, bool)] = &[
    (
        "restart-initial-delay-ms",
        250,
        10,
        60_000,
        Tighter::Higher,
        true,
    ),
    (
        "restart-max-delay-ms",
        30_000,
        10,
        3_600_000,
        Tighter::Higher,
        true,
    ),
    ("restart-jitter-percent", 20, 0, 100, Tighter::Higher, false),
    (
        "crash-window-ms",
        60_000,
        100,
        86_400_000,
        Tighter::Higher,
        true,
    ),
    ("max-crashes", 5, 1, 1000, Tighter::Lower, true),
    ("restart-budget", 20, 0, 10_000, Tighter::Lower, true),
    (
        "stable-recovery-ms",
        60_000,
        10,
        86_400_000,
        Tighter::Higher,
        true,
    ),
    (
        "handshake-timeout-ms",
        10_000,
        10,
        300_000,
        Tighter::Lower,
        true,
    ),
    (
        "request-deadline-ms",
        30_000,
        1,
        3_600_000,
        Tighter::Lower,
        true,
    ),
    ("shutdown-grace-ms", 2000, 0, 60_000, Tighter::Lower, true),
    (
        "deadline-misses-before-kill",
        3,
        1,
        1000,
        Tighter::Lower,
        true,
    ),
    ("abandon-grace-ms", 5000, 10, 300_000, Tighter::Lower, true),
    (
        "stderr-max-bytes",
        65_536,
        0,
        16_777_216,
        Tighter::Lower,
        true,
    ),
    (
        "max-line-bytes",
        1_048_576,
        1024,
        67_108_864,
        Tighter::Lower,
        true,
    ),
    ("max-json-depth", 64, 2, 128, Tighter::Lower, true),
    ("queue-capacity", 64, 1, 65_536, Tighter::Lower, true),
    ("max-in-flight", 8, 1, 4096, Tighter::Lower, true),
    (
        "inbound-queue-capacity",
        1024,
        1,
        65_536,
        Tighter::Lower,
        true,
    ),
    (
        "memory-max-bytes",
        1_073_741_824,
        16_777_216,
        68_719_476_736,
        Tighter::Lower,
        true,
    ),
];

#[test]
fn policy_defaults_and_bounds_match_the_documented_table() {
    run(
        "policy_defaults_and_bounds_match_the_documented_table",
        TEST_BUDGET,
        |log| async move {
            check!(
                log,
                Knob::ALL.len() == DOCUMENTED.len(),
                "every knob is documented"
            );
            let defaults = PluginHostPolicy::default();
            for (knob, (key, default, floor, ceiling, tighter, requestable)) in
                Knob::ALL.iter().zip(DOCUMENTED)
            {
                log.line(format!(
                    "{knob:?}: {} default {}",
                    knob.key(),
                    knob.default_value()
                ));
                check!(log, knob.key() == *key, "{knob:?} key");
                check!(log, knob.default_value() == *default, "{key} default");
                check!(log, knob.floor() == *floor, "{key} floor");
                check!(log, knob.ceiling() == *ceiling, "{key} ceiling");
                check!(log, knob.tighter() == *tighter, "{key} direction");
                check!(
                    log,
                    knob.requestable() == *requestable,
                    "{key} requestability"
                );
                check!(
                    log,
                    defaults.get(*knob) == *default,
                    "{key} default policy value"
                );
            }
            let rendered = format!("{defaults:?}");
            log.line(format!("debug: {rendered}"));
            for knob in Knob::ALL {
                check!(
                    log,
                    rendered.contains(&format!("\"{}\": {}", knob.key(), knob.default_value())),
                    "Debug renders {} with its value",
                    knob.key()
                );
            }
            check!(
                log,
                PluginHostPolicy::from_config(&PluginHostPolicyConfig::default())
                    == Ok(defaults.clone()),
                "an empty table is the defaults"
            );
            check!(
                log,
                defaults.restart_policy()
                    == RestartPolicy {
                        initial_delay: Duration::from_millis(250),
                        max_delay: Duration::from_secs(30),
                        jitter_percent: 20,
                        crash_window: Duration::from_secs(60),
                        max_crashes: 5,
                        restart_budget: 20,
                        stable_recovery: Duration::from_secs(60),
                    },
                "restart projection"
            );
        },
    );
}

#[test]
fn policy_schema_denies_unknown_fields() {
    run(
        "policy_schema_denies_unknown_fields",
        TEST_BUDGET,
        |log| async move {
            let unknown = PluginHostPolicy::from_toml_document(
                "[plugin-host]\nqueue-capacity = 4\nqueue-capactiy = 5\n",
            );
            log.line(format!("{unknown:?}"));
            check!(
                log,
                matches!(unknown, Err(PolicyError::Parse(_))),
                "unknown key rejected"
            );
            let wrong_type =
                PluginHostPolicy::from_toml_document("[plugin-host]\nqueue-capacity = \"4\"\n");
            check!(
                log,
                matches!(wrong_type, Err(PolicyError::Parse(_))),
                "wrong type rejected"
            );
            let negative =
                PluginHostPolicy::from_toml_document("[plugin-host]\nqueue-capacity = -1\n");
            check!(
                log,
                matches!(negative, Err(PolicyError::Parse(_))),
                "negative rejected"
            );
            let snake = PluginHostPolicy::from_toml_document("[plugin-host]\nqueue_capacity = 4\n");
            check!(
                log,
                matches!(snake, Err(PolicyError::Parse(_))),
                "only kebab-case keys exist"
            );
            let broken = PluginHostPolicy::from_toml_document("[plugin-host\n");
            check!(
                log,
                matches!(broken, Err(PolicyError::Parse(_))),
                "malformed TOML rejected"
            );
        },
    );
}

#[test]
fn policy_document_reads_only_the_plugin_host_table() {
    run(
        "policy_document_reads_only_the_plugin_host_table",
        TEST_BUDGET,
        |log| async move {
            let document = "[experimental]\nplugins = true\n\n[plugin-host]\nqueue-capacity = 16\nmax-in-flight = 4\nrestart-jitter-percent = 0\n";
            let policy = PluginHostPolicy::from_toml_document(document).expect("valid document");
            log.line(format!("{policy:?}"));
            check!(
                log,
                policy.get(Knob::QueueCapacity) == 16
                    && policy.get(Knob::MaxInFlight) == 4
                    && policy.get(Knob::RestartJitterPercent) == 0
                    && policy.get(Knob::MaxCrashes) == 5,
                "set keys applied, others defaulted"
            );
            check!(
                log,
                PluginHostPolicy::from_toml_document("[experimental]\nplugins = true\n")
                    == Ok(PluginHostPolicy::default()),
                "no table means defaults"
            );
            let round_trip: PluginHostPolicyConfig =
                toml::from_str("queue-capacity = 3\nmemory-max-bytes = 33554432\n")
                    .expect("table body");
            check!(
                log,
                round_trip.get(Knob::QueueCapacity) == Some(3)
                    && round_trip.get(Knob::MemoryMaxBytes) == Some(33_554_432),
                "table body parses"
            );
        },
    );
}

#[test]
fn policy_rejects_values_outside_hard_bounds() {
    run(
        "policy_rejects_values_outside_hard_bounds",
        TEST_BUDGET,
        |log| async move {
            for knob in Knob::ALL {
                let mut config = PluginHostPolicyConfig::default();
                // At the bounds: accepted unless another knob's constraint fails.
                config.set(*knob, Some(knob.ceiling()));
                let at_ceiling = PluginHostPolicy::from_config(&config);
                config.set(*knob, Some(knob.ceiling() + 1));
                let above = PluginHostPolicy::from_config(&config);
                log.line(format!(
                    "{}: ceiling {:?}, above {:?}",
                    knob.key(),
                    at_ceiling.is_ok(),
                    above
                ));
                check!(
                    log,
                    above
                        == Err(PolicyError::OutOfBounds {
                            key: knob.key(),
                            value: knob.ceiling() + 1,
                            floor: knob.floor(),
                            ceiling: knob.ceiling()
                        }),
                    "{} above ceiling",
                    knob.key()
                );
                if knob.floor() > 0 {
                    config.set(*knob, Some(knob.floor() - 1));
                    let below = PluginHostPolicy::from_config(&config);
                    check!(
                        log,
                        matches!(below, Err(PolicyError::OutOfBounds { key, .. }) if key == knob.key()),
                        "{} below floor: {below:?}",
                        knob.key()
                    );
                }
            }
            // Each knob alone at its floor or ceiling is valid unless it breaks a
            // cross-knob constraint with the defaults.
            for knob in Knob::ALL {
                for value in [knob.floor(), knob.ceiling()] {
                    let mut config = PluginHostPolicyConfig::default();
                    config.set(*knob, Some(value));
                    let result = PluginHostPolicy::from_config(&config);
                    let cross_constraint = matches!(
                        (knob, value == knob.floor()),
                        (Knob::RestartMaxDelayMs, true)
                            | (Knob::RestartInitialDelayMs, false)
                            | (Knob::QueueCapacity, true)
                            | (Knob::MaxInFlight, false)
                    );
                    log.line(format!("{} = {value}: {result:?}", knob.key()));
                    check!(
                        log,
                        result.is_ok() != cross_constraint,
                        "{} = {value}: {result:?}",
                        knob.key()
                    );
                }
            }
        },
    );
}

#[test]
fn policy_rejects_impossible_combinations() {
    run(
        "policy_rejects_impossible_combinations",
        TEST_BUDGET,
        |log| async move {
            let mut config = PluginHostPolicyConfig::default();
            config
                .set(Knob::RestartInitialDelayMs, Some(5000))
                .set(Knob::RestartMaxDelayMs, Some(4999));
            check!(
                log,
                PluginHostPolicy::from_config(&config)
                    == Err(PolicyError::Impossible(
                        "restart-max-delay-ms is below restart-initial-delay-ms"
                    )),
                "max delay below initial"
            );
            config.set(Knob::RestartMaxDelayMs, Some(5000));
            check!(
                log,
                PluginHostPolicy::from_config(&config).is_ok(),
                "equal delays are fine"
            );
            let mut config = PluginHostPolicyConfig::default();
            config.set(Knob::QueueCapacity, Some(4)).set(Knob::MaxInFlight, Some(5));
            check!(
                log,
                matches!(
                    PluginHostPolicy::from_config(&config),
                    Err(PolicyError::Impossible(_))
                ),
                "in-flight above queue"
            );
            config.set(Knob::MaxInFlight, Some(4));
            check!(
                log,
                PluginHostPolicy::from_config(&config).is_ok(),
                "in-flight equal to queue is fine"
            );
        },
    );
}

/// For every requestable knob: a tighter or equal request is applied, a wider
/// one is rejected, and the trusted policy itself is never modified.
#[test]
fn manifest_requests_tighten_but_never_widen() {
    run(
        "manifest_requests_tighten_but_never_widen",
        TEST_BUDGET,
        |log| async move {
            // A trusted policy away from every bound so both directions exist.
            let mut trusted_config = PluginHostPolicyConfig::default();
            trusted_config
                .set(Knob::RestartBudget, Some(20))
                .set(Knob::StderrMaxBytes, Some(4096))
                .set(Knob::ShutdownGraceMs, Some(1000));
            let trusted = PluginHostPolicy::from_config(&trusted_config).expect("trusted");
            let snapshot = trusted.clone();
            for knob in Knob::ALL {
                let allowed = trusted.get(*knob);
                let (tighter, wider) = match knob.tighter() {
                    Tighter::Lower => (allowed - 1, allowed + 1),
                    Tighter::Higher => (allowed + 1, allowed - 1),
                };
                let mut request = PluginHostPolicyConfig::default();
                request.set(*knob, Some(wider));
                let widened = trusted.tighten(&request);
                log.line(format!("{} wider {wider}: {widened:?}", knob.key()));
                if !knob.requestable() {
                    check!(
                        log,
                        widened == Err(PolicyError::NotRequestable { key: knob.key() }),
                        "{} is not requestable",
                        knob.key()
                    );
                    request.set(*knob, Some(allowed));
                    check!(
                        log,
                        trusted.tighten(&request)
                            == Err(PolicyError::NotRequestable { key: knob.key() }),
                        "{} not requestable even when equal",
                        knob.key()
                    );
                    continue;
                }
                check!(
                    log,
                    widened
                        == Err(PolicyError::Widens {
                            key: knob.key(),
                            requested: wider,
                            allowed
                        }),
                    "{} widening rejected: {widened:?}",
                    knob.key()
                );
                request.set(*knob, Some(allowed));
                check!(
                    log,
                    trusted.tighten(&request) == Ok(trusted.clone()),
                    "{} equal request is a no-op",
                    knob.key()
                );
                request.set(*knob, Some(tighter));
                match trusted.tighten(&request) {
                    Ok(effective) => {
                        check!(
                            log,
                            effective.get(*knob) == tighter,
                            "{} tightened",
                            knob.key()
                        );
                        for other in Knob::ALL.iter().filter(|other| *other != knob) {
                            check!(
                                log,
                                effective.get(*other) == trusted.get(*other),
                                "{} untouched",
                                other.key()
                            );
                        }
                    }
                    Err(error) => {
                        // Tightening restart-max-delay below the initial delay, or
                        // queue-capacity below max-in-flight, is impossible.
                        log.line(format!("{} tighter {tighter}: {error:?}", knob.key()));
                        check!(
                            log,
                            matches!(error, PolicyError::Impossible(_)),
                            "{}: {error:?}",
                            knob.key()
                        );
                    }
                }
            }
            check!(
                log,
                trusted == snapshot,
                "the trusted policy is never modified"
            );
            let mut out_of_bounds = PluginHostPolicyConfig::default();
            out_of_bounds.set(Knob::QueueCapacity, Some(0));
            check!(
                log,
                matches!(
                    trusted.tighten(&out_of_bounds),
                    Err(PolicyError::OutOfBounds {
                        key: "queue-capacity",
                        ..
                    })
                ),
                "a request below the hard floor is rejected even though it is 'tighter'"
            );
        },
    );
}
