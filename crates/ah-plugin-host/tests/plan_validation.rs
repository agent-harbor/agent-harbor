// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HostPlan validation: every rejection happens before any child starts.

mod support;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_plugin_host::{
    ChildPhase, ChildSpec, Digest, HandshakeAccepted, HandshakeRejection, HealthEventKind,
    HealthTransition, HostError, HostPlan, IsolationScope, Knob, OutboundCall, PackageVersion,
    PersistentReason, PlanError, PluginHost, PluginHostPolicy, PluginId, PolicyError,
    ProtocolRange, ProtocolVersion, RuntimeAdapter, Telemetry,
};
use serde_json::Value;
use support::*;

fn build(specs: Vec<ChildSpec>) -> Result<HostPlan, PlanError> {
    let mut builder = HostPlan::builder(
        owner("daemon-ui", "plan-tests"),
        PluginHostPolicy::default(),
    );
    for spec in specs {
        builder = builder.child(spec);
    }
    builder.build(runtime_range())
}

/// A named in-place edit of a child spec.
type Mutation = Box<dyn Fn(&mut ChildSpec)>;

fn version(major: u32, minor: u32) -> ProtocolVersion {
    ProtocolVersion::new(major, minor)
}

#[test]
fn plan_rejects_duplicate_child_identity() {
    run(
        "plan_rejects_duplicate_child_identity",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let result = build(vec![
                spec(&package, "dup", "tenant:t1", &[]),
                spec(&package, "dup", "tenant:t1", &[]),
            ]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result == Err(PlanError::DuplicateChild(key("dup", "tenant:t1"))),
                "duplicate rejected"
            );
            let two_scopes = build(vec![
                spec(&package, "dup", "tenant:t1", &[]),
                spec(&package, "dup", "tenant:t2", &[]),
            ]);
            check!(
                log,
                two_scopes.map(|plan| plan.children().count()).ok() == Some(2),
                "one child per scope is fine"
            );
        },
    );
}

#[test]
fn plan_rejects_one_plugin_from_conflicting_packages() {
    run(
        "plan_rejects_one_plugin_from_conflicting_packages",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let mut other = spec(&package, "same", "tenant:t2", &[]);
            other.package.version = PackageVersion::new("2.0.0").expect("version");
            let result = build(vec![spec(&package, "same", "tenant:t1", &[]), other]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result
                    == Err(PlanError::ConflictingPlugin {
                        plugin: plugin("same")
                    }),
                "one plugin id cannot name two packages"
            );
            let mut other_digest = spec(&package, "same", "tenant:t2", &[]);
            other_digest.executable_digest = Digest::of_bytes(b"different");
            let result = build(vec![spec(&package, "same", "tenant:t1", &[]), other_digest]);
            check!(
                log,
                result
                    == Err(PlanError::ConflictingPlugin {
                        plugin: plugin("same")
                    }),
                "one plugin id cannot name two executables: {result:?}"
            );
        },
    );
}

#[test]
fn plan_rejects_lexical_path_escape() {
    run(
        "plan_rejects_lexical_path_escape",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let mut cases: Vec<(PathBuf, &str)> = vec![
                (PathBuf::new(), "empty path"),
                (
                    PathBuf::from("..").join("fixture"),
                    "parent-directory component",
                ),
                (
                    PathBuf::from("bin").join("..").join(&package.executable),
                    "parent-directory component",
                ),
                (
                    PathBuf::from(".").join(&package.executable),
                    "current-directory component",
                ),
                (package.executable_path(), "absolute or rooted path"),
            ];
            if cfg!(windows) {
                // Drive-relative and rooted-without-drive forms are Windows-only
                // syntax; on unix they are ordinary file names.
                cases.push((PathBuf::from("C:fixture.exe"), "drive or root prefix"));
                cases.push((
                    PathBuf::from("\\bin\\fixture.exe"),
                    "absolute or rooted path",
                ));
                // UNC, verbatim (`\\?\`), verbatim-UNC and device-namespace
                // (`\\.\`) forms are absolute however they are spelled.
                for form in [
                    r"\\server\share\fixture.exe",
                    r"\\?\C:\fixture.exe",
                    r"\\?\UNC\server\share\fixture.exe",
                    r"\\?\fixture.exe",
                    r"\\.\pipe\fixture",
                    "//server/share/fixture.exe",
                ] {
                    cases.push((PathBuf::from(form), "absolute or rooted path"));
                }
            } else {
                cases.push((PathBuf::from("/bin/fixture"), "absolute or rooted path"));
            }
            for (executable, reason) in cases {
                let mut child = spec(&package, "escape", "shared", &[]);
                child.executable = executable.clone();
                let result = build(vec![child]);
                log.line(format!("{} -> {result:?}", executable.display()));
                check!(
                    log,
                    result
                        == Err(PlanError::PathEscape {
                            key: key("escape", "shared"),
                            reason
                        }),
                    "{} must be rejected as {reason}: {result:?}",
                    executable.display()
                );
            }
        },
    );
}

/// A link inside the package that resolves outside it is an escape even
/// though the planned path is lexically contained (directory junction on
/// Windows — no privilege needed — and a symlink on unix).
#[test]
fn plan_rejects_link_escape_through_canonical_path() {
    run(
        "plan_rejects_link_escape_through_canonical_path",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let outside =
                tempfile::Builder::new().prefix("ahph-outside-").tempdir().expect("outside dir");
            let name = package.executable.file_name().expect("file name").to_owned();
            std::fs::copy(package.executable_path(), outside.path().join(&name))
                .expect("copy outside");
            let link = package.dir.path().join("bin").join("outside");
            #[cfg(windows)]
            {
                let status = std::process::Command::new("cmd")
                    .args(["/C", "mklink", "/J"])
                    .arg(&link)
                    .arg(outside.path())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .expect("run mklink");
                check!(log, status.success(), "create junction: {status:?}");
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(outside.path(), &link).expect("create symlink");
            let mut child = spec(&package, "linked", "shared", &[]);
            child.executable = PathBuf::from("bin").join("outside").join(&name);
            let result = build(vec![child]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result
                    == Err(PlanError::PathEscape {
                        key: key("linked", "shared"),
                        reason: "resolves outside the package root"
                    }),
                "a link out of the package root is rejected: {result:?}"
            );
        },
    );
}

#[test]
fn plan_rejects_missing_or_non_file_executable() {
    run(
        "plan_rejects_missing_or_non_file_executable",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let mut missing = spec(&package, "missing", "shared", &[]);
            missing.executable = PathBuf::from("bin").join("does-not-exist");
            let result = build(vec![missing]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result
                    == Err(PlanError::ExecutableUnavailable {
                        key: key("missing", "shared"),
                        kind: std::io::ErrorKind::NotFound
                    }),
                "missing executable: {result:?}"
            );
            let mut directory = spec(&package, "directory", "shared", &[]);
            directory.executable = PathBuf::from("bin");
            let result = build(vec![directory]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result
                    == Err(PlanError::ExecutableUnavailable {
                        key: key("directory", "shared"),
                        kind: std::io::ErrorKind::InvalidInput
                    }),
                "a directory is not an executable: {result:?}"
            );
        },
    );
}

#[test]
fn plan_rejects_digest_drift_before_starting_any_child() {
    run(
        "plan_rejects_digest_drift_before_starting_any_child",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let start_log = package.scratch("starts.log");
            let good = spec(
                &package,
                "good",
                "shared",
                &["--start-log".to_owned(), arg(&start_log)],
            );
            let mut drifted = spec(
                &package,
                "drifted",
                "shared",
                &["--start-log".to_owned(), arg(&start_log)],
            );
            let pinned = Digest::of_bytes(b"the bytes the manager verified");
            drifted.executable_digest = pinned;
            let result = build(vec![good, drifted]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result
                    == Err(PlanError::DigestDrift {
                        key: key("drifted", "shared"),
                        expected: pinned,
                        actual: package.digest
                    }),
                "digest drift rejected: {result:?}"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
            check!(
                log,
                !start_log.exists(),
                "no child (not even the valid one) was started"
            );
        },
    );
}

#[test]
fn plan_rejects_unsupported_protocol() {
    run(
        "plan_rejects_unsupported_protocol",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let mut newer = spec(&package, "newer", "shared", &[]);
            newer.protocol = ProtocolRange::new(version(2, 0), version(2, 5)).expect("range");
            let result = build(vec![newer]);
            log.line(format!("{result:?}"));
            check!(
                log,
                result
                    == Err(PlanError::UnsupportedProtocol {
                        key: key("newer", "shared"),
                        requested: ProtocolRange::new(version(2, 0), version(2, 5)).expect("range"),
                        supported: runtime_range(),
                    }),
                "no intersection is rejected: {result:?}"
            );
            let mut overlapping = spec(&package, "overlap", "shared", &[]);
            overlapping.protocol = ProtocolRange::new(version(0, 5), version(1, 2)).expect("range");
            let plan = build(vec![overlapping]).expect("overlap accepted");
            let effective = plan.child(&key("overlap", "shared")).expect("child").protocol();
            check!(
                log,
                effective == ProtocolRange::new(version(1, 0), version(1, 2)).expect("range"),
                "effective range is the intersection: {effective}"
            );
        },
    );
}

#[test]
fn plan_rejects_widening_or_impossible_limit_requests() {
    run(
        "plan_rejects_widening_or_impossible_limit_requests",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let child_key = key("limits", "shared");
            let cases: Vec<(Vec<(Knob, u64)>, PolicyError)> = vec![
                (
                    vec![(Knob::QueueCapacity, 65)],
                    PolicyError::Widens {
                        key: "queue-capacity",
                        requested: 65,
                        allowed: 64,
                    },
                ),
                (
                    vec![(Knob::RestartInitialDelayMs, 100)],
                    PolicyError::Widens {
                        key: "restart-initial-delay-ms",
                        requested: 100,
                        allowed: 250,
                    },
                ),
                (
                    vec![(Knob::QueueCapacity, 4), (Knob::MaxInFlight, 8)],
                    PolicyError::Impossible(
                        "max-in-flight exceeds queue-capacity (in-flight requests occupy queue slots)",
                    ),
                ),
                (
                    vec![(Knob::MemoryMaxBytes, 1024)],
                    PolicyError::OutOfBounds {
                        key: "memory-max-bytes",
                        value: 1024,
                        floor: 16 * 1024 * 1024,
                        ceiling: 64 * 1024 * 1024 * 1024,
                    },
                ),
                (
                    vec![(Knob::RestartJitterPercent, 0)],
                    PolicyError::NotRequestable {
                        key: "restart-jitter-percent",
                    },
                ),
            ];
            for (requests, expected) in cases {
                let mut child = spec(&package, "limits", "shared", &[]);
                for (knob, value) in &requests {
                    child.limit_requests.set(*knob, Some(*value));
                }
                let result = build(vec![child]);
                log.line(format!("{requests:?} -> {result:?}"));
                check!(
                    log,
                    result
                        == Err(PlanError::Policy {
                            key: child_key.clone(),
                            error: expected.clone()
                        }),
                    "{requests:?} must fail with {expected:?}: {result:?}"
                );
            }
            let mut tightened = spec(&package, "limits", "shared", &[]);
            tightened.limit_requests.set(Knob::QueueCapacity, Some(4));
            tightened.limit_requests.set(Knob::MaxInFlight, Some(2));
            tightened.limit_requests.set(Knob::StableRecoveryMs, Some(120_000));
            let plan = build(vec![tightened]).expect("tightening accepted");
            let effective = plan.child(&child_key).expect("child").policy().clone();
            check!(
                log,
                effective.get(Knob::QueueCapacity) == 4
                    && effective.get(Knob::MaxInFlight) == 2
                    && effective.get(Knob::StableRecoveryMs) == 120_000
                    && effective.get(Knob::RequestDeadlineMs)
                        == Knob::RequestDeadlineMs.default_value(),
                "effective plan carries the tightened values: {effective:?}"
            );
        },
    );
}

#[test]
fn plan_rejects_malformed_launch_inputs() {
    run(
        "plan_rejects_malformed_launch_inputs",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let mutate: Vec<(&str, Mutation)> = vec![
                (
                    "argument contains NUL",
                    Box::new(|s: &mut ChildSpec| s.args.push("a\0b".to_owned())),
                ),
                (
                    "environment entry is empty, contains '=' or NUL",
                    Box::new(|s: &mut ChildSpec| {
                        s.env.insert("A=B".to_owned(), "x".to_owned());
                    }),
                ),
                (
                    "environment entry is empty, contains '=' or NUL",
                    Box::new(|s: &mut ChildSpec| {
                        s.env.insert(String::new(), "x".to_owned());
                    }),
                ),
                (
                    "environment entry is empty, contains '=' or NUL",
                    Box::new(|s: &mut ChildSpec| {
                        s.env.insert("OK".to_owned(), "x\0y".to_owned());
                    }),
                ),
                (
                    "capability is empty, oversized or contains control characters",
                    Box::new(|s: &mut ChildSpec| {
                        s.capabilities.insert("bad\ncap".to_owned());
                    }),
                ),
                (
                    "capability is empty, oversized or contains control characters",
                    Box::new(|s: &mut ChildSpec| {
                        s.capabilities.insert(String::new());
                    }),
                ),
                (
                    "capability is empty, oversized or contains control characters",
                    Box::new(|s: &mut ChildSpec| {
                        s.capabilities.insert("c".repeat(257));
                    }),
                ),
            ];
            for (reason, apply) in mutate {
                let mut child = spec(&package, "inputs", "shared", &[]);
                apply(&mut child);
                let result = build(vec![child]);
                log.line(format!("{reason} -> {result:?}"));
                check!(
                    log,
                    result
                        == Err(PlanError::InvalidLaunchInput {
                            key: key("inputs", "shared"),
                            reason
                        }),
                    "expected {reason}: {result:?}"
                );
            }
            let mut fine = spec(&package, "inputs", "shared", &[]);
            fine.capabilities.insert("c".repeat(256));
            fine.env.insert("NAME".to_owned(), "value with = sign".to_owned());
            check!(
                log,
                build(vec![fine]).is_ok(),
                "boundary inputs are accepted"
            );
        },
    );
}

#[test]
fn plan_digest_pins_the_complete_content() {
    run(
        "plan_digest_pins_the_complete_content",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let a = build(vec![spec(&package, "pinned", "shared", &[])]).expect("plan a");
            let b = build(vec![spec(&package, "pinned", "shared", &[])]).expect("plan b");
            let mut rich = spec(&package, "rich", "shared", &["--flag".to_owned()]);
            rich.env.insert("NAME".to_owned(), "value".to_owned());
            rich.capabilities.insert("net.egress".to_owned());
            let rich_plan = build(vec![rich.clone()]).expect("rich plan");
            let child = rich_plan.child(&key("rich", "shared")).expect("rich child");
            check!(
                log,
                child.env() == &rich.env
                    && child.capabilities() == &rich.capabilities
                    && child.args() == rich.args.as_slice()
                    && child.executable_relative() == rich.executable.as_path()
                    && child.executable_digest() == rich.executable_digest
                    && child.package() == &rich.package
                    && child.owner() == rich_plan.owner(),
                "the frozen child carries exactly the planned launch inputs"
            );
            check!(
                log,
                rich_plan.trusted_policy() == &PluginHostPolicy::default()
                    && rich_plan.runtime_protocols() == runtime_range(),
                "the plan records the trusted policy and runtime range it was built under"
            );
            let mut config = ah_plugin_host::PluginHostPolicyConfig::default();
            config.set(Knob::QueueCapacity, Some(16));
            let strict = PluginHostPolicy::default().tighten(&config).expect("tighter");
            let strict_plan = HostPlan::builder(owner("daemon-ui", "plan-tests"), strict.clone())
                .child(spec(&package, "pinned", "shared", &[]))
                .build(runtime_range())
                .expect("strict plan");
            check!(
                log,
                strict_plan.trusted_policy() == &strict,
                "trusted policy is retained verbatim"
            );
            check!(
                log,
                a.digest() == b.digest() && a == b,
                "identical inputs yield identical plans"
            );
            let c = build(vec![spec(
                &package,
                "pinned",
                "shared",
                &["--x".to_owned()],
            )])
            .expect("plan c");
            check!(log, a.digest() != c.digest(), "arguments are pinned");
            let mut limited = spec(&package, "pinned", "shared", &[]);
            limited.limit_requests.set(Knob::QueueCapacity, Some(8));
            let d = build(vec![limited]).expect("plan d");
            let key = key("pinned", "shared");
            check!(log, a.digest() != d.digest(), "limits are pinned");
            check!(
                log,
                a.child(&key).expect("a").revision() != d.child(&key).expect("d").revision(),
                "the child revision changes with its restart/limit policy"
            );
            let other_owner =
                HostPlan::builder(owner("daemon-ui", "another"), PluginHostPolicy::default())
                    .child(spec(&package, "pinned", "shared", &[]))
                    .build(runtime_range())
                    .expect("plan e");
            check!(
                log,
                a.digest() != other_owner.digest(),
                "the owner is pinned"
            );
            log.line(format!(
                "digests: {} {} {} {}",
                a.digest(),
                c.digest(),
                d.digest(),
                other_owner.digest()
            ));
        },
    );
}

#[test]
fn identities_versions_and_digests_are_validated() {
    run(
        "identities_versions_and_digests_are_validated",
        TEST_BUDGET,
        |log| async move {
            for bad in ["", "-lead", "has space", "slash/no", "tab\t"] {
                check!(
                    log,
                    PluginId::new(bad).is_err(),
                    "plugin id {bad:?} rejected"
                );
            }
            check!(
                log,
                PluginId::new("a".repeat(128)).is_ok(),
                "128 bytes accepted"
            );
            check!(
                log,
                PluginId::new("a".repeat(129)).is_err(),
                "129 bytes rejected"
            );
            check!(
                log,
                PluginId::new("ok-id_1.2").is_ok(),
                "punctuation accepted"
            );
            check!(
                log,
                PluginId::new("tenant:t1").is_err(),
                "':' is not a plugin-id character"
            );
            check!(
                log,
                IsolationScope::new("tenant:t1").is_ok(),
                "':' is a scope character"
            );
            for bad in ["", "1.", ".1", "a", "1.2.3", "+1", "1.-2", " 1"] {
                check!(
                    log,
                    ProtocolVersion::parse(bad).is_err(),
                    "version {bad:?} rejected"
                );
            }
            check!(
                log,
                ProtocolVersion::parse("1") == Ok(version(1, 0)),
                "missing minor is 0"
            );
            check!(
                log,
                ProtocolVersion::parse("2.15") == Ok(version(2, 15)),
                "two components"
            );
            check!(
                log,
                ProtocolRange::new(version(1, 2), version(1, 1)).is_err(),
                "inverted range rejected"
            );
            let range = ProtocolRange::new(version(1, 0), version(1, 4)).expect("range");
            check!(
                log,
                range.contains(version(1, 0)) && range.contains(version(1, 4)),
                "inclusive bounds"
            );
            check!(
                log,
                !range.contains(version(1, 5)) && !range.contains(version(0, 9)),
                "outside bounds"
            );
            check!(
                log,
                range.intersect(&ProtocolRange::exactly(version(1, 4)))
                    == Some(ProtocolRange::exactly(version(1, 4))),
                "single-point overlap"
            );
            check!(
                log,
                range.intersect(&ProtocolRange::exactly(version(2, 0))).is_none(),
                "disjoint ranges"
            );
            let digest = Digest::of_bytes(b"abc");
            check!(
                log,
                Digest::from_hex(&digest.to_hex()) == Ok(digest),
                "hex round trip"
            );
            check!(
                log,
                Digest::from_hex(&digest.to_hex().to_uppercase()).is_err(),
                "uppercase rejected"
            );
            check!(log, Digest::from_hex("00").is_err(), "short rejected");
            check!(
                log,
                Digest::from_hex(&format!("{}g", &digest.to_hex()[..63])).is_err(),
                "non-hex rejected"
            );
            // BLAKE3 of the empty input, as pinned in specs/Extensions.md.
            check!(
                log,
                Digest::of_bytes(b"").to_hex()
                    == "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262",
                "BLAKE3 empty digest"
            );
        },
    );
}

/// An adapter that speaks a different protocol range than the plan.
struct OtherRuntime;

impl RuntimeAdapter for OtherRuntime {
    fn runtime_name(&self) -> &'static str {
        "other"
    }
    fn supported_protocols(&self) -> ProtocolRange {
        ProtocolRange::exactly(version(3, 0))
    }
    fn handshake(&self, _child: &ah_plugin_host::ChildPlan) -> OutboundCall {
        OutboundCall::bare("initialize")
    }
    fn accept_handshake(
        &self,
        _child: &ah_plugin_host::ChildPlan,
        _result: &Value,
    ) -> Result<HandshakeAccepted, HandshakeRejection> {
        Err(HandshakeRejection::Malformed)
    }
}

#[test]
fn host_refuses_a_plan_built_for_another_runtime() {
    run(
        "host_refuses_a_plan_built_for_another_runtime",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let start_log = package.scratch("starts.log");
            let plan = build(vec![spec(
                &package,
                "p",
                "shared",
                &["--start-log".to_owned(), arg(&start_log)],
            )])
            .expect("plan");
            let result =
                PluginHost::start(plan, OtherRuntime, Arc::new(ah_plugin_host::NoopHealthSink));
            log.line(format!("{:?}", result.as_ref().err()));
            check!(
                log,
                matches!(result, Err(HostError::RuntimeMismatch { .. })),
                "runtime mismatch rejected"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
            check!(log, !start_log.exists(), "no child started");
        },
    );
}

/// Drift *after* planning is caught at spawn time: the child is halted with a
/// persistent integrity condition and nothing is executed. Restoring the
/// exact bytes and resetting the circuit starts a probe.
#[test]
fn digest_drift_after_planning_halts_without_spawning() {
    run(
        "digest_drift_after_planning_halts_without_spawning",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let start_log = package.scratch("starts.log");
            let sink = RecordingSink::new(&log);
            let plan = plan(
                owner("daemon-ui", "drift"),
                policy(FAST),
                vec![spec(
                    &package,
                    "drift",
                    "shared",
                    &["--start-log".to_owned(), arg(&start_log)],
                )],
            );
            let original = std::fs::read(package.executable_path()).expect("read exe");
            let mut tampered = original.clone();
            tampered.extend_from_slice(b"tamper");
            std::fs::write(package.executable_path(), &tampered).expect("tamper");
            let child = key("drift", "shared");
            let host = start(plan, &sink);
            let halted = wait_phase(&host, &child, ChildPhase::Halted, SLOW).await;
            check!(
                log,
                halted,
                "drifted child halts: {:?}",
                host.status(&child)
            );
            check!(log, !start_log.exists(), "the drifted executable never ran");
            let telemetry = sink.telemetry(&child);
            check!(
                log,
                !telemetry.iter().any(|(_, _, t)| matches!(t, Telemetry::Spawned { .. })),
                "nothing was spawned"
            );
            check!(
                log,
                sink.transitions(&child)
                    == vec![(
                        sink.transitions(&child)[0].0,
                        HealthTransition::CrashLoop {
                            reason: PersistentReason::IntegrityFailure,
                            crashes_in_window: 0,
                            restarts_in_episode: 0
                        }
                    )],
                "one integrity transition: {:?}",
                sink.transitions(&child)
            );
            check!(
                log,
                sink.events().iter().any(|e| matches!(
                    e.kind,
                    HealthEventKind::Telemetry(Telemetry::Halted {
                        reason: PersistentReason::IntegrityFailure
                    })
                )),
                "halted telemetry"
            );
            std::fs::write(package.executable_path(), &original).expect("restore");
            check!(log, host.reset_circuit(&child), "reset accepted");
            ready(&host, &child, &log).await;
            check!(log, start_log.exists(), "the restored executable runs");
            host.shutdown().await;
        },
    );
}

/// NTFS is case-insensitive: a package root or executable path spelled in a
/// different case — or reached through a junction spelled differently — is
/// the same file, must not be mistaken for an escape, and runs. (Containment
/// is checked on canonical paths, which Windows reports in on-disk case, so a
/// case difference could only ever cause a false rejection, never an escape.)
/// Windows-only: on case-sensitive unix filesystems the re-cased path does not
/// exist.
#[cfg(windows)]
#[test]
fn package_root_case_variants_are_the_same_package_on_windows() {
    run(
        "package_root_case_variants_are_the_same_package_on_windows",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let upper_root = PathBuf::from(package.dir.path().to_string_lossy().to_uppercase());
            let upper_exe = PathBuf::from(package.executable.to_string_lossy().to_uppercase());
            let junction = package.dir.path().join("bin").join("self");
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&upper_root)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .expect("run mklink");
            check!(log, status.success(), "create junction: {status:?}");
            let variants = [
                (upper_root.clone(), package.executable.clone()),
                (package.dir.path().to_path_buf(), upper_exe.clone()),
                (upper_root.clone(), upper_exe.clone()),
                (
                    package.dir.path().to_path_buf(),
                    PathBuf::from("BIN").join("SELF").join(&upper_exe),
                ),
            ];
            for (index, (root, executable)) in variants.into_iter().enumerate() {
                let mut child = spec(&package, &format!("case{index}"), "shared", &[]);
                child.package_root = root.clone();
                child.executable = executable.clone();
                let result = build(vec![child]);
                log.line(format!(
                    "{} / {} -> {result:?}",
                    root.display(),
                    executable.display()
                ));
                let plan = result.expect("case variants are the same package");
                let child = plan.children().next().expect("child");
                check!(
                    log,
                    child.executable().starts_with(child.package_root()),
                    "canonical executable {} inside canonical root {}",
                    child.executable().display(),
                    child.package_root().display()
                );
            }
            let mut child = spec(&package, "upper", "shared", &[]);
            child.package_root = upper_root;
            child.executable = upper_exe;
            let sink = RecordingSink::new(&log);
            let host = start(
                HostPlan::builder(owner("daemon-ui", "case"), policy(FAST))
                    .child(child)
                    .build(runtime_range())
                    .expect("plan"),
                &sink,
            );
            ready(&host, &key("upper", "shared"), &log).await;
            host.shutdown().await;
        },
    );
}

/// Environment values (the channel for owner configuration and credentials)
/// never appear in `Debug` output of any public type that carries them; the
/// keys do, for diagnosis.
#[test]
fn debug_output_redacts_environment_values() {
    run(
        "debug_output_redacts_environment_values",
        TEST_BUDGET,
        |log| async move {
            const SECRET: &str = "s3cr3t-token-value";
            let package = package();
            let mut child = spec(&package, "secretive", "shared", &[]);
            child.env.insert("API_TOKEN".to_owned(), SECRET.to_owned());
            let builder =
                HostPlan::builder(owner("daemon-ui", "redact"), policy(FAST)).child(child.clone());
            let rendered_spec = format!("{child:?}");
            let rendered_builder = format!("{builder:?}");
            let plan = builder.build(runtime_range()).expect("plan");
            let rendered_plan = format!("{plan:?}");
            let rendered_child = format!("{:?}", plan.children().next().expect("child plan"));
            let sink = RecordingSink::new(&log);
            let host = start(plan.clone(), &sink);
            let rendered_host = format!("{host:?}");
            for (what, rendered) in [
                ("ChildSpec", &rendered_spec),
                ("HostPlanBuilder", &rendered_builder),
                ("HostPlan", &rendered_plan),
                ("ChildPlan", &rendered_child),
                ("PluginHost", &rendered_host),
            ] {
                log.line(format!("{what}: {rendered}"));
                check!(log, !rendered.contains(SECRET), "{what} leaks an env value");
            }
            for (what, rendered) in [
                ("ChildSpec", &rendered_spec),
                ("HostPlanBuilder", &rendered_builder),
                ("HostPlan", &rendered_plan),
                ("ChildPlan", &rendered_child),
            ] {
                check!(
                    log,
                    rendered.contains("API_TOKEN"),
                    "{what} shows the env key"
                );
            }
            check!(
                log,
                rendered_host.contains("secretive")
                    && rendered_host.contains("redact")
                    && rendered_host.contains(&plan.digest().to_hex()),
                "the host's Debug names its owner, children and plan digest: {rendered_host}"
            );
            check!(
                log,
                plan.children().next().expect("child").env().get("API_TOKEN")
                    == Some(&SECRET.to_owned()),
                "the value itself is preserved for the child"
            );
            host.shutdown().await;
        },
    );
}

/// Identities render and convert canonically: these strings are used
/// verbatim in log fields, health correlation keys and serialized plans.
#[test]
fn identities_render_and_convert_canonically() {
    run(
        "identities_render_and_convert_canonically",
        TEST_BUDGET,
        |log| async move {
            let child = key("repo-stats", "tenant:t1");
            let owner = owner("daemon-ui", "instance-7");
            let package = ah_plugin_host::PackageIdentity {
                id: ah_plugin_host::PackageId::new("pkg").expect("id"),
                version: PackageVersion::new("1.2.3+build").expect("version"),
            };
            let range = ProtocolRange::new(version(1, 0), version(1, 4)).expect("range");
            let digest = Digest::of_bytes(b"abc");
            // BLAKE3("abc"), the reference test vector.
            let hex = "6437b3ac38465133ffb63b75273a8db548c558465d79db03fd359c6cd5bd9d85";
            let rendered = [
                (child.to_string(), "repo-stats@tenant:t1".to_owned()),
                (owner.to_string(), "daemon-ui/instance-7".to_owned()),
                (package.to_string(), "pkg@1.2.3+build".to_owned()),
                (version(2, 15).to_string(), "2.15".to_owned()),
                (String::from(version(2, 15)), "2.15".to_owned()),
                (range.to_string(), "[1.0, 1.4]".to_owned()),
                (digest.to_string(), hex.to_owned()),
                (String::from(digest), hex.to_owned()),
                (format!("{digest:?}"), format!("Digest({hex})")),
            ];
            for (actual, expected) in &rendered {
                log.line(format!("{actual} (expected {expected})"));
                check!(log, actual == expected, "{actual:?} != {expected:?}");
            }
            let bytes: Vec<u8> = (0..32)
                .map(|index| u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).expect("hex"))
                .collect();
            check!(
                log,
                digest.as_bytes().as_slice() == bytes.as_slice(),
                "raw digest bytes"
            );
            check!(
                log,
                serde_json::to_value(digest).expect("serialize") == Value::String(hex.to_owned())
                    && serde_json::to_value(version(1, 9)).expect("serialize")
                        == Value::String("1.9".to_owned()),
                "serialized forms are the canonical strings"
            );
        },
    );
}

/// The owner-facing advisory check re-hashes the executable by path: intact
/// passes, drifted reports the drift, missing reports it unavailable. (The
/// host itself never relies on it: every spawn re-verifies the exact bytes it
/// executes.)
#[test]
fn verify_executable_reports_drift_and_absence() {
    run(
        "verify_executable_reports_drift_and_absence",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let plan = build(vec![spec(&package, "advisory", "shared", &[])]).expect("plan");
            let child = plan.children().next().expect("child");
            let intact = child.verify_executable();
            log.line(format!("intact: {intact:?}"));
            check!(log, intact.is_ok(), "{intact:?}");
            let original = std::fs::read(package.executable_path()).expect("read");
            let mut tampered = original.clone();
            tampered.push(0);
            std::fs::write(package.executable_path(), &tampered).expect("tamper");
            let drifted = child.verify_executable();
            log.line(format!("drifted: {drifted:?}"));
            check!(
                log,
                drifted
                    == Err(PlanError::DigestDrift {
                        key: key("advisory", "shared"),
                        expected: package.digest,
                        actual: Digest::of_bytes(&tampered),
                    }),
                "{drifted:?}"
            );
            std::fs::remove_file(package.executable_path()).expect("remove");
            let missing = child.verify_executable();
            log.line(format!("missing: {missing:?}"));
            check!(
                log,
                missing
                    == Err(PlanError::ExecutableUnavailable {
                        key: key("advisory", "shared"),
                        kind: std::io::ErrorKind::NotFound,
                    }),
                "{missing:?}"
            );
        },
    );
}

/// An executable that became unreadable after planning (here: replaced by a
/// directory — on Linux opening it succeeds and reading fails) halts the
/// child with an integrity failure; nothing runs and nothing retries forever.
#[test]
fn an_unreadable_executable_after_planning_halts_without_spawning() {
    run(
        "an_unreadable_executable_after_planning_halts_without_spawning",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let plan = plan(
                owner("daemon-ui", "unreadable"),
                policy(FAST),
                vec![spec(&package, "unreadable", "shared", &[])],
            );
            std::fs::remove_file(package.executable_path()).expect("remove");
            std::fs::create_dir(package.executable_path()).expect("directory in its place");
            let child = key("unreadable", "shared");
            let host = start(plan, &sink);
            check!(
                log,
                wait_phase(&host, &child, ChildPhase::Halted, SLOW).await,
                "halted: {:?}",
                host.status(&child)
            );
            check!(
                log,
                host.status(&child).expect("status").persistent
                    == Some(PersistentReason::IntegrityFailure)
                    && !sink
                        .telemetry(&child)
                        .iter()
                        .any(|(_, _, t)| matches!(t, Telemetry::Spawned { .. })),
                "an integrity failure, and nothing spawned: {:?}",
                sink.telemetry(&child)
            );
            host.shutdown().await;
        },
    );
}
