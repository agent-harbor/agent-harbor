// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX11 verification: the supervised host's plugin enablement file is a
//! read-only **projection** of the merged `extensions` fragment, regenerated from
//! configuration on reload. Enabling a plugin sets `extensions.<name>.enabled` in
//! the durable fragment; after a simulated restart that empties the in-memory
//! registry, the projection rehydrates the enabled set FROM configuration — it
//! is no longer lost as with the old ephemeral in-memory map.

use std::collections::BTreeMap;
use std::sync::Arc;

use ah_rest_server::plugin_tenancy::{
    regenerate_host_file_from_config, reset, set_plugin_enabled_in_config,
};
use serde::Deserialize;

/// The on-disk shape the supervised host reads.
#[derive(Debug, Deserialize, Default)]
struct EnablementFile {
    tenants: BTreeMap<String, Vec<String>>,
}

fn read_file(path: &std::path::Path) -> EnablementFile {
    serde_json::from_slice(&std::fs::read(path).expect("read enablement file")).expect("parse")
}

#[tokio::test]
async fn verify_enablement_projection_survives_restart() {
    // Point the host enablement file at a temp path (process-isolated under
    // nextest, so the process-global env var is safe here).
    let tmp = tempfile::NamedTempFile::new().expect("temp file");
    let path = tmp.path().to_path_buf();
    // nextest runs each test in its own process, so this process-global env var
    // is isolated to this test.
    std::env::set_var("AH_PLUGIN_HOST_ENABLEMENT_FILE", &path);

    let db = Arc::new(ah_local_db::Database::open_in_memory().await.expect("db"));
    let org = "11111111-1111-1111-1111-111111111111".to_string();

    // Enabling a plugin is a CONFIGURATION write: it sets `extensions.beacon.enabled`
    // in the org's `extensions` fragment.
    set_plugin_enabled_in_config(&db, &org, "beacon", true)
        .await
        .expect("enable in config");

    // On reload the host file is regenerated FROM the merged configuration.
    regenerate_host_file_from_config(&db, std::slice::from_ref(&org))
        .await
        .expect("regenerate host file");
    let written = read_file(&path);
    assert_eq!(
        written.tenants.get(&org).map(Vec::as_slice),
        Some(["beacon".to_string()].as_slice()),
        "the enabled plugin is projected into the host file"
    );

    // Simulate a restart: the ephemeral in-memory registry is cleared and the
    // host file is rewritten from that empty map — the OLD behavior that lost the
    // enablement.
    reset().expect("reset in-memory registry + rewrite empty file");
    let after_restart = read_file(&path);
    assert!(
        after_restart.tenants.is_empty(),
        "the in-memory registry alone carries nothing across a restart"
    );

    // Rehydrate from configuration: because the fragment is the durable source of
    // truth, the projection recovers the enabled set with no in-memory state.
    regenerate_host_file_from_config(&db, std::slice::from_ref(&org))
        .await
        .expect("regenerate host file from config after restart");
    let rehydrated = read_file(&path);
    assert_eq!(
        rehydrated.tenants.get(&org).map(Vec::as_slice),
        Some(["beacon".to_string()].as_slice()),
        "enablement survives restart because it is derived from configuration"
    );
}
