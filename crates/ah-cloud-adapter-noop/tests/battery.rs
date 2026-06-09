// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration test: run the contract-test battery against the
//! reference no-op adapter. Lives in the noop crate because Cargo
//! only exposes `CARGO_BIN_EXE_<name>` env vars to integration tests
//! in the same package as the binary they reference.

use ah_cloud_adapter_proto::contract_test_battery;
use std::path::PathBuf;

#[test]
fn noop_adapter_passes_full_contract_battery() {
    let bin = PathBuf::from(env!("CARGO_BIN_EXE_ah-cloud-noop"));
    assert!(
        bin.exists(),
        "expected the cargo-built noop binary at {}",
        bin.display()
    );

    let report = contract_test_battery(&bin);
    if !report.all_passed() {
        let mut msg = format!(
            "contract battery failed for {}/{} op(s):\n",
            report.failed_ops().len(),
            report.ops.len()
        );
        for op in &report.ops {
            msg.push_str(&format!(
                "  [{}] {}: {}\n",
                if op.passed { "PASS" } else { "FAIL" },
                op.op,
                op.detail
            ));
        }
        panic!("{msg}");
    }

    // 14 op rows = 13 canonical ops + 1 negative protocol-error case.
    assert_eq!(
        report.ops.len(),
        14,
        "expected 14 op rows (13 canonical + 1 negative), got {}",
        report.ops.len()
    );
}
