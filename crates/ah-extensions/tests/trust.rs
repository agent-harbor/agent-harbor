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

use std::path::Path;

use ah_extensions::manage::{
    ExtensionsScope, TrustPolicy, UnsignedDisposition, add_extra, install_extra,
};
use ah_extensions::{PublisherIdentity, Registry, load_extension};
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

fn policy(unsigned: UnsignedDisposition, require_signature: bool) -> TrustPolicy {
    TrustPolicy {
        unsigned,
        require_signature,
    }
}

#[test]
fn verify_unsigned_extra_refused_or_warned_per_policy() {
    let tmp = tempfile::tempdir().unwrap();
    // Isolate the on-disk Extension store; each nextest test is its own process.
    std::env::set_var("AH_HOME", tmp.path());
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
    registry
        .publish(&extra, &signed_src, &PublisherIdentity::generate("acme"))
        .unwrap();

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

    // ---- An UNTRUSTED publisher (key absent from the trust anchor) fails
    // verification regardless of policy. Simulated by removing publishers.toml
    // after publish so the trust anchor no longer vouches for the key. ----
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
        format!("{err:#}").contains("trust anchor"),
        "the untrusted-publisher refusal names the missing trust anchor: {err:#}"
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
