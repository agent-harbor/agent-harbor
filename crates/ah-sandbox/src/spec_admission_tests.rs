// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every cell of the Linux-host admission matrix, per backend.
//!
//! No mocks: the specs are parsed from their JSON form by the domain type,
//! and the confinement witness is produced by the real grant router from a
//! conformance artifact signed with a fixture key (the router has no other
//! way to produce one).

use std::path::PathBuf;

use ah_domain_types::sandbox::{HostView, SandboxSpec};
use serde_json::{Value, json};

use super::*;
use crate::conformance::{
    AcceptedSuite, ConformanceOs, ConformanceResult, ConformanceTrustRoot, IsolationMechanism,
    SandboxConformanceArtifact, THIRD_PARTY_PROFILE_NAME, THIRD_PARTY_PROFILE_VERSION, UnixMillis,
    UnverifiedArtifact, sign_conformance_payload, verifying_key_for,
};
use crate::grant_router::{GrantRouterPolicy, HostFacts, ProfileSelection, gate_native_routing};

const SENSITIVE: &str = "/home/u/.local/share/agent-harbor";

/// The spec a `kind`'s built-in profile resolves to with nothing set: the
/// catalog's defaults (`debug`, `containers` and `vm` on, `allow-kvm` off,
/// executable mappings allowed, the escape hatch allowed), host-relative
/// limits, the sensitive state hidden.
fn defaults_json(kind: &str) -> Value {
    let mut backend = json!({ "kind": kind });
    if kind == "vm" {
        backend = json!({ "kind": "vm", "orchestrator": "auto", "guest_os": "auto" });
    }
    json!({
        "schema_version": 1,
        "origin": { "profile": kind, "revision": format!("sha256:{}", "ab".repeat(32)) },
        "backend": backend,
        "filesystem": {
            "access": "dynamic",
            "host_view": "full",
            "rw_paths": [],
            "overlay_paths": [],
            "hidden_paths": [SENSITIVE],
            "tmpfs_size": 268435456u64,
        },
        "network": { "mode": "none" },
        "nesting": { "containers": true, "vms": true, "kvm": false },
        "process": { "debug": true, "mmap_exec": { "policy": "allow", "allowlist": [] } },
        "escape": "allowed",
        "limits": { "pids_max": 4096, "memory_max": 8589934592u64, "io_max": [] },
    })
}

fn parse(document: &Value) -> SandboxSpec {
    SandboxSpec::from_json_value(document).unwrap_or_else(|e| panic!("{e}: {document}"))
}

/// `kind`'s defaults with one matrix row's field set to a non-default value.
fn with_row(kind: &str, row: MatrixRow) -> SandboxSpec {
    let mut doc = defaults_json(kind);
    match row {
        MatrixRow::PathClasses => doc["filesystem"]["rw_paths"] = json!(["/srv/cache"]),
        MatrixRow::HostView => doc["filesystem"]["host_view"] = json!("system"),
        MatrixRow::Mode => doc["filesystem"]["access"] = json!("static"),
        MatrixRow::TmpfsSize => doc["filesystem"]["tmpfs_size"] = json!(1073741824u64),
        MatrixRow::Nesting => doc["nesting"]["containers"] = json!(false),
        MatrixRow::Process => doc["process"]["debug"] = json!(false),
        MatrixRow::Escape => doc["escape"] = json!("denied"),
        MatrixRow::NetworkAllowlist => {
            doc["network"] =
                json!({ "mode": "allowlist", "hosts": ["example.com"], "cidrs": ["192.0.2.0/24"] });
        }
        MatrixRow::NetworkBrokered => doc["network"] = json!({ "mode": "brokered" }),
        MatrixRow::Limits => doc["limits"]["pids_max"] = json!(77),
        MatrixRow::IoMax => {
            doc["limits"]["io_max"] = json!([{ "major": 8, "minor": 0, "rbps": 1048576 }]);
        }
        MatrixRow::Confinement => {
            doc["confinement"] = json!({ "name": "third_party_native_minimal", "version": THIRD_PARTY_PROFILE_VERSION });
        }
    }
    parse(&doc)
}

/// The admission of a `kind` spec, with its defaults and no launch path
/// named (a Linux `local` spec is then refused what either path leaves
/// unenforced).
fn admission(kind: &str) -> LinuxHostAdmission<'static> {
    LinuxHostAdmission {
        sensitive_paths: vec![PathBuf::from(SENSITIVE)],
        defaults: Some(parse(&defaults_json(kind))),
        launch_path: None,
        witness: None,
    }
}

/// [`admission`] of a `local` spec run by `path`.
fn local_admission(path: Option<LinuxLocalLaunchPath>) -> LinuxHostAdmission<'static> {
    LinuxHostAdmission {
        launch_path: path,
        ..admission("local")
    }
}

/// The two Linux `local` launch paths and the unnamed one.
const LAUNCH_PATHS: [Option<LinuxLocalLaunchPath>; 3] = [
    None,
    Some(LinuxLocalLaunchPath::Sandbox),
    Some(LinuxLocalLaunchPath::AgentStart),
];

fn expected_field(row: MatrixRow) -> &'static str {
    match row {
        MatrixRow::PathClasses => "filesystem.rw_paths",
        MatrixRow::HostView => "filesystem.host_view",
        MatrixRow::Mode => "filesystem.access",
        MatrixRow::TmpfsSize => "filesystem.tmpfs_size",
        MatrixRow::Nesting => "nesting.containers",
        MatrixRow::Process => "process.debug",
        MatrixRow::Escape => "escape",
        MatrixRow::NetworkAllowlist | MatrixRow::NetworkBrokered => "network",
        MatrixRow::Limits => "limits.pids_max",
        MatrixRow::IoMax => "limits.io_max",
        MatrixRow::Confinement => "confinement",
    }
}

/// Every cell of every Linux-host backend: an admitted cell (measured, or
/// Linux `local`'s still unmeasured `escape`) admits the field, a refused
/// or gated (without a witness) cell refuses it naming the field, and
/// nothing else is refused. [`with_row`]'s value of an until-enforced row
/// (`tmpfs_size` 1 GiB, `containers = false`, `debug = false`) is one no
/// launch path enforces but `ah sandbox`'s `tmpfs_size`, so it is refused
/// on Linux `local` unless the launch path is `ah sandbox` and the row
/// `tmpfs_size`. Negative control per backend and launch path: its defaults
/// are admitted, so a refusal is the row's field.
#[test]
fn every_linux_host_cell_admits_or_refuses_its_field() {
    let mut cells = 0;
    for (kind, backend) in [
        ("local", LinuxHostBackend::Local),
        ("devcontainer", LinuxHostBackend::Devcontainer),
        ("vm", LinuxHostBackend::Vm),
    ] {
        for path in LAUNCH_PATHS {
            let admission = LinuxHostAdmission {
                launch_path: path,
                ..admission(kind)
            };
            admit_on_linux_host(&parse(&defaults_json(kind)), &admission).unwrap_or_else(
                |refusal| panic!("{kind} {path:?} defaults must be admitted: {refusal}"),
            );
            for row in MatrixRow::ALL {
                cells += 1;
                let outcome = admit_on_linux_host(&with_row(kind, row), &admission);
                let admitted = match linux_host_cell(backend, row) {
                    Cell::Admitted | Cell::AdmittedUnmeasured => true,
                    Cell::Refused | Cell::Gated => false,
                    Cell::UntilEnforced => {
                        row == MatrixRow::TmpfsSize && path == Some(LinuxLocalLaunchPath::Sandbox)
                    }
                };
                if admitted {
                    outcome.unwrap_or_else(|r| {
                        panic!("{kind} {path:?} {row:?} must be admitted: {r}")
                    });
                } else {
                    let refusal =
                        outcome.expect_err(&format!("{kind} {path:?} {row:?} must refuse"));
                    assert_eq!(refusal.field, expected_field(row), "{kind} {row:?}");
                    assert_eq!(refusal.backend.as_str(), kind);
                }
            }
        }
    }
    assert_eq!(
        cells, 108,
        "three backends by three launch paths by twelve rows"
    );
}

/// The matrix itself, as the spec's table states it for a Linux host.
#[test]
fn the_linux_host_matrix_matches_the_spec_table() {
    use Cell::{Admitted, AdmittedUnmeasured, Gated, Refused, UntilEnforced};
    let expected = [
        (MatrixRow::PathClasses, [Admitted, Refused, Refused]),
        (MatrixRow::HostView, [Admitted, Refused, Refused]),
        (MatrixRow::Mode, [Admitted, Refused, Refused]),
        (MatrixRow::TmpfsSize, [UntilEnforced, Refused, Refused]),
        (MatrixRow::NetworkAllowlist, [Admitted, Refused, Refused]),
        (MatrixRow::NetworkBrokered, [Admitted, Refused, Refused]),
        (MatrixRow::Nesting, [UntilEnforced, Refused, Refused]),
        (MatrixRow::Process, [UntilEnforced, Refused, Refused]),
        (MatrixRow::Escape, [AdmittedUnmeasured, Refused, Refused]),
        (MatrixRow::Limits, [Admitted, Refused, Refused]),
        (MatrixRow::IoMax, [Refused, Refused, Refused]),
        (MatrixRow::Confinement, [Gated, Refused, Refused]),
    ];
    assert_eq!(expected.len(), MatrixRow::ALL.len(), "every row");
    for (row, cells) in expected {
        for (backend, cell) in [
            LinuxHostBackend::Local,
            LinuxHostBackend::Devcontainer,
            LinuxHostBackend::Vm,
        ]
        .into_iter()
        .zip(cells)
        {
            assert_eq!(linux_host_cell(backend, row), cell, "{backend:?} {row:?}");
        }
    }
}

/// Each guest refuses every non-default value of each refused row, not only
/// the one [`with_row`] sets: the other path classes, the other limits, the
/// other nesting switches, the executable-mapping policy and its allowlist,
/// `dynamic` → `static` in reverse, and an `allowlist` that differs from the
/// defaults' own.
#[test]
fn a_guest_refuses_each_field_of_a_row() {
    for kind in ["devcontainer", "vm"] {
        let admission = admission(kind);
        for (pointer, value, field) in [
            (
                "/filesystem/overlay_paths",
                json!(["/srv/o"]),
                "filesystem.overlay_paths",
            ),
            (
                "/filesystem/hidden_paths",
                json!([SENSITIVE, "/srv/h"]),
                "filesystem.hidden_paths",
            ),
            (
                "/filesystem/host_view",
                json!("none"),
                "filesystem.host_view",
            ),
            (
                "/limits/memory_max",
                json!(1073741824u64),
                "limits.memory_max",
            ),
            (
                "/limits/memory_high",
                json!(1073741824u64),
                "limits.memory_high",
            ),
            (
                "/limits/cpu_max",
                json!({ "quota_us": 50000, "period_us": 100000 }),
                "limits.cpu_max",
            ),
            ("/nesting/vms", json!(false), "nesting.vms"),
            ("/nesting/kvm", json!(true), "nesting.kvm"),
            (
                "/process/mmap_exec",
                json!({ "policy": "deny", "allowlist": [] }),
                "process.mmap_exec.policy",
            ),
            (
                "/process/mmap_exec",
                json!({ "policy": "allow", "allowlist": ["/usr/bin/node"] }),
                "process.mmap_exec.allowlist",
            ),
        ] {
            let mut doc = defaults_json(kind);
            let (parent, key) = pointer.rsplit_once('/').expect("a parent");
            doc.pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .expect(pointer)
                .insert(key.to_string(), value);
            let refusal = admit_on_linux_host(&parse(&doc), &admission)
                .expect_err(&format!("{kind} {pointer}"));
            assert_eq!(refusal.field, field, "{kind} {pointer}");
        }
        // A guest whose defaults are `static` refuses `dynamic` as well: the
        // comparison is with the kind's default, not with a fixed value.
        let mut static_defaults = defaults_json(kind);
        static_defaults["filesystem"]["access"] = json!("static");
        let static_admission = LinuxHostAdmission {
            defaults: Some(parse(&static_defaults)),
            ..self::admission(kind)
        };
        let refusal = admit_on_linux_host(&parse(&defaults_json(kind)), &static_admission)
            .expect_err(&format!("{kind} dynamic against static defaults"));
        assert_eq!(refusal.field, "filesystem.access", "{kind}");
        // `network = host` is not a matrix row, so not this admission's to
        // refuse.
        let mut doc = defaults_json(kind);
        doc["network"] = json!({ "mode": "host" });
        admit_on_linux_host(&parse(&doc), &admission).expect("network host is not a matrix row");
    }
}

/// `defaults_json(kind)` with the value at `pointer` (`/escape`,
/// `/nesting/kvm`, …) replaced by `value`.
fn with_value(kind: &str, pointer: &str, value: &Value) -> Value {
    let mut doc = defaults_json(kind);
    let (parent, key) = pointer.rsplit_once('/').expect("a parent");
    let parent = if parent.is_empty() {
        doc.as_object_mut()
    } else {
        doc.pointer_mut(parent).and_then(Value::as_object_mut)
    };
    parent.expect(pointer).insert(key.to_string(), value.clone());
    doc
}

/// Linux `local` refuses each value of its until-enforced fields that the
/// launch path does not enforce, naming the field and the value and saying
/// it is not enforced yet, and admits the default and each value the path
/// enforces, carrying it into the lowering (SBP-M4, measured through `ah
/// sandbox` and `ah agent start`). `vms` and the `mmap_exec` policy are read
/// by no launcher; `containers = false` and `debug = false` deny nothing;
/// `ah agent start` applies neither `tmpfs_size` nor `containers = true`;
/// `kvm = true` exposes `/dev/kvm`, as asked. `escape` is still admitted
/// either way (its refusal waits on the REST substrate's specification).
#[test]
fn linux_local_refuses_each_value_its_launch_path_does_not_enforce() {
    use LinuxLocalLaunchPath::{AgentStart, Sandbox};
    // (pointer, value, launch paths that admit it, the refused field).
    let cases: [(&str, Value, &[LinuxLocalLaunchPath], &str); 12] = [
        (
            "/filesystem/tmpfs_size",
            json!(0u64),
            &[Sandbox],
            "filesystem.tmpfs_size",
        ),
        (
            "/filesystem/tmpfs_size",
            json!(1073741824u64),
            &[Sandbox],
            "filesystem.tmpfs_size",
        ),
        (
            "/nesting/containers",
            json!(false),
            &[],
            "nesting.containers",
        ),
        ("/nesting/vms", json!(false), &[], "nesting.vms"),
        ("/nesting/kvm", json!(true), &[Sandbox, AgentStart], ""),
        ("/process/debug", json!(false), &[], "process.debug"),
        (
            "/process/mmap_exec",
            json!({ "policy": "deny", "allowlist": [] }),
            &[],
            "process.mmap_exec.policy",
        ),
        (
            "/process/mmap_exec",
            json!({ "policy": "deny-with-allowlist", "allowlist": ["/usr/bin/node"] }),
            &[],
            "process.mmap_exec.policy",
        ),
        (
            "/process/mmap_exec",
            json!({ "policy": "allow", "allowlist": ["/usr/bin/node"] }),
            &[],
            "process.mmap_exec.allowlist",
        ),
        ("/escape", json!("denied"), &[Sandbox, AgentStart], ""),
        ("/escape", json!("allowed"), &[Sandbox, AgentStart], ""),
        ("/nesting/kvm", json!(false), &[Sandbox, AgentStart], ""),
    ];
    for (pointer, value, admitted_on, field) in cases {
        let spec = parse(&with_value("local", pointer, &value));
        for path in LAUNCH_PATHS {
            // An unnamed path is admitted only what both paths enforce.
            let admitted = match path {
                Some(path) => admitted_on.contains(&path),
                None => [Sandbox, AgentStart].iter().all(|p| admitted_on.contains(p)),
            };
            match admit_on_linux_host(&spec, &local_admission(path)) {
                Ok(Admitted::LinuxLocal(lowering)) if admitted => {
                    assert_eq!(
                        lowering.tmpfs_size_bytes,
                        spec.filesystem.tmpfs_size.bytes()
                    );
                    assert_eq!(
                        (lowering.containers, lowering.vms, lowering.kvm),
                        (spec.nesting.containers, spec.nesting.vms, spec.nesting.kvm),
                        "{pointer}"
                    );
                    assert_eq!(lowering.debug, spec.process.debug, "{pointer}");
                    assert_eq!(
                        lowering.allow_escape,
                        spec.escape == ah_domain_types::sandbox::EscapePolicy::Allowed,
                        "{pointer}"
                    );
                }
                Err(refusal) if !admitted => {
                    assert_eq!(refusal.field, field, "{pointer} = {value} on {path:?}");
                    assert_eq!(refusal.backend.as_str(), "local");
                    let text = refusal.to_string();
                    assert!(
                        text.contains(&format!("`{field}`"))
                            && text.contains("not enforced on this backend yet"),
                        "{text}"
                    );
                }
                other => panic!(
                    "local {pointer} = {value} on {path:?}: expected admitted = {admitted}, got \
                     {other:?}"
                ),
            }
        }
    }
    // The refusal names the value and the default.
    let refusal = admit_on_linux_host(
        &parse(&with_value("local", "/process/debug", &json!(false))),
        &local_admission(Some(Sandbox)),
    )
    .expect_err("debug = false");
    assert!(
        refusal.reason.contains("process.debug = false")
            && refusal.reason.contains("only the default, true,"),
        "{refusal}"
    );
}

/// The comparison is with the defaults the launch names, not with fixed
/// values: against defaults with `containers`, `kvm` and `debug` off and
/// executable mappings denied, turning each on (or allowing mappings) is a
/// value the path enforces where measured so, and `containers = true` is
/// still refused on `ah agent start`, which hides `/dev/fuse` whatever it
/// says.
#[test]
fn linux_local_compares_with_the_defaults_it_is_given() {
    use LinuxLocalLaunchPath::{AgentStart, Sandbox};
    let mut tight = defaults_json("local");
    tight["nesting"] = json!({ "containers": false, "vms": true, "kvm": false });
    tight["process"] =
        json!({ "debug": false, "mmap_exec": { "policy": "deny", "allowlist": [] } });
    let defaults = parse(&tight);
    let given = |path| LinuxHostAdmission {
        defaults: Some(defaults.clone()),
        launch_path: Some(path),
        ..admission("local")
    };
    for path in [Sandbox, AgentStart] {
        admit_on_linux_host(&defaults, &given(path)).expect("the defaults");
        for (pointer, value) in [
            ("/process/debug", json!(true)),
            (
                "/process/mmap_exec",
                json!({ "policy": "allow", "allowlist": [] }),
            ),
            ("/nesting/kvm", json!(true)),
        ] {
            let mut doc = tight.clone();
            let (parent, key) = pointer.rsplit_once('/').expect("a parent");
            doc.pointer_mut(parent)
                .and_then(Value::as_object_mut)
                .expect(pointer)
                .insert(key.to_string(), value.clone());
            admit_on_linux_host(&parse(&doc), &given(path))
                .unwrap_or_else(|r| panic!("{pointer} = {value} on {path:?}: {r}"));
        }
    }
    let mut doc = tight.clone();
    doc["nesting"]["containers"] = json!(true);
    admit_on_linux_host(&parse(&doc), &given(Sandbox)).expect("ah sandbox exposes /dev/fuse");
    let refusal = admit_on_linux_host(&parse(&doc), &given(AgentStart))
        .expect_err("ah agent start hides /dev/fuse");
    assert_eq!(refusal.field, "nesting.containers");
}

/// A spec needs its kind's defaults, a `local` one as a guest does; without
/// them, or with another kind's, it is refused naming `backend` rather than
/// admitted blind.
#[test]
fn a_spec_without_its_kinds_defaults_is_refused_naming_backend() {
    for (kind, other) in [("devcontainer", "vm"), ("local", "devcontainer")] {
        let spec = parse(&defaults_json(kind));
        let refusal =
            admit_on_linux_host(&spec, &LinuxHostAdmission::default()).expect_err("no defaults");
        assert_eq!(refusal.field, "backend", "{kind}");
        let refusal = admit_on_linux_host(&spec, &admission(other)).expect_err("other defaults");
        assert_eq!(refusal.field, "backend", "{kind}");
    }
}

/// `disabled` enforces nothing and admits every spec.
#[test]
fn disabled_admits_every_spec() {
    let mut doc = defaults_json("local");
    doc["backend"] = json!({ "kind": "disabled" });
    doc["network"] = json!({ "mode": "brokered" });
    assert_eq!(
        admit_on_linux_host(&parse(&doc), &LinuxHostAdmission::default()),
        Ok(Admitted::Host)
    );
}

const SEED: [u8; 32] = [0x5au8; 32];
const SUITE: &str = "sha256:sbp-m4-suite";
const IMPL: &str = "sha256:sbp-m4-impl";
const DAY: i64 = 24 * 60 * 60 * 1000;

fn now() -> UnixMillis {
    UnixMillis::parse_rfc3339("2026-12-01T00:00:00Z").expect("fixture instant")
}

/// A witness for `third_party_native_minimal_v1` at `version` on a Linux
/// host, from the real gate.
fn witness(version: &str) -> NativeRoutingWitness {
    let artifact = SandboxConformanceArtifact {
        profile_name: THIRD_PARTY_PROFILE_NAME.to_string(),
        profile_version: version.to_string(),
        os: ConformanceOs::Linux,
        kernel_build: "6.18.0".to_string(),
        sandbox_impl_digest: IMPL.to_string(),
        test_suite_digest: SUITE.to_string(),
        result: ConformanceResult::Pass,
        produced_at: now().saturating_add_millis(-DAY).to_rfc3339(),
        expires_at: now().saturating_add_millis(10 * DAY).to_rfc3339(),
    };
    let payload = artifact.to_canonical_json();
    let signed =
        UnverifiedArtifact::new(payload.clone(), sign_conformance_payload(&SEED, &payload));
    let policy = GrantRouterPolicy {
        trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
        max_artifact_age_millis: 30 * DAY,
        ..GrantRouterPolicy::empty()
    }
    .accepting(AcceptedSuite::fully_covering(
        SUITE,
        IsolationMechanism::LinuxNamespacesSeccompLandlock,
    ));
    let host = HostFacts {
        os: ConformanceOs::Linux,
        kernel_build: "6.18.0".to_string(),
        deployed_sandbox_impl_digest: IMPL.to_string(),
    };
    gate_native_routing(
        &ProfileSelection::ThirdPartyNativeMinimal {
            version: version.to_string(),
        },
        Some(signed),
        &policy,
        &host,
        now(),
    )
    .expect("the fixture artifact passes the gate")
}

/// The gated cell: Linux `local` admits a confinement spec only with the
/// router's witness for exactly that profile version; a witness for another
/// version is refused, and a guest refuses it even with a witness.
#[test]
fn confinement_is_admitted_only_with_a_matching_witness() {
    let spec = with_row("local", MatrixRow::Confinement);
    let matching = witness(THIRD_PARTY_PROFILE_VERSION);
    let mut admission = admission("local");
    admission.witness = Some(&matching);
    assert!(matches!(
        admit_on_linux_host(&spec, &admission),
        Ok(Admitted::LinuxLocal(_))
    ));

    let other = witness("0.9.9");
    admission.witness = Some(&other);
    let refusal = admit_on_linux_host(&spec, &admission).expect_err("another version");
    assert_eq!(refusal.field, "confinement");

    let mut guest = self::admission("devcontainer");
    guest.witness = Some(&matching);
    let refusal = admit_on_linux_host(&with_row("devcontainer", MatrixRow::Confinement), &guest)
        .expect_err("a guest never runs a confinement");
    assert_eq!(refusal.field, "confinement");
}

/// An `allowlist` that admits nothing lowers to no uplink at all, as `none`
/// does: sandbox-core installs its egress firewall only for a non-empty list,
/// so an uplink without one would be unrestricted. Control: an allowlist of
/// one address range is an uplink behind the firewall, carrying the range.
#[cfg(target_os = "linux")]
#[test]
fn an_empty_allowlist_lowers_to_no_uplink() {
    let lower = |network: Value| {
        let mut doc = defaults_json("local");
        doc["network"] = network;
        match admit_on_linux_host(&parse(&doc), &admission("local")) {
            Ok(Admitted::LinuxLocal(lowering)) => lowering.egress(false).expect("egress settings"),
            other => panic!("local must admit an allowlist: {other:?}"),
        }
    };
    let empty = lower(json!({ "mode": "allowlist", "hosts": [], "cidrs": [] }));
    assert!(
        !empty.allow_internet && empty.hosts.is_empty() && empty.networks.is_empty(),
        "an empty allowlist must not be an uplink: {empty:?}"
    );
    let one_range = lower(json!({ "mode": "allowlist", "hosts": [], "cidrs": ["192.0.2.0/24"] }));
    assert!(
        one_range.allow_internet && one_range.networks.len() == 1,
        "{one_range:?}"
    );
}

/// The lowering keeps Agent Harbor's state out of the user's hidden paths
/// and carries each admitted field.
#[test]
fn the_local_lowering_carries_each_admitted_field() {
    let mut doc = defaults_json("local");
    doc["filesystem"]["hidden_paths"] = json!([SENSITIVE, "/srv/secret"]);
    doc["filesystem"]["host_view"] = json!("none");
    doc["filesystem"]["access"] = json!("static");
    doc["network"] =
        json!({ "mode": "allowlist", "hosts": ["*.example.com"], "cidrs": ["192.0.2.0/24"] });
    doc["limits"]["cpu_max"] = json!({ "quota_us": 50000, "period_us": 100000 });
    let Ok(Admitted::LinuxLocal(lowering)) = admit_on_linux_host(&parse(&doc), &admission("local"))
    else {
        panic!("admitted");
    };
    assert_eq!(lowering.blacklist_paths, vec![PathBuf::from("/srv/secret")]);
    assert_eq!(lowering.sensitive_paths, vec![PathBuf::from(SENSITIVE)]);
    assert!(lowering.static_mode);
    assert_eq!(lowering.host_view, HostView::None);
    assert_eq!(
        lowering.network,
        crate::linux_local::LinuxNetwork::Allowlist {
            hosts: vec!["*.example.com".to_string()],
            networks: vec![("192.0.2.0".parse().expect("ip"), 24)],
        }
    );
    assert!(!lowering.unrestricted_network());
    assert_eq!(lowering.limits.pids_max, Some(4096));
    assert_eq!(lowering.limits.cpu_max, Some((50000, 100000)));
    let view = lowering.readable_view().expect("none restricts the view");
    assert!(view.contains(&PathBuf::from("/nix/store")));
    assert!(!view.contains(&PathBuf::from("/etc")), "none hides /etc");
}
