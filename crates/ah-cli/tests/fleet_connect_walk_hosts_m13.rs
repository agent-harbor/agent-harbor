// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M13: the two-machine walk's host abstraction.
//!
//! The walk itself needs a second real machine. What this suite covers is the
//! part that must be right BEFORE that machine exists: that the gate refuses to
//! run without one, and says clearly enough what is missing that whoever reads
//! the failure can supply it.
//!
//! That refusal is the load-bearing behavior, not a formality. A gate whose
//! second host was optional would report success for a one-machine run — the
//! exact composition M13 exists to disprove — and it would do so silently,
//! because a skipped assertion and a passing one look identical in a summary
//! line.

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
#[path = "common/walk_hosts.rs"]
mod walk_hosts;

use walk_hosts::{ENV_AH_BIN, ENV_HOST_ADDR, ENV_SSH, RemoteHostConfig};

/// Run `body` with the walk's environment variables set to `values`, restoring
/// whatever was there before.
///
/// Serialized through a mutex because the process environment is global and
/// these tests would otherwise observe each other's writes: `cargo test` runs
/// the cases in one process on several threads.
fn with_walk_env<T>(values: &[(&str, Option<&str>)], body: impl FnOnce() -> T) -> T {
    use std::sync::{Mutex, OnceLock};
    static ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = ENV_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    let keys = [ENV_SSH, ENV_AH_BIN, ENV_HOST_ADDR];
    let saved: Vec<(&str, Option<String>)> =
        keys.iter().map(|key| (*key, std::env::var(key).ok())).collect();

    for key in keys {
        // SAFETY: the mutex above makes this the only thread touching the
        // environment for the duration of the test body.
        unsafe { std::env::remove_var(key) };
    }
    for (key, value) in values {
        if let Some(value) = value {
            unsafe { std::env::set_var(key, value) };
        }
    }

    let result = body();

    for (key, value) in saved {
        match value {
            Some(value) => unsafe { std::env::set_var(key, value) },
            None => unsafe { std::env::remove_var(key) },
        }
    }
    result
}

#[test]
#[serial_test::serial(env)]
fn the_walk_refuses_to_run_without_a_second_machine() {
    let _env = env_snapshot::EnvSnapshot::take();
    let error = with_walk_env(&[], || {
        RemoteHostConfig::from_env().expect_err(
            "with nothing configured there is no second machine, and the walk must refuse \
             rather than proceed on one host",
        )
    });
    let message = format!("{error}");

    // The two variables that have no defensible default must both be named, so
    // a reader does not have to fix one, re-run, and discover the other.
    assert!(
        message.contains(ENV_SSH) && message.contains(ENV_AH_BIN),
        "the refusal must name every variable that is missing, got: {message}"
    );

    // The refusal has to explain WHY a second `AH_HOME` is not an acceptable
    // substitute, because that is the shortcut someone reading this failure
    // will otherwise reach for — and it would make the gate certify a fiction.
    assert!(
        message.contains("machine-id") || message.contains("device id"),
        "the refusal must say why a second AH_HOME is not a second machine, got: {message}"
    );
}

#[test]
#[serial_test::serial(env)]
fn a_configured_second_machine_is_accepted_and_parsed() {
    let _env = env_snapshot::EnvSnapshot::take();
    let config = with_walk_env(
        &[
            (
                ENV_SSH,
                Some("sudo -n ssh -o ProxyCommand=none -p 31022 builder@localhost"),
            ),
            (ENV_AH_BIN, Some("/nix/store/abc-ah/bin/ah")),
            (ENV_HOST_ADDR, Some("192.0.2.10")),
        ],
        || RemoteHostConfig::from_env().expect("a fully configured second machine is accepted"),
    );

    // The ssh prefix is split into argv rather than handed to a shell: a
    // developer's path with a space in it must not become two arguments in a
    // way that silently reaches the wrong machine.
    assert_eq!(
        config.ssh,
        vec![
            "sudo",
            "-n",
            "ssh",
            "-o",
            "ProxyCommand=none",
            "-p",
            "31022",
            "builder@localhost"
        ]
    );
    assert_eq!(config.ah_bin, "/nix/store/abc-ah/bin/ah");
    assert_eq!(config.host_addr, "192.0.2.10");
}

#[test]
#[serial_test::serial(env)]
fn the_host_address_defaults_to_this_machine_as_another_host_would_dial_it() {
    let _env = env_snapshot::EnvSnapshot::take();
    let config = with_walk_env(
        &[
            (ENV_SSH, Some("ssh host-b")),
            (ENV_AH_BIN, Some("/usr/bin/ah")),
            // Deliberately unset: the address must be derived.
            (ENV_HOST_ADDR, None),
        ],
        || RemoteHostConfig::from_env().expect("the host address is derivable on a networked host"),
    );

    let addr: std::net::IpAddr = config.host_addr.parse().unwrap_or_else(|err| {
        panic!(
            "derived host address {:?} must parse: {err}",
            config.host_addr
        )
    });

    // Loopback is the failure this guards against. Host B dials whatever goes
    // into the advertised gateway URL, and 127.0.0.1 would send it to itself —
    // where it would find nothing, after a timeout, for reasons that look
    // nothing like a configuration mistake.
    assert!(
        !addr.is_loopback() && !addr.is_unspecified(),
        "the derived address must be one another machine can dial, got {addr}"
    );
}
