// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! D3 verification: publisher-provenance is recorded in the on-disk Extension store
//! at install time, so the launch trust tier can distinguish a signature-verified
//! install from a publisher the operator pinned, one from a publisher nobody
//! pinned, and an unsigned local one.
//!
//! - A local `--from` add records `local-file` / `unsigned` provenance.
//! - A `--marketplace` install from a publisher pinned in the configured trust
//!   root records `marketplace` / `pinned-publisher` provenance carrying the
//!   pinned publisher id, its key and the verified identity.
//! - A `--marketplace` install from a publisher no trust root pins (the default
//!   `warn` policy lets it through) records `unpinned-publisher`: signed, but
//!   untrusted, so the launcher must ask before running it.
//! - The `.provenance.toml` sidecar is inert: it does not perturb `load_extension`'s
//!   content address, and the store's installed-Extension scan ignores it.

use std::path::Path;

use ah_extensions::manage::{self, ExtensionsScope, TrustPolicy};
use ah_extensions::provenance::{
    ExtensionProvenance, InstallSource, PROVENANCE_SIDECAR, TrustClass,
};
use ah_extensions::{
    PinOutcome, PublisherIdentity, Registry, TrustRoot, TrustRootScope, extensions_store_root,
    load_extension, pin_publisher,
};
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

    // ---- A `--marketplace` install records PINNED-PUBLISHER provenance. ----
    // Trust comes from the operator's configured trust root, never from the
    // registry, so the operator pins the publisher's key there first.
    let metacraft = PublisherIdentity::generate("metacraft");
    assert_eq!(
        pin_publisher(&cfg, TrustRootScope::User, &metacraft.designation()).unwrap(),
        PinOutcome::Pinned
    );
    let market_src = tmp.path().join("market-src");
    write_extra(&market_src, "market-extra");
    let market = tmp.path().join("market");
    let registry = Registry::new(&market);
    registry
        .publish(
            &load_extension(&market_src).unwrap(),
            &market_src,
            &metacraft,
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
    .expect("marketplace install of a signed, pinned publisher's Extension succeeds");

    let market_store_dir = extensions_store_root().join("market-extra");
    let market_prov = ExtensionProvenance::load_from_store_dir(&market_store_dir)
        .expect("marketplace provenance recorded");
    assert_eq!(market_prov.source, InstallSource::Marketplace);
    assert_eq!(market_prov.trust, TrustClass::PinnedPublisher);
    assert!(
        market_prov.is_trusted_publisher_under(&TrustRoot::load(&cfg).unwrap()),
        "a pinned publisher's install is trusted while the pin stands"
    );
    assert!(
        !market_prov.is_known_publisher() && !market_prov.requires_publisher_approval(),
        "a pinned publisher is trusted but is not first-party"
    );
    assert_eq!(
        market_prov.publisher_id.as_deref(),
        Some("metacraft"),
        "the recorded publisher id is the pinned id whose key verified"
    );
    assert_eq!(
        market_prov.publisher_key.as_deref(),
        Some(metacraft.designation().ed25519_public.as_str()),
        "the recorded key is the pinned key that verified the signature"
    );
    let identity = market_prov.version_identity.expect("verified identity recorded");
    assert!(
        identity.starts_with("market-extra@1.0.0+blake3:"),
        "the verified version identity is recorded: {identity}"
    );

    // ---- An unpinned publisher's install records UNPINNED-PUBLISHER. ----
    // The default `warn` policy installs it, but as untrusted: the launcher
    // and the site-pack loader must ask before running it.
    let drifter = PublisherIdentity::generate("drifter");
    let drift_src = tmp.path().join("drift-src");
    write_extra(&drift_src, "drift-extra");
    registry
        .publish(&load_extension(&drift_src).unwrap(), &drift_src, &drifter)
        .unwrap();
    manage::install_extra(
        &cfg,
        "drift-extra",
        None,
        ExtensionsScope::User,
        Some(&market),
        &TrustPolicy::default(),
    )
    .expect("the default policy warns about, but installs, an unpinned publisher");
    let drift_prov =
        ExtensionProvenance::load_from_store_dir(&extensions_store_root().join("drift-extra"))
            .expect("unpinned provenance recorded");
    assert_eq!(drift_prov.trust, TrustClass::UnpinnedPublisher);
    assert!(drift_prov.requires_publisher_approval());
    assert!(!drift_prov.is_known_publisher());
    assert!(!drift_prov.is_trusted_publisher_under(&TrustRoot::load(&cfg).unwrap()));
    assert_eq!(
        drift_prov.publisher_key.as_deref(),
        Some(drifter.designation().ed25519_public.as_str()),
        "the key that verified is recorded, so a later pin can be checked against it"
    );

    // The store now lists every installed Extension; the sidecar never
    // masquerades as one (the scan keys off `extra.toml`).
    let installed = manage::installed_extensions();
    assert!(installed.contains(&"local-extra".to_string()));
    assert!(installed.contains(&"market-extra".to_string()));
    assert!(installed.contains(&"drift-extra".to_string()));
}
