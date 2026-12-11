// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX7 verification: install-time signature verification under a trust POLICY.
//!
//! `verify_unsigned_extra_refused_or_warned_per_policy` builds signed
//! (via `PublisherIdentity` + `Registry::publish`), unsigned (`--from`),
//! untrusted (publisher absent from the trust anchor), and tampered fixtures,
//! then asserts the per-policy disposition:
//!
//! - unsigned + `refuse` ⇒ `Err` (fail closed);
//! - unsigned + `warn`   ⇒ `Ok` with a populated `trust_warning`;
//! - unsigned + `allow`  ⇒ `Ok`, no warning;
//! - `require_signature` ⇒ `Err` even when `unsigned = allow`;
//! - a signed Extension from a trusted publisher installs cleanly under ANY policy
//!   (the always-verify Marketplace path is never weakened);
//! - an untrusted-publisher or tampered artifact fails verification regardless.
//!
//! The `trust_root_*` tests pin the configured publisher trust root
//! (`specs/Extensions.md` § "Publisher trust root"): a publisher is trusted
//! only when the built-in first-party key or a key pinned in the
//! organization's or the user's `extension-publishers.toml` (beside the
//! system and user configuration files) signed the artifact. A registry
//! directory's own `publishers.toml` is what the registry *offers*: it never
//! satisfies `require-signature`, never pins itself on first use, and never
//! makes an Extension first-party. They use only the install API, so they
//! compile against the tree before the trust root existed and fail there.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use ah_extensions::builtin::InstalledWithBuiltins;
use ah_extensions::manage::{
    ExtensionsScope, TrustPolicy, UnsignedDisposition, add_extra, install_extra,
};
use ah_extensions::provenance::ExtensionProvenance;
use ah_extensions::site_pack::{SitePackSource, find_site_pack};
use ah_extensions::{
    PublisherDesignation, PublisherIdentity, Registry, extensions_store_roots, load_extension,
};
use config_core::paths::Paths;
use sha2::Digest;

/// Serializes the tests that point `AH_HOME` (the Extension store) at their
/// own directory: `cargo test` runs one binary's tests on threads of a single
/// process, and the store root is read from the environment at each call.
static AH_HOME_LOCK: Mutex<()> = Mutex::new(());

fn isolated_home(home: &Path) -> MutexGuard<'static, ()> {
    let guard = AH_HOME_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    std::env::set_var("AH_HOME", home);
    guard
}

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

fn policy(unsigned: UnsignedDisposition, require_signature: bool) -> TrustPolicy {
    TrustPolicy {
        unsigned,
        require_signature,
    }
}

#[test]
fn verify_unsigned_extra_refused_or_warned_per_policy() {
    let tmp = tempfile::tempdir().unwrap();
    // Isolate the on-disk Extension store.
    let _home = isolated_home(tmp.path());
    let cfg = scratch_paths(&tmp.path().join("cfg"));

    // ---- Unsigned local `--from` source under each policy value. ----
    let src = tmp.path().join("src");
    write_extra(&src, "unsigned-extra");

    // refuse ⇒ Err (fail closed), and NOTHING is written to the default set.
    let err = add_extra(
        &cfg,
        "unsigned-extra",
        Some(&src),
        ExtensionsScope::User,
        &policy(UnsignedDisposition::Refuse, false),
    )
    .expect_err("an unsigned source must be refused under policy `refuse`");
    let chain = format!("{err:#}");
    assert!(
        chain.contains("UNSIGNED") && chain.contains("refuse"),
        "refusal explains the unsigned/refuse reason: {chain}"
    );

    // warn ⇒ Ok with a populated trust_warning.
    let warned = add_extra(
        &cfg,
        "unsigned-extra",
        Some(&src),
        ExtensionsScope::User,
        &policy(UnsignedDisposition::Warn, false),
    )
    .expect("an unsigned source installs under policy `warn`");
    let warning = warned.trust_warning.expect("policy `warn` must populate a trust warning");
    assert!(
        warning.contains("UNSIGNED") && warning.contains("unsigned-extra"),
        "the warning names the Extension + unsigned posture: {warning}"
    );
    assert!(warned.default.contains(&"unsigned-extra".to_string()));

    // allow ⇒ Ok, no warning.
    let allowed = add_extra(
        &cfg,
        "unsigned-extra",
        Some(&src),
        ExtensionsScope::User,
        &policy(UnsignedDisposition::Allow, false),
    )
    .expect("an unsigned source installs silently under policy `allow`");
    assert!(
        allowed.trust_warning.is_none(),
        "policy `allow` installs without a warning"
    );

    // require_signature ⇒ Err even when unsigned = allow.
    let err = add_extra(
        &cfg,
        "unsigned-extra",
        Some(&src),
        ExtensionsScope::User,
        &policy(UnsignedDisposition::Allow, true),
    )
    .expect_err("require-signature refuses an unsigned source even with unsigned=allow");
    assert!(format!("{err:#}").contains("UNSIGNED"));

    // The default TrustPolicy is `warn` (honest but non-blocking).
    assert_eq!(TrustPolicy::default().unsigned, UnsignedDisposition::Warn);

    // ---- A SIGNED Extension from a trusted publisher installs cleanly under ANY
    // policy (including `refuse`), because verification against the trust anchor
    // succeeds — the always-verify Marketplace path is not weakened. ----
    let signed_src = tmp.path().join("signed-src");
    write_extra(&signed_src, "signed-extra");
    let extra = load_extension(&signed_src).unwrap();
    let market = tmp.path().join("market");
    let registry = Registry::new(&market);
    let acme = PublisherIdentity::generate("acme");
    registry.publish(&extra, &signed_src, &acme).unwrap();
    // Trusted means pinned in the configured trust root, outside the registry.
    pin(&user_trust_root(&cfg), &[acme.designation()]);

    let outcome = install_extra(
        &cfg,
        "signed-extra",
        None,
        ExtensionsScope::User,
        Some(&market),
        &policy(UnsignedDisposition::Refuse, true),
    )
    .expect("a signed, trust-anchored Extension installs cleanly under any policy");
    assert!(outcome.default.contains(&"signed-extra".to_string()));
    assert!(
        outcome.trust_warning.is_none(),
        "a signed source carries no unsigned warning"
    );

    // ---- An UNTRUSTED publisher (pinned nowhere, and with no key offered by
    // the registry either) fails verification regardless of policy. Simulated
    // by removing publishers.toml after publish so nothing offers the key. ----
    let untrusted_src = tmp.path().join("untrusted-src");
    write_extra(&untrusted_src, "untrusted-extra");
    let untrusted_extra = load_extension(&untrusted_src).unwrap();
    let untrusted_market = tmp.path().join("untrusted-market");
    let untrusted_registry = Registry::new(&untrusted_market);
    untrusted_registry
        .publish(
            &untrusted_extra,
            &untrusted_src,
            &PublisherIdentity::generate("rogue"),
        )
        .unwrap();
    std::fs::remove_file(untrusted_market.join("publishers.toml")).unwrap();
    let err = install_extra(
        &cfg,
        "untrusted-extra",
        None,
        ExtensionsScope::User,
        Some(&untrusted_market),
        &policy(UnsignedDisposition::Allow, false),
    )
    .expect_err("an artifact from an untrusted publisher must fail verification");
    assert!(
        format!("{err:#}").contains("trust root"),
        "the untrusted-publisher refusal names the missing trust root pin: {err:#}"
    );

    // ---- A TAMPERED signed artifact fails verification (even under `allow`). ----
    std::fs::write(
        market.join("signed-extra/1.0.0/skills/signed-extra.md"),
        "# tampered\n",
    )
    .unwrap();
    let err = install_extra(
        &cfg,
        "signed-extra",
        None,
        ExtensionsScope::User,
        Some(&market),
        &policy(UnsignedDisposition::Allow, false),
    )
    .expect_err("a tampered artifact must fail verification");
    assert!(format!("{err:#}").contains("signature verification failed"));
}

// ---------------------------------------------------------------------------
// The configured publisher trust root (no trust-on-first-use).
// ---------------------------------------------------------------------------

/// Configuration paths whose system (organization) and user files sit in
/// separate directories, as on a real host, plus repository layers.
fn org_user_paths(root: &Path) -> Paths {
    for dir in ["org", "user", "repo/.agents"] {
        std::fs::create_dir_all(root.join(dir)).unwrap();
    }
    Paths {
        system: root.join("org/config.toml"),
        user: root.join("user/config.toml"),
        repo: Some(root.join("repo/.agents/config.toml")),
        repo_user: Some(root.join("repo/.agents/config.user.toml")),
        cli_config: None,
    }
}

/// The trust-root file beside the user configuration file.
fn user_trust_root(paths: &Paths) -> PathBuf {
    paths.user.parent().unwrap().join("extension-publishers.toml")
}

/// The trust-root file beside the system (organization) configuration file.
fn org_trust_root(paths: &Paths) -> PathBuf {
    paths.system.parent().unwrap().join("extension-publishers.toml")
}

/// Write a trust-root file pinning `designations`.
fn pin(file: &Path, designations: &[PublisherDesignation]) {
    let text: String = designations
        .iter()
        .map(|d| {
            format!(
                "[[publishers]]\npublisher-id = \"{}\"\ned25519-public = \"{}\"\n",
                d.publisher_id, d.ed25519_public
            )
        })
        .collect();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

/// `SHA256:<hex>` of a key's raw bytes: the fingerprint a person compares.
fn fingerprint(designation: &PublisherDesignation) -> String {
    let bytes = hex::decode(&designation.ed25519_public).unwrap();
    format!("SHA256:{}", hex::encode(sha2::Sha256::digest(bytes)))
}

/// Publish `name` signed by `publisher` into the registry at `market`, which
/// records the publisher's key in the registry's own `publishers.toml`.
fn publish(tmp: &Path, market: &Path, name: &str, publisher: &PublisherIdentity) {
    let src = tmp.join(format!("src-{name}"));
    write_extra(&src, name);
    let extra = load_extension(&src).unwrap();
    Registry::new(market).publish(&extra, &src, publisher).unwrap();
}

/// The installed Extension's provenance sidecar: parsed, and as text.
fn installed_provenance(name: &str) -> (ExtensionProvenance, String) {
    let dir = ah_extensions::extensions_store_root().join(name);
    let text = std::fs::read_to_string(dir.join(".provenance.toml")).expect("provenance sidecar");
    let parsed = ExtensionProvenance::load_from_store_dir(&dir).expect("provenance parses");
    (parsed, text)
}

/// A registry directory that carries its own `publishers.toml` gets no trust:
/// the Extension it signed is from an unknown publisher. `require-signature`
/// refuses it (nothing is installed); `warn` installs it untrusted, says so,
/// and records it as unpinned, which is never first-party.
#[test]
fn trust_root_registry_publishers_toml_confers_no_trust() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = isolated_home(tmp.path());
    let cfg = org_user_paths(&tmp.path().join("cfg"));
    let market = tmp.path().join("market");
    publish(
        tmp.path(),
        &market,
        "demo",
        &PublisherIdentity::generate("acme"),
    );
    assert!(
        market.join("publishers.toml").is_file(),
        "the registry vouches for its own publisher"
    );

    let err = install_extra(
        &cfg,
        "demo",
        None,
        ExtensionsScope::User,
        Some(&market),
        &policy(UnsignedDisposition::Refuse, true),
    )
    .expect_err("a registry's own publishers.toml must not satisfy require-signature");
    assert!(
        format!("{err:#}").contains("not pinned"),
        "the refusal says the publisher is not pinned: {err:#}"
    );
    assert!(
        !ah_extensions::extensions_store_root().join("demo").exists(),
        "nothing is installed"
    );

    let outcome = install_extra(
        &cfg,
        "demo",
        None,
        ExtensionsScope::User,
        Some(&market),
        &policy(UnsignedDisposition::Warn, false),
    )
    .expect("`warn` installs an unpinned publisher's Extension");
    let warning = outcome
        .trust_warning
        .expect("an unpinned publisher is warned about like an unsigned source");
    assert!(
        warning.contains("acme") && warning.contains("pins"),
        "{warning}"
    );
    let (provenance, text) = installed_provenance("demo");
    assert!(
        !provenance.is_known_publisher(),
        "an unpinned publisher's Extension is not first-party: {text}"
    );
    assert!(
        text.contains("trust = \"unpinned-publisher\""),
        "the install is marked unpinned for the launcher: {text}"
    );
}

/// Trust-on-first-use is gone: installing from a registry pins nothing,
/// however often, so a later install under `refuse` is still refused, and the
/// refusal shows the key's fingerprint for a person to check.
#[test]
fn trust_root_tofu_no_longer_pins_silently() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = isolated_home(tmp.path());
    let cfg = org_user_paths(&tmp.path().join("cfg"));
    let market = tmp.path().join("market");
    let acme = PublisherIdentity::generate("acme");
    publish(tmp.path(), &market, "demo", &acme);

    for _ in 0..2 {
        install_extra(
            &cfg,
            "demo",
            None,
            ExtensionsScope::User,
            Some(&market),
            &policy(UnsignedDisposition::Warn, false),
        )
        .expect("`warn` installs");
    }
    assert!(
        !user_trust_root(&cfg).exists() && !org_trust_root(&cfg).exists(),
        "an install never writes a pin"
    );

    let err = install_extra(
        &cfg,
        "demo",
        None,
        ExtensionsScope::User,
        Some(&market),
        &policy(UnsignedDisposition::Refuse, false),
    )
    .expect_err("earlier installs must not have pinned the key");
    let chain = format!("{err:#}");
    assert!(
        chain.contains(&fingerprint(&acme.designation())),
        "the refusal shows the key's fingerprint: {chain}"
    );
}

/// The control: a publisher pinned in the configured trust root (the user's
/// or the organization's file) is trusted under `require-signature`, and is
/// recorded as pinned, not first-party. A pin placed in the registry
/// directory or in a repository layer is not configuration, and a registry
/// cannot re-key a pinned publisher.
#[test]
fn trust_root_configured_pin_is_trusted() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = isolated_home(tmp.path());
    let cfg = org_user_paths(&tmp.path().join("cfg"));
    let market = tmp.path().join("market");
    let acme = PublisherIdentity::generate("acme");
    let orgpub = PublisherIdentity::generate("orgpub");
    publish(tmp.path(), &market, "demo", &acme);
    publish(tmp.path(), &market, "org-tools", &orgpub);
    let strict = policy(UnsignedDisposition::Refuse, true);

    // A pin beside the registry's own files, or in the repository layer, pins
    // nothing.
    pin(
        &market.join("extension-publishers.toml"),
        &[acme.designation()],
    );
    pin(
        &cfg.repo.as_ref().unwrap().parent().unwrap().join("extension-publishers.toml"),
        &[acme.designation()],
    );
    install_extra(
        &cfg,
        "demo",
        None,
        ExtensionsScope::User,
        Some(&market),
        &strict,
    )
    .expect_err("a pin inside the registry or the repository is not a trust root");

    pin(&user_trust_root(&cfg), &[acme.designation()]);
    pin(&org_trust_root(&cfg), &[orgpub.designation()]);
    for name in ["demo", "org-tools"] {
        let outcome = install_extra(
            &cfg,
            name,
            None,
            ExtensionsScope::User,
            Some(&market),
            &strict,
        )
        .unwrap_or_else(|e| panic!("a pinned publisher installs under require-signature: {e:#}"));
        assert!(outcome.trust_warning.is_none());
        let (provenance, text) = installed_provenance(name);
        assert!(text.contains("trust = \"pinned-publisher\""), "{text}");
        assert!(
            !provenance.is_known_publisher(),
            "a pinned publisher is trusted, not first-party: {text}"
        );
    }

    // Another key under the pinned account, offered by another registry: the
    // pinned key is the one verification uses, so the signature fails.
    let rogue_market = tmp.path().join("rogue-market");
    publish(
        tmp.path(),
        &rogue_market,
        "demo-rogue",
        &PublisherIdentity::generate("acme"),
    );
    let err = install_extra(
        &cfg,
        "demo-rogue",
        None,
        ExtensionsScope::User,
        Some(&rogue_market),
        &policy(UnsignedDisposition::Allow, false),
    )
    .expect_err("a registry cannot re-key a pinned publisher");
    assert!(
        format!("{err:#}").contains("signature verification failed"),
        "{err:#}"
    );
}

/// No configured pin makes an Extension first-party: the built-in key is the
/// only path there. An account named like the first-party publisher, pinned
/// in both the organization's and the user's roots, is trusted (it installs
/// under `require-signature`) but stays out of the first-party launch tier.
#[test]
fn trust_root_builtin_key_is_only_path_to_first_party() {
    let tmp = tempfile::tempdir().unwrap();
    let _home = isolated_home(tmp.path());
    let cfg = org_user_paths(&tmp.path().join("cfg"));
    let market = tmp.path().join("market");
    let lookalike = PublisherIdentity::generate("agent-harbor");
    publish(tmp.path(), &market, "core-tools", &lookalike);
    pin(&org_trust_root(&cfg), &[lookalike.designation()]);
    pin(&user_trust_root(&cfg), &[lookalike.designation()]);

    install_extra(
        &cfg,
        "core-tools",
        None,
        ExtensionsScope::User,
        Some(&market),
        &policy(UnsignedDisposition::Refuse, true),
    )
    .expect("a publisher pinned in both roots is trusted");
    let (provenance, text) = installed_provenance("core-tools");
    assert!(
        !provenance.is_known_publisher(),
        "only the built-in first-party key makes an Extension first-party: {text}"
    );
    assert!(text.contains("trust = \"pinned-publisher\""), "{text}");
}

/// Write an Extension `name` (version 1.0.0) carrying one site pack, `site`.
fn write_pack_extension(dir: &Path, name: &str, site: &str) {
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::create_dir_all(dir.join(format!("fixtures/{site}"))).unwrap();
    std::fs::write(
        dir.join("extension.toml"),
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"Site tools.\"\n\n\
             [[site_packs]]\nname = \"{site}\"\ntitle = \"Example\"\nclass = \"dealer-shop\"\n\
             domains = [\"{site}.example\"]\nlogin = \"interactive\"\n\
             terms_posture = \"allows-reading\"\nterms_url = \"https://{site}.example/terms\"\n\
             fixtures = [\"fixtures/{site}\"]\n\
             health_check = {{ script = \"search\", url = \"https://{site}.example/\" }}\n\n\
             [[site_packs.scripts]]\nname = \"search\"\npath = \"scripts/search.js\"\n\
             description = \"Search the catalog.\"\n"
        ),
    )
    .unwrap();
    std::fs::write(dir.join("scripts/search.js"), "return 1;\n").unwrap();
    std::fs::write(
        dir.join(format!("fixtures/{site}/search.html")),
        "<!doctype html><title>results</title>",
    )
    .unwrap();
}

/// SITE-AREQ3: a site pack runs without a person's approval only when its
/// publisher is trusted. A pack signed by a key only the registry offers is
/// installed (under the default `warn` policy) as untrusted and is classed
/// `Unsigned`, so the launcher asks before running it; the same kind of pack
/// from a publisher the operator pinned is Marketplace-signed.
#[test]
fn trust_root_unpinned_publishers_site_pack_needs_approval() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let _home = isolated_home(&home);
    // The install reads the trust root beside `paths.user`; the site-pack
    // loader discovers it beside `$AH_HOME/config.toml`. Make them one file,
    // as they are on a real host.
    let mut cfg = org_user_paths(&tmp.path().join("cfg"));
    cfg.user = home.join("config.toml");
    let market = tmp.path().join("market");
    let acme = PublisherIdentity::from_seed("acme", [41; 32]);
    let drifter = PublisherIdentity::from_seed("drifter", [42; 32]);
    pin(&user_trust_root(&cfg), &[acme.designation()]);

    for (name, site, publisher) in [
        ("acme-tools", "acme", &acme),
        ("drift-tools", "drift", &drifter),
    ] {
        let src = tmp.path().join(format!("src-{name}"));
        write_pack_extension(&src, name, site);
        Registry::new(&market)
            .publish(&load_extension(&src).unwrap(), &src, publisher)
            .unwrap();
        install_extra(
            &cfg,
            name,
            None,
            ExtensionsScope::User,
            Some(&market),
            &TrustPolicy::default(),
        )
        .unwrap_or_else(|error| panic!("{name} installs under the default policy: {error:#}"));
    }

    let store = InstalledWithBuiltins::with_default_ah_lib(extensions_store_roots());
    let pinned = find_site_pack(&store, "acme").expect("the acme pack is installed");
    assert_eq!(
        pinned.source,
        SitePackSource::Marketplace {
            publisher: "acme".to_string()
        },
        "a pinned publisher's pack is Marketplace-signed"
    );
    let unpinned = find_site_pack(&store, "drift").expect("the drift pack is installed");
    assert_eq!(
        unpinned.source,
        SitePackSource::Unsigned,
        "a pack signed by a key only the registry offers needs a person's approval"
    );
}
