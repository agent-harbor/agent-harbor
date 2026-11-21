// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP7: a prepared starting point delivered as a bundle to a target that
//! offers no reusable images (`specs/Named-Starting-Points.md` § "Transport
//! without images"; NSP-AREQ7, NSP-AREQ6).
//!
//! The starting point is a Reprobuild workspace of three repositories
//! (`alpha`, `beta`, `gamma`), each compiling one C file whose object
//! carries a marker unique to the repository; the backend is the Reprobuild
//! cache backend (whole-workspace) over a real `repro`; the session is
//! contracted to `alpha` and `beta`. The target is a real local Linux VM
//! booted from Canonical's Ubuntu 24.04 cloud image with nothing added: no
//! Nix, no C compiler, no Reprobuild, no Agent Harbor (asserted). The
//! delivery goes through the production path: `export_delivery` (the
//! backend's `export` with `delivery`), then `deliver` (the backend's
//! `inspect`, the session checks, target preparation of the manifest's
//! roots, the copy over SSH, the digest check on the target, the bundle's
//! restore entry).
//!
//! The tests are gated (`AH_NSP7_VM_GATE=1`, `just
//! test-nsp7-bundle-delivery`): they need `/dev/kvm`, QEMU, Nix and a
//! packaged `repro`, take minutes each, and must run outside Agent Harbor's
//! command trace shim. Off the gate they print `SKIP-LOUD … NOT RUN`.
//!
//! allowed_mocks: none. Everything is real: `repro` and its bundles, Nix,
//! Git, gcc, QEMU/KVM, the cloud image, cloud-init, OpenSSH, the backend,
//! the delivery code.

// cspell:ignore RUNQUOTA

mod nsp7_support;

use ah_cache_algebra::protocol::{CacheMode, RootRole};
use ah_named_starting_points::delivery::{
    DEFAULT_TARGET_STAGING, DeliveryBundle, DeliveryError, SessionDelivery, deliver,
};
use nsp7_support::*;

/// The engine's cache decisions that reuse a carried record instead of
/// executing the action (`repro_build_engine`'s `CacheDecision`).
const REUSED: [&str; 2] = ["cdHit", "cdHybridCutoff"];

/// Deliver `bundle` of `delivery` to `vm` through the production path.
fn deliver_to(
    fixture: &Fixture,
    delivery: &SessionDelivery,
    bundle: &DeliveryBundle,
    vm: &mut PlainVm,
) -> Result<ah_named_starting_points::delivery::DeliveryReport, DeliveryError> {
    let started = std::time::Instant::now();
    let result = deliver(
        &fixture.backend,
        delivery,
        bundle,
        &mut vm.target,
        DEFAULT_TARGET_STAGING,
    );
    note(format!(
        "[nsp7] deliver: {:?} after {:?}",
        result.as_ref().map(|_| "ok").map_err(|e| e.to_string()),
        started.elapsed()
    ));
    result
}

fn root(report: &ah_named_starting_points::delivery::DeliveryReport, role: RootRole) -> String {
    report
        .manifest
        .roots
        .iter()
        .find(|r| r.role == role)
        .map(|r| r.path.clone())
        .unwrap_or_else(|| panic!("no {role:?} root"))
}

/// The prepared starting point is exported, delivered, verified and unpacked
/// on a plain VM; building the selected repositories there executes no
/// compile action for the transported artifacts (the engine's report: every
/// action, the engine's own edges included, a hit that did not launch), and
/// their outputs are the exporter's. Negative control: without the
/// delivered cache the same build compiles.
/// @tag nsp7
/// @tag e2e
#[test]
fn e2e_nsp7_bundle_delivery_to_plain_base_vm() {
    if !gate("e2e_nsp7_bundle_delivery_to_plain_base_vm") {
        return;
    }
    let fixture = fixture(true);
    let delivery = fixture.delivery();
    let bundle = fixture.export(&delivery, "session.bundle");
    let manifest = ah_cache_algebra::CacheBackend::inspect(
        &fixture.backend,
        ah_cache_algebra::protocol::InspectParams {
            bundle: bundle.path.display().to_string(),
            digest: bundle.digest.clone(),
        },
    )
    .expect("inspect");
    assert_eq!(manifest.repositories, REMAINING, "{manifest:?}");
    assert!(manifest.software);
    let workspace_root = manifest
        .roots
        .iter()
        .find(|r| r.role == RootRole::Workspace)
        .expect("a workspace root");
    assert_eq!(workspace_root.path, fixture.workspace.display().to_string());

    let mut vm = PlainVm::boot("delivery");
    // Vacuity guard: the target has neither the toolchain nor anything of
    // the bundle before the delivery.
    vm.assert_plain(&manifest.roots);

    let report = deliver_to(&fixture, &delivery, &bundle, &mut vm).expect("deliver");
    note(format!("[nsp7] restore output:\n{}", report.restore_output));
    let activate = report.manifest.activate.clone().expect("an activation script");

    // Vacuity guard, after: the toolchain and the artifacts are present.
    let present = vm.sh(&format!(
        "[ -d /nix/store ] && echo nix\n\
         env -i PATH=/usr/bin:/bin bash -c '. \"$0\" && command -v gcc && command -v repro' '{activate}'\n\
         ls '{ac}' | head -3\n\
         [ -e '{ws}/gamma' ] && echo GAMMA-PRESENT || echo gamma-absent\n",
        ac = root(&report, RootRole::ActionCache),
        ws = fixture.workspace.display()
    ));
    assert!(present.stdout.contains("nix"), "{present:?}");
    assert!(
        present.stdout.contains("/nix/store/") && present.stdout.contains("/bin/gcc"),
        "the toolchain arrived: {present:?}"
    );
    assert!(
        present.stdout.contains("gamma-absent"),
        "the removed repository is not delivered: {present:?}"
    );

    for repo in REMAINING {
        let (status, output, report_json) = vm.build(&activate, &fixture.workspace, repo);
        assert_eq!(
            status, 0,
            "the build of {repo} on the target failed:\n{output}"
        );
        let actions = evidence(&report_json.expect("a build report"));
        note(format!("[nsp7] {repo} on the target: {actions:?}"));
        let compiles: Vec<_> =
            actions.iter().filter(|a| a.id == format!("{repo}-compile")).collect();
        assert_eq!(
            compiles.len(),
            1,
            "the report lists {repo}'s compile: {actions:?}"
        );
        assert!(
            actions.iter().any(|a| a.id.starts_with("__repro_provider_compile")),
            "the report lists the engine's provider compile: {actions:?}"
        );
        // Executed is what the engine reports as launched; reused is a
        // decision taken from a carried record: `cdHit`, or `cdHybridCutoff`
        // (the record matched by content where a restored file's metadata
        // differs; the action completes up to date without running). A miss
        // or a rejected record fails.
        for action in &actions {
            assert!(
                !action.launched && REUSED.contains(&action.decision.as_str()),
                "{repo}: {} executed on the target ({} {}): zero executed compile actions expected",
                action.id,
                action.decision,
                action.miss
            );
        }
        let sum = vm.sh(&format!(
            "sha256sum '{}' | cut -d' ' -f1",
            fixture.workspace.join(repo).join(output_of(repo)).display()
        ));
        assert_eq!(
            format!("sha256:{}", sum.stdout.trim()),
            fixture.output_digest(repo),
            "{repo}'s output on the target is the exporter's"
        );
    }

    // Negative control: without the delivered cache (the action-cache root
    // set aside, the outputs removed) the same build on the same target
    // compiles.
    let ac = root(&report, RootRole::ActionCache);
    let aside = vm.sh(&format!(
        "set -e; mv '{ac}' '{ac}.delivered'; mkdir '{ac}'; rm -rf '{ws}/alpha/out'; echo moved",
        ws = fixture.workspace.display()
    ));
    assert!(aside.stdout.contains("moved"), "{aside:?}");
    let (status, output, report_json) = vm.build(&activate, &fixture.workspace, "alpha");
    assert_eq!(status, 0, "{output}");
    let actions = evidence(&report_json.expect("report"));
    let launched: Vec<_> = actions.iter().filter(|a| a.launched).map(|a| a.id.clone()).collect();
    assert!(
        launched.iter().any(|id| id == "alpha-compile"),
        "without the delivered cache the compile runs: {actions:?}"
    );
}

/// The plain base lacks the build's toolchain; the delivered bundle brings
/// it. The delivered cache makes an unchanged build need no compiler, so the
/// build exercised is the one a session makes after editing a source: it
/// must compile, and it succeeds with the delivered compiler. Negative
/// control: the bundle of the same repositories whose workspace shell
/// carries no C compiler (the software without the toolchain the build
/// needs) is delivered to the same base, and the same edit and build fail
/// naming the missing compiler.
/// @tag nsp7
/// @tag e2e
#[test]
fn e2e_nsp7_toolchain_arrives_with_the_bundle() {
    if !gate("e2e_nsp7_toolchain_arrives_with_the_bundle") {
        return;
    }
    let with_software = fixture(true);
    let bundle = with_software.export(&with_software.delivery(), "with-software.bundle");
    let mut vm = PlainVm::boot("toolchain");
    let toolchain = vm.sh("command -v cc gcc c99 clang || echo no-compiler");
    assert!(
        toolchain.stdout.trim() == "no-compiler",
        "the base has a C compiler: {toolchain:?}"
    );
    let report =
        deliver_to(&with_software, &with_software.delivery(), &bundle, &mut vm).expect("deliver");
    assert!(report.manifest.software);
    let activate = report.manifest.activate.clone().expect("activate");
    let compiler = vm.sh(&format!(
        "env -i PATH=/usr/bin:/bin bash -c '. \"$0\" && command -v gcc' '{activate}'"
    ));
    assert!(
        compiler.stdout.trim().starts_with("/nix/store/"),
        "the compiler the build uses came with the bundle: {compiler:?}"
    );
    edit_source(&mut vm, &with_software.workspace, "alpha");
    let (status, output, report_json) = vm.build(&activate, &with_software.workspace, "alpha");
    assert_eq!(status, 0, "{output}");
    let actions = evidence(&report_json.expect("report"));
    assert!(
        actions.iter().any(|a| a.id == "alpha-compile" && a.launched),
        "the edited source was compiled on the target, with the delivered compiler: {actions:?}"
    );
    drop(vm);

    // Negative control.
    let without = fixture(false);
    let bundle = without.export(&without.delivery(), "without-compiler.bundle");
    let mut vm = PlainVm::boot("no-toolchain");
    let report = deliver_to(&without, &without.delivery(), &bundle, &mut vm).expect("deliver");
    let activate = report.manifest.activate.clone().expect("activate");
    let compiler = vm.sh(&format!(
        "env -i PATH=/usr/bin:/bin bash -c '. \"$0\" && (command -v gcc || command -v cc || echo no-compiler)' '{activate}'"
    ));
    assert_eq!(
        compiler.stdout.trim(),
        "no-compiler",
        "the delivered environment has no compiler: {compiler:?}"
    );
    edit_source(&mut vm, &without.workspace, "alpha");
    let (status, output, _) = vm.build(&activate, &without.workspace, "alpha");
    assert_ne!(
        status, 0,
        "the build cannot succeed without its compiler:\n{output}"
    );
    let names_compiler = output.contains("cc")
        && (output.contains("not found")
            || output.contains("No such file")
            || output.contains("C compiler"));
    assert!(
        names_compiler,
        "the failure names the missing compiler:\n{output}"
    );
}

/// What a session does before it builds: change a source of `repo` on the
/// target, so its compile must run.
fn edit_source(vm: &mut PlainVm, workspace: &std::path::Path, repo: &str) {
    let out = vm.sh(&format!(
        "printf 'int {repo}_edited(void) {{ return 8; }}\\n' >> '{}' && echo edited",
        workspace.join(repo).join(format!("src/{repo}.c")).display()
    ));
    assert!(out.stdout.contains("edited"), "{out:?}");
}

/// A bundle with one flipped byte, one produced for another tenant and one
/// written by a backend of another identity are each refused before
/// anything is unpacked, and the target's cache (every root of the
/// delivery, and `/nix`) is empty before and byte-identical after each.
/// @tag nsp7
/// @tag e2e
#[test]
fn e2e_nsp7_corrupted_or_foreign_bundle_is_rejected() {
    if !gate("e2e_nsp7_corrupted_or_foreign_bundle_is_rejected") {
        return;
    }
    let fixture = fixture(true);
    let delivery = fixture.delivery();
    let good = fixture.export(&delivery, "good.bundle");
    let roots = ah_cache_algebra::CacheBackend::inspect(
        &fixture.backend,
        ah_cache_algebra::protocol::InspectParams {
            bundle: good.path.display().to_string(),
            digest: good.digest.clone(),
        },
    )
    .expect("inspect the good bundle")
    .roots;

    // A flipped byte, in what only the bundle's digest covers.
    let flipped_path = good.path.with_file_name("flipped.bundle");
    let offset = flipped_copy(&good.path, &flipped_path);
    let flipped = DeliveryBundle {
        path: flipped_path,
        digest: good.digest.clone(),
    };

    // Another tenant's bundle of the same selection.
    let other = produce(
        &fixture.backend,
        &fixture.workspace,
        &fixture.revisions,
        &REMAINING,
        "other-org",
    );
    let mut other_delivery = delivery.clone();
    other_delivery.tenant = "other-org".to_string();
    other_delivery.publication_artifact = other.clone();
    other_delivery.session_artifact = other.clone();
    let foreign_tenant = fixture.export(&other_delivery, "other-tenant.bundle");

    // A bundle of the same Reprobuild backend in another mode (another
    // backend identity), over its own store.
    let composable = backend(
        &fixture.base.path().join("composable"),
        CacheMode::Composable,
        &fixture.tools,
    );
    let composable_artifact = produce(
        &composable,
        &fixture.workspace,
        &fixture.revisions,
        &REMAINING,
        TENANT,
    );
    let described = ah_cache_algebra::CacheBackend::describe(&composable).expect("describe");
    let composable_delivery = SessionDelivery {
        backend: ah_cache_algebra::protocol::BundleBackend {
            name: described.name,
            version: described.version,
            mode: described.mode,
        },
        publication_artifact: composable_artifact.clone(),
        session_artifact: composable_artifact.clone(),
        ..delivery.clone()
    };
    let dir = fixture.base.path().join("bundles");
    let foreign_backend = ah_named_starting_points::delivery::export_delivery(
        &composable,
        &composable_delivery,
        &dir.join("other-backend.bundle"),
    )
    .expect("export the composable backend's bundle");

    let mut vm = PlainVm::boot("rejections");
    let (before, listing) = vm.cache_snapshot(&roots);
    // Vacuity guard: the target's cache is empty (no root, no /nix) before.
    for root in roots.iter().map(|r| r.path.as_str()).chain(["/nix"]) {
        assert!(
            listing.contains(&format!("absent {root}")),
            "{root} exists before: {listing}"
        );
    }

    let cases = [
        ("a flipped byte", &flipped, "digest"),
        ("another tenant's bundle", &foreign_tenant, "other-org"),
        ("another backend's bundle", &foreign_backend, "composable"),
    ];
    for (case, bundle, says) in cases {
        let error = deliver_to(&fixture, &delivery, bundle, &mut vm)
            .expect_err(&format!("{case} is refused"));
        let message = error.to_string();
        note(format!("[nsp7] {case}: {message}"));
        assert!(
            matches!(
                error,
                DeliveryError::BundleInvalid { .. } | DeliveryError::ForeignBundle { .. }
            ),
            "{case} is refused as invalid or foreign, before the target: {message}"
        );
        assert!(
            message.contains(says),
            "{case}: the refusal names the cause ({says}): {message}"
        );
        let (after, listing_after) = vm.cache_snapshot(&roots);
        assert_eq!(
            after, before,
            "{case}: the target's cache changed:\n{listing_after}"
        );
        let staged = vm.sh(&format!(
            "[ -e '{DEFAULT_TARGET_STAGING}' ] && echo STAGED || echo clean"
        ));
        assert!(
            staged.stdout.contains("clean"),
            "{case}: something was staged: {staged:?}"
        );
    }
    note(format!("[nsp7] flipped byte at offset {offset}"));

    // Control: the good bundle is delivered to the same target, so the
    // refusals above were not the target's.
    deliver_to(&fixture, &delivery, &good, &mut vm).expect("the good bundle is delivered");
    let (after_good, _) = vm.cache_snapshot(&roots);
    assert_ne!(after_good, before, "a delivery writes the target's cache");
}

/// A contracted session's bundle, listed and scanned (its files and names,
/// every half decompressed, every Git object expanded), holds nothing of the
/// removed repository; the same scan of the bundle of the starting point
/// before contraction finds it.
/// @tag nsp7
/// @tag e2e
#[test]
fn e2e_nsp7_contracted_bundle_contains_no_excluded_content() {
    if !gate("e2e_nsp7_contracted_bundle_contains_no_excluded_content") {
        return;
    }
    let fixture = fixture(true);
    let excluded = marker(EXCLUDED);

    // Vacuity guard: before contraction (the publication's artifact over
    // all three repositories) the scan finds the excluded marker.
    let full_delivery = SessionDelivery {
        session_artifact: fixture.publication.clone(),
        ..fixture.delivery()
    };
    let full = fixture.export(&full_delivery, "before-contraction.bundle");
    let (full_hits, full_listing) = scan_bundle(&full.path, &excluded);
    note(format!("[nsp7] before contraction: {full_hits:?}"));
    assert!(
        full_hits.keys().any(|k| k.contains("native-store")),
        "the full, not contracted, bundle carries gamma's build: {full_hits:?}"
    );
    assert!(
        full_hits.keys().any(|k| k.contains("sources")),
        "the full, not contracted, bundle carries gamma's checkout: {full_hits:?}"
    );
    assert!(!full_listing.is_empty());

    // The contracted session's bundle.
    let delivery = fixture.delivery();
    let contracted = fixture.export(&delivery, "contracted.bundle");
    let (hits, listing) = scan_bundle(&contracted.path, &excluded);
    assert!(
        listing.iter().any(|m| m.contains("native-store")),
        "{listing:?}"
    );
    assert!(
        hits.is_empty(),
        "the contracted bundle holds the excluded marker: {hits:?}"
    );
    // The remaining repositories' markers are there: the scan reads them.
    for repo in REMAINING {
        let (found, _) = scan_bundle(&contracted.path, &marker(repo));
        assert!(
            found.keys().any(|k| k.contains("native-store"))
                && found.keys().any(|k| k.contains("sources")),
            "{repo}'s build and checkout are in the bundle: {found:?}"
        );
    }
}
