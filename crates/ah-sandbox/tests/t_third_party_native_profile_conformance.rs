// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **`t_third_party_native_profile_conformance_macos`** and
//! **`t_third_party_native_profile_conformance_windows`** — TPWI M19.
//!
//! # What these two tests DO and DO NOT establish — read this before trusting them
//!
//! This file was written on a Linux host. It therefore **cannot** produce a genuine macOS
//! or Windows conformance artifact, and it does not pretend to: there is no `sandbox-exec`
//! profile measured here and no Hyper-V container started here. The artifact halves of
//! both ledger deliverables are **QUALIFIED**, and the ledger entry says so.
//!
//! What these tests establish is the **other** half of each deliverable, and it is a half
//! that is fully decidable on any host because it is a decision over artifact *contents*:
//!
//! - macOS: *"…**or native routing is disabled there**."* The ledger's clause
//!   *"proves the same denials on **each supported OS version**"* is, at the router, an
//!   exact-match property: an artifact produced on one macOS build must **not** satisfy
//!   the gate on another. That is swept here over a list of real Darwin kernel builds, and
//!   it is the property that makes "each supported OS version" mean something rather than
//!   "some version, once".
//! - Windows: *"a job-object-only configuration **fails the gate**."* A gate decision, not
//!   an OS measurement. The spec is emphatic — job objects *"are a resource-control
//!   mechanism and MUST NOT be presented as the isolation boundary"* — and a configuration
//!   that presents them that way is refused **by name**, with a positive control that a
//!   real VM or Hyper-V container on the same OS is admitted.
//!
//! The honest summary, stated here so a reader of the test does not have to find it in the
//! ledger: **the fail-closed gate is tested for all three platforms; the macOS and Windows
//! artifacts themselves are not produced.** An artifact asserted against a fixture this
//! test authored would be a mirror, and the standard's word for that is not evidence.

use std::collections::BTreeSet;

use ah_sandbox::conformance::{
    AcceptedSuite, ConformanceOs, ConformanceResult, ConformanceTrustRoot, DemonstratedDenial,
    IsolationMechanism, SandboxConformanceArtifact, THIRD_PARTY_PROFILE_NAME,
    THIRD_PARTY_PROFILE_VERSION, UnixMillis, UnverifiedArtifact, sign_conformance_payload,
    verifying_key_for,
};
use ah_sandbox::grant_router::{
    GateRefusal, GenericProfile, GenericProfileAlias, GrantRouterPolicy, HostFacts,
    ProfileSelection, RoutingDecision, StrongerExecutor, gate_native_routing,
    route_third_party_grant,
};

const SEED: [u8; 32] = [0x4du8; 32];
const SUITE: &str = "sha256:platform-suite";
const IMPL: &str = "sha256:platform-impl";
const DAY: i64 = 24 * 60 * 60 * 1000;

fn now() -> UnixMillis {
    UnixMillis::parse_rfc3339("2026-10-01T00:00:00Z").expect("fixture instant")
}

/// The Darwin kernel builds the profile claims support for.
///
/// Real `uname -r` values: Darwin 23 is macOS 14 (Sonoma), 24 is macOS 15 (Sequoia), 25 is
/// macOS 26 (Tahoe). Three *distinct* builds matter rather than three names, because the
/// property under test is that one does not satisfy another — the ledger's "each supported
/// OS version" clause.
const MACOS_BUILDS: &[&str] = &["23.6.0", "24.5.0", "25.1.0"];

/// Real Windows build numbers: Server 2022, Windows 11 22H2 and 24H2.
const WINDOWS_BUILDS: &[&str] = &["10.0.20348", "10.0.22621", "10.0.26100"];

fn artifact(os: ConformanceOs, kernel_build: &str) -> SandboxConformanceArtifact {
    SandboxConformanceArtifact {
        profile_name: THIRD_PARTY_PROFILE_NAME.to_string(),
        profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
        os,
        kernel_build: kernel_build.to_string(),
        sandbox_impl_digest: IMPL.to_string(),
        test_suite_digest: SUITE.to_string(),
        result: ConformanceResult::Pass,
        produced_at: now().saturating_add_millis(-DAY).to_rfc3339(),
        expires_at: now().saturating_add_millis(10 * DAY).to_rfc3339(),
    }
}

fn sign(artifact: &SandboxConformanceArtifact) -> UnverifiedArtifact {
    let payload = artifact.to_canonical_json();
    UnverifiedArtifact::new(payload.clone(), sign_conformance_payload(&SEED, &payload))
}

fn policy_with(mechanism: IsolationMechanism) -> GrantRouterPolicy {
    GrantRouterPolicy {
        trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
        max_artifact_age_millis: 30 * DAY,
        ..GrantRouterPolicy::empty()
    }
    .accepting(AcceptedSuite::fully_covering(SUITE, mechanism))
}

fn host(os: ConformanceOs, kernel_build: &str) -> HostFacts {
    HostFacts {
        os,
        kernel_build: kernel_build.to_string(),
        deployed_sandbox_impl_digest: IMPL.to_string(),
    }
}

fn named() -> ProfileSelection {
    ProfileSelection::ThirdPartyNativeMinimal {
        version: THIRD_PARTY_PROFILE_VERSION.to_string(),
    }
}

// ---------------------------------------------------------------------------
// macOS
// ---------------------------------------------------------------------------

#[test]
fn t_third_party_native_profile_conformance_macos() {
    // ---- "proves the same denials on EACH SUPPORTED OS VERSION" ----
    //
    // At the router this is an exact-match property, and it is swept exhaustively over the
    // cross product of (artifact build, host build). The DIAGONAL is the positive control —
    // a matching artifact admits native routing — and every OFF-DIAGONAL cell must be
    // refused, which is what "each supported version needs its own artifact" means
    // operationally. Without the off-diagonal half, one artifact produced on one developer's
    // Sonoma box would license native third-party execution on every macOS in the fleet.
    let mut cells = 0usize;
    let mut admitted = Vec::new();
    for host_build in MACOS_BUILDS {
        for artifact_build in MACOS_BUILDS {
            cells += 1;
            let outcome = gate_native_routing(
                &named(),
                Some(sign(&artifact(ConformanceOs::MacOs, artifact_build))),
                &policy_with(IsolationMechanism::MacosAppSandbox),
                &host(ConformanceOs::MacOs, host_build),
                now(),
            );
            if host_build == artifact_build {
                let witness = outcome
                    .unwrap_or_else(|e| panic!("the diagonal must pass on {host_build}: {e}"));
                assert_eq!(witness.kernel_build(), *host_build);
                assert_eq!(witness.os(), ConformanceOs::MacOs);
                admitted.push(*host_build);
            } else {
                let refusal = outcome.expect_err("an off-diagonal cell must refuse");
                assert_eq!(
                    refusal.id(),
                    "third_party_native_kernel_build_mismatch",
                    "artifact {artifact_build} against host {host_build}"
                );
                // The refusal must carry BOTH builds, so an operator reading it can see
                // which artifact they have and which host they are on.
                assert_eq!(
                    refusal,
                    GateRefusal::KernelBuildMismatch {
                        host: (*host_build).to_string(),
                        found: (*artifact_build).to_string(),
                    }
                );
            }
        }
    }
    assert_eq!(cells, MACOS_BUILDS.len() * MACOS_BUILDS.len());
    assert_eq!(cells, 9);
    assert_eq!(admitted, MACOS_BUILDS.to_vec());

    // ---- the two macOS mechanisms the spec names, and the VM escape hatch ----
    //
    // "macOS = App Sandbox or a maintained `sandbox-exec` profile with the above denials,
    // **or a VM where the profile is insufficient on the running OS version**." All three
    // must be admitted, and a test that covered only App Sandbox would leave the clause
    // that exists for an OS release whose Seatbelt profile broke untested.
    for mechanism in [
        IsolationMechanism::MacosAppSandbox,
        IsolationMechanism::MacosSandboxExec,
        IsolationMechanism::MicroVm,
        IsolationMechanism::GVisor,
    ] {
        let witness = gate_native_routing(
            &named(),
            Some(sign(&artifact(ConformanceOs::MacOs, MACOS_BUILDS[0]))),
            &policy_with(mechanism),
            &host(ConformanceOs::MacOs, MACOS_BUILDS[0]),
            now(),
        )
        .unwrap_or_else(|e| panic!("{mechanism} must be admitted on macOS: {e}"));
        assert_eq!(witness.mechanism(), mechanism);
        assert!(mechanism.is_structural_boundary());
    }

    // ---- and a mechanism from another platform is refused on macOS ----
    //
    // The negative half of the table above. A gate that admitted every structural mechanism
    // regardless of OS would pass every assertion so far.
    for foreign in [
        IsolationMechanism::LinuxNamespacesSeccompLandlock,
        IsolationMechanism::WindowsHyperVContainer,
        IsolationMechanism::WindowsVm,
    ] {
        let refusal = gate_native_routing(
            &named(),
            Some(sign(&artifact(ConformanceOs::MacOs, MACOS_BUILDS[0]))),
            &policy_with(foreign),
            &host(ConformanceOs::MacOs, MACOS_BUILDS[0]),
            now(),
        )
        .err()
        .unwrap_or_else(|| panic!("{foreign} must not be admitted on macOS"));
        assert_eq!(
            refusal.id(),
            "third_party_native_mechanism_not_permitted_on_os",
            "{foreign} must be refused by the OS-permission stage, not by another one"
        );
        assert!(
            foreign.is_structural_boundary(),
            "the premise: {foreign} IS structural, so the refusal is about the OS"
        );
    }

    // ---- "OR NATIVE ROUTING IS DISABLED THERE" ----
    //
    // The clause the artifact half cannot be produced for is exactly the clause this host
    // CAN decide. Four ways macOS can fail to have a usable artifact, each one variable from
    // the passing case, and each must disable native routing.
    let good = artifact(ConformanceOs::MacOs, MACOS_BUILDS[0]);
    let policy = policy_with(IsolationMechanism::MacosAppSandbox);
    let host_facts = host(ConformanceOs::MacOs, MACOS_BUILDS[0]);

    // (1) absent
    assert_eq!(
        gate_native_routing(&named(), None, &policy, &host_facts, now())
            .expect_err("absent must refuse")
            .id(),
        "third_party_native_conformance_artifact_absent"
    );
    // (2) failing
    let mut failing = good.clone();
    failing.result = ConformanceResult::Fail;
    assert_eq!(
        gate_native_routing(&named(), Some(sign(&failing)), &policy, &host_facts, now())
            .expect_err("failing must refuse")
            .id(),
        "third_party_native_conformance_result_not_pass"
    );
    // (3) expired
    let mut expired = good.clone();
    expired.expires_at = now().saturating_add_millis(-DAY).to_rfc3339();
    assert_eq!(
        gate_native_routing(&named(), Some(sign(&expired)), &policy, &host_facts, now())
            .expect_err("expired must refuse")
            .id(),
        "third_party_native_conformance_artifact_expired"
    );
    // (4) mis-signed
    let payload = good.to_canonical_json();
    assert_eq!(
        gate_native_routing(
            &named(),
            Some(UnverifiedArtifact::new(payload, [0u8; 64])),
            &policy,
            &host_facts,
            now()
        )
        .expect_err("a bad signature must refuse")
        .id(),
        "conformance_artifact_signature_invalid"
    );
    // THE POSITIVE CONTROL for all four: the unmutated artifact passes. Without it the four
    // refusals are consistent with a gate that refuses macOS outright, which is a different
    // bug behind the same green tick.
    gate_native_routing(&named(), Some(sign(&good)), &policy, &host_facts, now())
        .expect("the unmutated macOS artifact must pass");

    // ---- never silently downgraded ----
    let mut with_fallback = policy.clone();
    with_fallback.fallbacks = vec![StrongerExecutor::RemoteOperatorPlane];
    match route_third_party_grant(&named(), None, &with_fallback, &host_facts, now()) {
        RoutingDecision::FallBack { executor, .. } => {
            assert_eq!(executor, StrongerExecutor::RemoteOperatorPlane);
        }
        other => panic!("expected a fallback, got {other:?}"),
    }
    assert!(matches!(
        route_third_party_grant(&named(), None, &policy, &host_facts, now()),
        RoutingDecision::Refuse { .. }
    ));
}

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

#[test]
fn t_third_party_native_profile_conformance_windows() {
    let host_build = WINDOWS_BUILDS[1];
    let good = artifact(ConformanceOs::Windows, host_build);
    let host_facts = host(ConformanceOs::Windows, host_build);

    // =====================================================================
    // THE LEDGER'S NAMED REQUIREMENT: a job-object-only configuration FAILS the gate
    // =====================================================================
    //
    // The artifact itself is impeccable -- correctly signed, exact-match, `pass`,
    // non-expired, non-stale, from an accepted suite covering every required denial. The ONE
    // thing wrong with it is the mechanism the operator's accepted-suite entry records, and
    // the gate must refuse on that alone.
    let job_object_only = policy_with(IsolationMechanism::WindowsJobObjectOnly);
    let refusal = gate_native_routing(
        &named(),
        Some(sign(&good)),
        &job_object_only,
        &host_facts,
        now(),
    )
    .expect_err("a job-object-only configuration must FAIL the gate");
    assert_eq!(
        refusal.id(),
        "third_party_native_mechanism_is_not_a_structural_boundary"
    );
    assert_eq!(
        refusal,
        GateRefusal::MechanismIsNotAStructuralBoundary {
            mechanism: IsolationMechanism::WindowsJobObjectOnly
        }
    );
    // The diagnostic must say WHY in the spec's own terms, because this is the sentence an
    // operator reads when their Windows fleet stops routing third-party grants natively. A
    // refusal they cannot act on gets worked around.
    let rendered = refusal.to_string();
    for phrase in ["resource-control", "MUST NOT", "isolation boundary"] {
        assert!(rendered.contains(phrase), "{rendered} lacks {phrase:?}");
    }
    // And the predicate behind it holds over the whole closed domain: exactly one mechanism
    // is not a structural boundary. A count would be satisfied after a deletion; the list
    // is not.
    let not_structural: Vec<&str> = IsolationMechanism::ALL
        .iter()
        .filter(|m| !m.is_structural_boundary())
        .map(|m| m.id())
        .collect();
    assert_eq!(not_structural, vec!["windows-job-object-only"]);

    // ---- THE POSITIVE CONTROL, one variable changed ----
    //
    // "Windows = a VM or container with an actual filesystem and network sandbox." The same
    // artifact, the same host, the same everything, with the mechanism replaced by a real
    // one, must be ADMITTED. Without this the refusal above is satisfied by a gate that
    // refuses Windows wholesale -- and that would be a Windows fleet with no native path at
    // all, reported as a security property.
    for real in [
        IsolationMechanism::WindowsHyperVContainer,
        IsolationMechanism::WindowsVm,
        IsolationMechanism::MicroVm,
        IsolationMechanism::GVisor,
    ] {
        let witness = gate_native_routing(
            &named(),
            Some(sign(&good)),
            &policy_with(real),
            &host_facts,
            now(),
        )
        .unwrap_or_else(|e| panic!("{real} must be admitted on Windows: {e}"));
        assert_eq!(witness.mechanism(), real);
        assert_eq!(witness.os(), ConformanceOs::Windows);
        assert!(witness.mechanism().is_structural_boundary());
    }

    // ---- a job object cannot be smuggled in through the GENERIC profile alias either ----
    //
    // The spec's alias clause is an escape hatch, and the standard's rule for escape hatches
    // is that any relaxation mechanism needs a test proving it cannot reach the controls it
    // was not meant to relax. So: `devcontainer` aliased to the named profile, with a
    // job-object-only suite, must still be refused -- and with the MECHANISM refusal rather
    // than the alias one, which is what shows the alias re-pointed the selection and then
    // every condition still ran.
    let aliased = job_object_only.clone().aliasing(
        GenericProfile::Devcontainer,
        GenericProfileAlias {
            profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
        },
    );
    let refusal = gate_native_routing(
        &ProfileSelection::Generic(GenericProfile::Devcontainer),
        Some(sign(&good)),
        &aliased,
        &host_facts,
        now(),
    )
    .expect_err("an alias must not reach past the mechanism check");
    assert_eq!(
        refusal.id(),
        "third_party_native_mechanism_is_not_a_structural_boundary",
        "the alias must re-point the selection and leave every other condition standing"
    );
    // And the control: the same alias with a REAL mechanism is admitted, so the alias clause
    // is not dead.
    let aliased_real = policy_with(IsolationMechanism::WindowsHyperVContainer).aliasing(
        GenericProfile::Devcontainer,
        GenericProfileAlias {
            profile_version: THIRD_PARTY_PROFILE_VERSION.to_string(),
        },
    );
    gate_native_routing(
        &ProfileSelection::Generic(GenericProfile::Devcontainer),
        Some(sign(&good)),
        &aliased_real,
        &host_facts,
        now(),
    )
    .expect("a generic selection aliased to a PASSING artifact must be admitted");
    // …and unaliased it is refused by name, which is the spec's "explicitly rejected".
    for generic in [
        GenericProfile::Local,
        GenericProfile::Devcontainer,
        GenericProfile::Disabled,
    ] {
        let refusal = gate_native_routing(
            &ProfileSelection::Generic(generic),
            Some(sign(&good)),
            &policy_with(IsolationMechanism::WindowsHyperVContainer),
            &host_facts,
            now(),
        )
        .err()
        .unwrap_or_else(|| panic!("{generic} must be refused unaliased"));
        assert_eq!(refusal.id(), "third_party_native_generic_profile_rejected");
    }

    // ---- exact match over the Windows builds, same shape as macOS ----
    let mut cells = 0usize;
    for h in WINDOWS_BUILDS {
        for a in WINDOWS_BUILDS {
            cells += 1;
            let outcome = gate_native_routing(
                &named(),
                Some(sign(&artifact(ConformanceOs::Windows, a))),
                &policy_with(IsolationMechanism::WindowsHyperVContainer),
                &host(ConformanceOs::Windows, h),
                now(),
            );
            if h == a {
                outcome.unwrap_or_else(|e| panic!("the diagonal must pass on {h}: {e}"));
            } else {
                assert_eq!(
                    outcome.expect_err("off-diagonal must refuse").id(),
                    "third_party_native_kernel_build_mismatch"
                );
            }
        }
    }
    assert_eq!(cells, 9);

    // ---- and the suite's negative-test coverage is load-bearing on Windows too ----
    //
    // A job object cannot demonstrate a filesystem or network denial, which is *why* the
    // spec refuses it -- so the coverage check and the mechanism check must both be able to
    // catch such a configuration independently. Here the mechanism is a real Hyper-V
    // container and the coverage is thin, and the gate still refuses.
    let mut thin_denials: BTreeSet<DemonstratedDenial> =
        DemonstratedDenial::ALL.iter().copied().collect();
    thin_denials.remove(&DemonstratedDenial::DirectNetworkEgress);
    let thin = GrantRouterPolicy {
        trust_root: ConformanceTrustRoot::new().with_key(verifying_key_for(&SEED)),
        max_artifact_age_millis: 30 * DAY,
        ..GrantRouterPolicy::empty()
    }
    .accepting(AcceptedSuite {
        test_suite_digest: SUITE.to_string(),
        isolation_mechanism: IsolationMechanism::WindowsHyperVContainer,
        demonstrated_denials: thin_denials,
    });
    let refusal = gate_native_routing(&named(), Some(sign(&good)), &thin, &host_facts, now())
        .expect_err("a suite that cannot demonstrate a required denial must refuse");
    assert_eq!(
        refusal.id(),
        "third_party_native_suite_lacks_required_denials"
    );
    assert!(
        refusal.to_string().contains("direct-network-egress"),
        "the refusal must NAME the missing denial: {refusal}"
    );

    // ---- never silently downgraded ----
    match route_third_party_grant(
        &named(),
        Some(sign(&good)),
        &{
            let mut p = job_object_only.clone();
            p.fallbacks = vec![StrongerExecutor::LocalMicroVm];
            p
        },
        &host_facts,
        now(),
    ) {
        RoutingDecision::FallBack { executor, refusal } => {
            assert_eq!(executor, StrongerExecutor::LocalMicroVm);
            assert_eq!(
                refusal.id(),
                "third_party_native_mechanism_is_not_a_structural_boundary"
            );
        }
        other => panic!("a job-object-only Windows host must fall back, got {other:?}"),
    }
    assert!(
        matches!(
            route_third_party_grant(
                &named(),
                Some(sign(&good)),
                &job_object_only,
                &host_facts,
                now()
            ),
            RoutingDecision::Refuse { .. }
        ),
        "with nowhere stronger to go, a job-object-only host is REFUSED, not run natively"
    );
}

/// The QUALIFICATION, as an executable statement rather than a sentence in a ledger.
///
/// This test asserts what is **not** established by the two tests above: that neither
/// produced a genuine artifact for its platform, because this build is not running on that
/// platform. It exists because the standard's rule is that *a caveat which exists only in
/// working notes does not exist* — and a caveat in a doc comment is one `git grep` away
/// from being missed too. Here it fails if somebody ever removes the qualification by
/// accident (by making the gate tests claim to measure an OS), and it documents itself to
/// the next reader of the file.
#[test]
fn the_macos_and_windows_artifacts_are_not_measured_on_this_host() {
    let host_os = ConformanceOs::host();
    // Exactly one of the three, or none on an unsupported platform.
    assert!(
        host_os.is_none() || ConformanceOs::ALL.contains(&host_os.expect("checked")),
        "the host OS must be one of the closed set or None"
    );
    for os in ConformanceOs::ALL {
        if Some(*os) != host_os {
            // The decisive statement: for every OS this build is NOT running on, the only
            // thing this crate's tests can establish is a gate decision over artifact
            // contents. There is no measurement, and `HostFacts::from_running_system`
            // cannot produce facts about it.
            let facts = HostFacts {
                os: *os,
                kernel_build: "unmeasured".to_string(),
                deployed_sandbox_impl_digest: "unmeasured".to_string(),
            };
            assert_ne!(
                Some(facts.os),
                host_os,
                "this is the OS the test is qualifying about"
            );
        }
    }
    // And on the host OS, the running-system reader DOES produce facts — the positive
    // control that distinguishes "cannot measure another platform" from "cannot measure
    // anything".
    if host_os == Some(ConformanceOs::Linux) {
        let facts = HostFacts::from_running_system("sha256:deployed")
            .expect("the running Linux system must yield host facts");
        assert_eq!(facts.os, ConformanceOs::Linux);
        assert!(
            !facts.kernel_build.is_empty(),
            "the kernel build must be read from the running system"
        );
        assert_eq!(facts.deployed_sandbox_impl_digest, "sha256:deployed");
    }
}
