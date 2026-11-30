// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! D3 verification: publisher-provenance is recorded in the on-disk Extension store
//! at install time, so the launch trust tier can distinguish a signature-verified
//! known-publisher install from an unsigned local one.
//!
//! - A local `--from` add records `local-file` / `unsigned` provenance.
//! - A `--marketplace` install records `marketplace` / `known-publisher`
//!   provenance carrying the trust-anchored publisher id and verified identity.
//! - The `.provenance.toml` sidecar is inert: it does not perturb `load_extension`'s
//!   content address, and the store's installed-Extension scan ignores it.

use std::path::Path;

use ah_extensions::manage::{self, ExtensionsScope, TrustPolicy};
use ah_extensions::provenance::{
    ExtensionProvenance, InstallSource, PROVENANCE_SIDECAR, TrustClass,
};
use ah_extensions::{PublisherIdentity, Registry, extensions_store_root, load_extension};
use config_core::paths::Paths;

fn write_extra(dir: &Path, name: &str) {
    std::fs::create_dir_all(dir.join("skills")).unwrap();
    std::fs::write(
        dir.join("extra.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a test extra\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join(format!("skills/{name}.md")), "# skill\n").unwrap();
}

fn scratch_paths(root: &Path) -> Paths {
    Paths {
        system: root.join("system.toml"),
        user: root.join("user.toml"),
        repo: Some(root.join(".agents/config.toml")),
        repo_user: Some(root.join(".agents/config.user.toml")),
        cli_config: None,
    }
}

#[test]
fn install_records_publisher_provenance_in_the_store() {
    let tmp = tempfile::tempdir().unwrap();
    // Isolate the on-disk store; each nextest test runs in its own process.
    std::env::set_var("AH_HOME", tmp.path());
    let cfg = scratch_paths(&tmp.path().join("cfg"));

    // ---- A local `--from` add records UNSIGNED / local-file provenance. ----
    let local_src = tmp.path().join("local-src");
    write_extra(&local_src, "local-extra");
    manage::add_extra(
        &cfg,
        "local-extra",
        Some(&local_src),
        ExtensionsScope::User,
        &TrustPolicy::default(),
    )
    .expect("local add succeeds");

    let local_store_dir = extensions_store_root().join("local-extra");
    let local_prov = ExtensionProvenance::load_from_store_dir(&local_store_dir)
        .expect("local provenance recorded");
    assert_eq!(local_prov.source, InstallSource::LocalFile);
    assert_eq!(local_prov.trust, TrustClass::Unsigned);
    assert!(!local_prov.is_known_publisher());
    assert!(
        local_prov.publisher_id.is_none(),
        "an unsigned local install has no publisher id"
    );
    // The sidecar is `.provenance.toml`, distinct from `extra.toml`.
    assert!(local_store_dir.join(PROVENANCE_SIDECAR).is_file());

    // The sidecar does not perturb the content address: loading the store tree
    // yields the same identity as loading the pristine source directory.
    assert_eq!(
        load_extension(&local_store_dir).unwrap().content_address(),
        load_extension(&local_src).unwrap().content_address(),
        "the provenance sidecar is inert to the content address"
    );

    // ---- A `--marketplace` install records KNOWN-PUBLISHER provenance. ----
    let market_src = tmp.path().join("market-src");
    write_extra(&market_src, "market-extra");
    let market = tmp.path().join("market");
    let registry = Registry::new(&market);
    registry
        .publish(
            &load_extension(&market_src).unwrap(),
            &market_src,
            &PublisherIdentity::generate("metacraft"),
        )
        .unwrap();

    manage::install_extra(
        &cfg,
        "market-extra",
        None,
        ExtensionsScope::User,
        Some(&market),
        &TrustPolicy::default(),
    )
    .expect("marketplace install of a signed, trust-anchored Extension succeeds");

    let market_store_dir = extensions_store_root().join("market-extra");
    let market_prov = ExtensionProvenance::load_from_store_dir(&market_store_dir)
        .expect("marketplace provenance recorded");
    assert_eq!(market_prov.source, InstallSource::Marketplace);
    assert_eq!(market_prov.trust, TrustClass::KnownPublisher);
    assert!(market_prov.is_known_publisher());
    assert_eq!(
        market_prov.publisher_id.as_deref(),
        Some("metacraft"),
        "the recorded publisher id is the trust-anchored id whose key verified"
    );
    let identity = market_prov.version_identity.expect("verified identity recorded");
    assert!(
        identity.starts_with("market-extra@1.0.0+blake3:"),
        "the verified version identity is recorded: {identity}"
    );

    // The store now lists both installed Extensions; the sidecar never masquerades
    // as one (the scan keys off `extra.toml`).
    let installed = manage::installed_extensions();
    assert!(installed.contains(&"local-extra".to_string()));
    assert!(installed.contains(&"market-extra".to_string()));
}
