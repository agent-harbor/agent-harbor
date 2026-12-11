// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Site packs (`specs/Extensions.md` § "Site packs", SITE-AREQ1 and
//! SITE-AREQ3), milestone SP1 of
//! `milestones/2026-11-17-Site-Packs.milestones.org`.
//!
//! - `site_pack_descriptor_validated_on_install`: a `[[site_packs]]` entry
//!   missing its domains, login method, terms posture or health check is
//!   refused by the install path (`ah extensions install --from`, which
//!   `add --from` and the Marketplace fetch reduce to), with the missing field
//!   named, and nothing lands in the store; a complete pack installs, its
//!   scripts and fixtures are part of the Extension's payload and content
//!   address, and `find_site_pack` finds it as an unsigned pack.
//! - `marketplace_pack_is_signed_until_its_bytes_change`: a pack installed from
//!   a signed registry is signed; once a script in the store changes, it is
//!   not, and its content hash differs.
//! - `bundled_packs_are_offered_and_checked_only_once_enabled` (SP4): a
//!   bundled pack is offered before it is enabled, checked only once its
//!   Extension is, and shadowed by an installed Extension of the same name.
//!
//! Each test isolates the store under its own `AH_HOME` (each nextest test is
//! a process of its own) and writes its log under `target/test-logs`.

use std::path::{Path, PathBuf};

use ah_extensions::builtin::InstalledWithBuiltins;
use ah_extensions::manage::{
    ExtensionsScope, TrustPolicy, UnsignedDisposition, install_extra, store_dir_for,
};
use ah_extensions::site_pack::{SitePackSource, find_site_pack};
use ah_extensions::{
    PublisherIdentity, Registry, TrustRootScope, extensions_store_roots, load_extension,
    pin_publisher,
};
use config_core::paths::{Paths, discover_paths};

/// One test's log file; its path is printed when the test fails.
struct Log {
    path: PathBuf,
}

impl Log {
    fn new(name: &str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/site-packs");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).unwrap();
        Self { path }
    }

    fn record(&self, line: impl std::fmt::Display) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn check(&self, ok: bool, message: impl std::fmt::Display) {
        if !ok {
            self.record(format!("FAILED: {message}"));
            panic!(
                "{message}\nlog={} ({} bytes)",
                self.path.display(),
                std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0)
            );
        }
    }
}

const PACK_BODY: &str = r#"
[[site_packs]]
name = "shop"
title = "Example Shop"
class = "dealer-shop"
domains = ["shop.example", "cdn.shop.example"]
login = "interactive"
terms_posture = "allows-reading"
terms_url = "https://shop.example/terms"
fixtures = ["fixtures/shop"]
health_check = { script = "search", url = "https://shop.example/" }

[[site_packs.scripts]]
name = "search"
path = "scripts/search.js"
description = "Search the catalog and capture the result listings."
"#;

/// Write an Extension carrying the pack, with `pack_body` as its
/// `[[site_packs]]` text.
fn write_pack_extension(dir: &Path, name: &str, pack_body: &str, script: &str) {
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::create_dir_all(dir.join("fixtures/shop")).unwrap();
    std::fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"Site tools for the example \
             shop.\"\n{pack_body}"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("scripts/search.js"), script).unwrap();
    std::fs::write(
        dir.join("fixtures/shop/search.html"),
        "<!doctype html><title>results</title>",
    )
    .unwrap();
}

/// `PACK_BODY` without the line that sets `field`.
fn without(field: &str) -> String {
    PACK_BODY
        .lines()
        .filter(|line| !line.starts_with(&format!("{field} =")))
        .collect::<Vec<_>>()
        .join("\n")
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

fn allow_unsigned() -> TrustPolicy {
    TrustPolicy {
        unsigned: UnsignedDisposition::Allow,
        require_signature: false,
    }
}

#[test]
fn site_pack_descriptor_validated_on_install() {
    let log = Log::new("site_pack_descriptor_validated_on_install");
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("AH_HOME", tmp.path());
    let cfg = scratch_paths(&tmp.path().join("cfg"));

    // Each required field of the descriptor, left out: the install is refused
    // and the error names the field. `domains = []` is refused too.
    let mut cases: Vec<(String, String)> = ["domains", "login", "terms_posture", "health_check"]
        .iter()
        .map(|field| (field.to_string(), without(field)))
        .collect();
    cases.push((
        "domains".to_string(),
        PACK_BODY.replace(
            r#"domains = ["shop.example", "cdn.shop.example"]"#,
            "domains = []",
        ),
    ));
    for (index, (field, body)) in cases.iter().enumerate() {
        let name = format!("shop-tools-{index}");
        let src = tmp.path().join(format!("src-{index}"));
        write_pack_extension(&src, &name, body, "return 1;\n");
        let result = install_extra(
            &cfg,
            &name,
            Some(&src),
            ExtensionsScope::User,
            None,
            &allow_unsigned(),
        );
        let error = match result {
            Ok(_) => {
                log.check(false, format!("a pack without `{field}` was installed"));
                unreachable!()
            }
            Err(error) => format!("{error:#}"),
        };
        log.record(format!("without {field}: {error}"));
        log.check(
            error.contains(field.as_str()),
            format!("the refusal names `{field}`: {error}"),
        );
        log.check(
            store_dir_for(&name).is_none(),
            format!("a refused pack ({field}) left nothing in the store"),
        );
    }

    // A complete pack installs, and the pack is found by name as unsigned (a
    // local `--from` source).
    let src = tmp.path().join("src-complete");
    write_pack_extension(&src, "shop-tools", PACK_BODY, "return 1;\n");
    install_extra(
        &cfg,
        "shop-tools",
        Some(&src),
        ExtensionsScope::User,
        None,
        &allow_unsigned(),
    )
    .unwrap_or_else(|error| {
        log.check(false, format!("a complete pack installs: {error:#}"));
        unreachable!()
    });
    let store = InstalledWithBuiltins::with_default_ah_lib(extensions_store_roots());
    let found = find_site_pack(&store, "shop").expect("the installed pack is found");
    let qualified = find_site_pack(&store, "shop-tools/shop").expect("the qualified name too");
    log.record(format!(
        "found={} hash={}",
        found.qualified_name(),
        found.hash
    ));
    log.check(
        found.hash == qualified.hash,
        "both names find the same pack",
    );
    log.check(
        found.source == SitePackSource::Unsigned,
        format!("a --from install is unsigned: {:?}", found.source),
    );
    log.check(
        found.pack.normalized_domains() == ["shop.example", "cdn.shop.example"],
        "the domains are kept in declaration order",
    );
    log.check(
        found.script_text("search").unwrap() == "return 1;\n",
        "the script runs from the captured bytes",
    );
    log.check(
        found.script_text("missing").is_err(),
        "an unknown script is refused",
    );

    // The scripts and fixtures are the Extension's payload: changing a script
    // changes the Extension's content address and the pack's hash.
    let before = load_extension(&src).unwrap().content_address().to_string();
    std::fs::write(src.join("scripts/search.js"), "return 2;\n").unwrap();
    let after = load_extension(&src).unwrap().content_address().to_string();
    log.check(before != after, "a script is part of the content address");
    std::fs::write(src.join("fixtures/shop/search.html"), "changed").unwrap();
    let fixture_changed = load_extension(&src).unwrap().content_address().to_string();
    log.check(
        after != fixture_changed,
        "a fixture is part of the content address",
    );

    // A script missing from the payload is refused at install, naming it.
    let broken = tmp.path().join("src-broken");
    write_pack_extension(&broken, "broken-tools", PACK_BODY, "return 1;\n");
    std::fs::remove_file(broken.join("scripts/search.js")).unwrap();
    let error = format!(
        "{:#}",
        install_extra(
            &cfg,
            "broken-tools",
            Some(&broken),
            ExtensionsScope::User,
            None,
            &allow_unsigned()
        )
        .expect_err("a missing script is refused")
    );
    log.record(format!("missing script: {error}"));
    log.check(
        error.contains("scripts/search.js"),
        format!("names the script: {error}"),
    );
}

#[test]
fn marketplace_pack_is_signed_until_its_bytes_change() {
    let log = Log::new("marketplace_pack_is_signed_until_its_bytes_change");
    let tmp = tempfile::tempdir().unwrap();
    std::env::set_var("AH_HOME", tmp.path());
    let cfg = scratch_paths(&tmp.path().join("cfg"));

    let src = tmp.path().join("signed-src");
    write_pack_extension(&src, "shop-tools", PACK_BODY, "return 1;\n");
    let extension = load_extension(&src).unwrap();
    let market = tmp.path().join("market");
    let acme = PublisherIdentity::generate("acme");
    // A pack is Marketplace-signed only when its publisher's key is pinned in
    // the configured trust root (SITE-AREQ3, `specs/Extensions.md` § "Publisher
    // trust root"): pin it where the install reads it (`cfg`) and where the
    // site-pack loader discovers it (beside `$AH_HOME/config.toml`).
    for paths in [&cfg, &discover_paths(None)] {
        pin_publisher(paths, TrustRootScope::User, &acme.designation()).unwrap();
    }
    Registry::new(&market).publish(&extension, &src, &acme).unwrap();
    install_extra(
        &cfg,
        "shop-tools",
        None,
        ExtensionsScope::User,
        Some(&market),
        &TrustPolicy {
            unsigned: UnsignedDisposition::Refuse,
            require_signature: true,
        },
    )
    .expect("the signed pack installs from the registry");

    let store = InstalledWithBuiltins::with_default_ah_lib(extensions_store_roots());
    let signed = find_site_pack(&store, "shop").expect("found");
    log.record(format!(
        "signed source={:?} hash={}",
        signed.source, signed.hash
    ));
    log.check(
        signed.source
            == SitePackSource::Marketplace {
                publisher: "acme".to_string(),
            },
        format!(
            "a verified marketplace install is signed: {:?}",
            signed.source
        ),
    );

    // A script changed in the store after the install is no longer the
    // verified bytes: the pack is unsigned and is a new version.
    let dir = store_dir_for("shop-tools").expect("installed");
    std::fs::write(dir.join("scripts/search.js"), "return 'tampered';\n").unwrap();
    let store = InstalledWithBuiltins::with_default_ah_lib(extensions_store_roots());
    let changed = find_site_pack(&store, "shop").expect("found");
    log.record(format!(
        "changed source={:?} hash={}",
        changed.source, changed.hash
    ));
    log.check(
        changed.source == SitePackSource::Unsigned,
        format!("changed bytes are not signed: {:?}", changed.source),
    );
    log.check(
        changed.hash != signed.hash,
        "the changed pack has a new hash",
    );
}

/// A bundled pack (SP4, `specs/Extensions.md` § "Bundled packs (SP4)"): a
/// built-in Extension of the ah-lib chain declaring a site pack is offered
/// before anyone enables it, but the suite checks it only once its Extension
/// is enabled; it is then a signed, bundled pack. An installed Extension of
/// the same name shadows it and follows its own source's rules.
#[test]
fn bundled_packs_are_offered_and_checked_only_once_enabled() {
    use ah_extensions::site_pack::{bundled_site_pack_extensions, checked_site_packs};
    use std::collections::BTreeSet;

    let log = Log::new("bundled_packs_are_offered_and_checked_only_once_enabled");
    let tmp = tempfile::tempdir().unwrap();
    // SAFETY: each nextest test is a process of its own.
    unsafe { std::env::set_var("AH_HOME", tmp.path().join("ah-home")) };

    // An ah-lib base whose only built-in Extension carries a site pack.
    let ah_lib = tmp.path().join("ah-lib");
    write_pack_extension(
        &ah_lib.join("extensions/shop-tools"),
        "shop-tools",
        PACK_BODY,
        "1;",
    );
    let lib = ah_lib_loader::AhLib::new_quiet(Some(ah_lib.clone()), None);
    let store = InstalledWithBuiltins::new(extensions_store_roots(), &lib);

    let offered = bundled_site_pack_extensions(&store);
    log.record(format!("offered: {offered:?}"));
    log.check(
        offered == vec![("shop-tools".to_string(), vec!["shop".to_string()])],
        "a fresh install offers the bundled pack",
    );

    let disabled = checked_site_packs(&store, &BTreeSet::new());
    log.record(format!("checked while disabled: {:?}", names(&disabled)));
    log.check(
        disabled.is_empty(),
        "a disabled bundled pack is not checked",
    );
    let other = checked_site_packs(&store, &BTreeSet::from(["unrelated".to_string()]));
    log.check(
        other.is_empty(),
        "enabling another Extension enables no pack",
    );

    let enabled = checked_site_packs(&store, &BTreeSet::from(["shop-tools".to_string()]));
    log.record(format!("checked once enabled: {:?}", names(&enabled)));
    log.check(enabled.len() == 1, "the enabled bundled pack is checked");
    let (qualified, loaded) = &enabled[0];
    log.check(
        qualified == "shop-tools/shop",
        "it is listed as <extension>/<pack>",
    );
    let resolved = loaded.as_ref().expect("the bundled pack loads");
    log.check(
        resolved.source == SitePackSource::Bundled,
        "it is a bundled, signed pack",
    );

    // An installed Extension of the same name shadows the built-in.
    let installed = ah_extensions::store::extensions_store_roots()[0].join("shop-tools");
    write_pack_extension(&installed, "shop-tools", PACK_BODY, "2;");
    let store = InstalledWithBuiltins::new(extensions_store_roots(), &lib);
    log.check(
        bundled_site_pack_extensions(&store).is_empty(),
        "a shadowed built-in is not offered",
    );
    let shadowed = checked_site_packs(&store, &BTreeSet::new());
    log.record(format!(
        "checked with the installed copy: {:?}",
        names(&shadowed)
    ));
    log.check(
        shadowed.len() == 1
            && shadowed[0].1.as_ref().is_ok_and(|pack| pack.source == SitePackSource::Unsigned),
        "the installed copy is checked as what it is, an unsigned install",
    );
}

fn names(
    packs: &[(
        String,
        Result<ah_extensions::site_pack::ResolvedSitePack, ah_extensions::ExtensionError>,
    )],
) -> Vec<&str> {
    packs.iter().map(|(name, _)| name.as_str()).collect()
}
