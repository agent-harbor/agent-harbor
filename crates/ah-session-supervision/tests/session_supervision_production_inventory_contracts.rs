// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The production launch inventory of Agent Session Supervision
//! (`specs/Agent-Session-Supervision.md` §3.1 and §4: every launch surface is
//! admitted through the coordinator, recorded as unmanaged with the
//! deliverable that routes it, or sits behind the capability boundary),
//! exercised through the public validator
//! `validate_production_launch_inventory`.
//!
//! The crate's unit test of the inventory
//! (`production_inventory::tests::test_session_supervision_launch_inventory_surfaces_admitted_or_unmanaged`)
//! refuses a managed surface that bypasses the coordinator and an unmanaged
//! one with no owner. These tests add the classes it leaves unrefused: an
//! internal launch primitive outside the capability boundary, an out-of-scope
//! classification of a surface AH launches, and an unmanaged surface to be
//! routed to an adapter other than the managed one.
//!
//! Each test names the cargo-mutants mutants of `ah-session-supervision` it
//! was written to kill, which the earlier tests of the crate let survive.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

use ah_session_supervision::{
    PRODUCTION_LAUNCH_INVENTORY, ProductionLaunchClassification, ProductionLaunchInventoryEntry,
    ProductionLaunchSurface, validate_production_launch_inventory,
};

/// An adapter no surface may name: a launcher a surface owns itself.
const SURFACE_OWNED_ADAPTER: &str = "legacy::SurfaceOwnedLauncher";

/// The unique log of one test run, under
/// `target/test-logs/ah-session-supervision/production-inventory-contracts/`;
/// every failure names it.
struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/production-inventory-contracts");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

/// The production inventory with the entry of `surface` changed by `change`.
fn with_entry(
    surface: ProductionLaunchSurface,
    change: impl FnOnce(&mut ProductionLaunchInventoryEntry),
) -> Vec<ProductionLaunchInventoryEntry> {
    let mut entries = PRODUCTION_LAUNCH_INVENTORY.to_vec();
    let entry = entries
        .iter_mut()
        .find(|entry| entry.surface == surface)
        .expect("surface in the production inventory");
    change(entry);
    entries
}

/// Checks that the validator refuses `entries` with a reason containing
/// `reason`, recording the verdict in `log`.
fn assert_refused(
    log: &TestLog,
    case: &str,
    entries: &[ProductionLaunchInventoryEntry],
    reason: &str,
) {
    let verdict = validate_production_launch_inventory(entries);
    log.record(format!("{case}: {verdict:?}"));
    match verdict {
        Err(message) if message.contains(reason) => {}
        other => panic!(
            "{case} is refused with \"{reason}\", got {other:?}; {}",
            log.hint()
        ),
    }
}

/// An internal launch primitive is callable only by an adapter that is
/// already capable: an entry classified `InternalCapabilityRequired` that
/// names any other adapter is refused, for every internal primitive of the
/// production inventory.
///
/// Kills `production_inventory.rs:383:46: replace match guard
/// entry.shared_adapter != CAPABILITY_BOUNDARY with false in
/// validate_classification`: with the mutant such an entry falls through to
/// the arm that accepts internal primitives unchecked.
#[test]
fn test_session_supervision_internal_launch_primitive_outside_the_capability_boundary_is_refused() {
    let log = TestLog::new(
        "test_session_supervision_internal_launch_primitive_outside_the_capability_boundary_is_refused",
    );
    let accepted = validate_production_launch_inventory(PRODUCTION_LAUNCH_INVENTORY);
    log.record(format!("production inventory: {accepted:?}"));
    assert_eq!(
        accepted,
        Ok(()),
        "the production inventory is the accepted control; {}",
        log.hint()
    );

    let internal: Vec<ProductionLaunchSurface> = PRODUCTION_LAUNCH_INVENTORY
        .iter()
        .filter(|entry| {
            entry.classification == ProductionLaunchClassification::InternalCapabilityRequired
        })
        .map(|entry| entry.surface)
        .collect();
    log.record(format!("internal primitives: {internal:?}"));
    assert!(
        !internal.is_empty(),
        "the production inventory classifies internal launch primitives; {}",
        log.hint()
    );
    for surface in internal {
        for adapter in [
            SURFACE_OWNED_ADAPTER,
            "ah_session_supervision::ManagedLaunchCoordinator",
        ] {
            let outside = with_entry(surface, |entry| entry.shared_adapter = adapter);
            assert_refused(
                &log,
                &format!("{surface:?} behind {adapter}"),
                &outside,
                "lacks the capability boundary",
            );
        }
    }
}

/// Only the wholly external vendor process is out of scope, and an unmanaged
/// surface is to be routed to the managed adapter: an out-of-scope
/// classification of any surface AH launches, and an unmanaged entry naming
/// another adapter, are refused.
///
/// Kills no sampled survivor by itself; it pins the two refusals of the
/// validator that no earlier test draws, beside the one above.
#[test]
fn test_session_supervision_out_of_scope_and_misrouted_launch_surfaces_are_refused() {
    let log = TestLog::new(
        "test_session_supervision_out_of_scope_and_misrouted_launch_surfaces_are_refused",
    );
    let out_of_scope = with_entry(ProductionLaunchSurface::RestFreshTask, |entry| {
        entry.classification = ProductionLaunchClassification::ExternalVendorOwned;
    });
    assert_refused(
        &log,
        "the REST first launch filed as vendor-owned",
        &out_of_scope,
        "only a wholly external vendor process may be out of scope",
    );

    let unmanaged: Vec<ProductionLaunchSurface> = PRODUCTION_LAUNCH_INVENTORY
        .iter()
        .filter(|entry| {
            matches!(
                entry.classification,
                ProductionLaunchClassification::UnmanagedUntilRouted { .. }
            )
        })
        .map(|entry| entry.surface)
        .collect();
    log.record(format!("unmanaged surfaces: {unmanaged:?}"));
    assert!(
        !unmanaged.is_empty(),
        "the production inventory records unmanaged surfaces; {}",
        log.hint()
    );
    for surface in unmanaged {
        let misrouted = with_entry(surface, |entry| {
            entry.shared_adapter = SURFACE_OWNED_ADAPTER
        });
        assert_refused(
            &log,
            &format!("{surface:?} to be routed to {SURFACE_OWNED_ADAPTER}"),
            &misrouted,
            "must be routed to",
        );
    }
}
