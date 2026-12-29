// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The record of an untrusted layer's refused pins
//! (`Provenance::refused_pins`) and the covering-pin lookup `ah config
//! --explain` uses (`Provenance::pin_covering`). The resolution behaviour the
//! refusals produce is tested in `untrusted_pins.rs`.

mod support;

use config_core::paths::Paths;
use config_core::provenance::{PinRefusal, RefusedPin, path_covers};
use config_core::{
    InjectedLayer, LayerFault, LayerLoadErrorKind, Resolved, Scope, load_all_with_injected,
};
use serde_json::{Value, json};
use support::{TestLog, logged};

fn resolve(
    log: &TestLog,
    flags: Option<&Value>,
    injected: &[InjectedLayer],
) -> Result<Resolved, String> {
    let dir = tempfile::tempdir().map_err(|error| error.to_string())?;
    let paths = Paths {
        system: dir.path().join("system.toml"),
        user: dir.path().join("user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    let resolved = load_all_with_injected(&paths, flags, injected)
        .map_err(|error| format!("did not resolve: {error:#}"))?;
    log.line(format!(
        "resolved: pinned_by {:?}; refused {:?}; dropped {:?}",
        resolved.provenance.pinned_by,
        resolved.provenance.refused_pins,
        resolved.provenance.dropped
    ));
    Ok(resolved)
}

fn refused(key: &str, scope: Scope, reason: PinRefusal) -> RefusedPin {
    RefusedPin {
        key: key.to_owned(),
        scope,
        reason,
    }
}

#[test]
fn every_refused_untrusted_pin_is_recorded_once_with_its_reason() {
    logged(
        "every_refused_untrusted_pin_is_recorded_once_with_its_reason",
        |log| {
            let repo = InjectedLayer::new(
                Scope::Repo,
                json!({
                    "enforced": ["unset", "t", "t.a", "sandbox", "enforced", ""],
                    "t": {"a": 1, "b": {"c": 2}},
                    "sandbox": {"debug": true, "mode": "dynamic"},
                }),
            );
            let repo_user = InjectedLayer::new(Scope::RepoUser, json!({"enforced": ["t.a"]}));
            let resolved = resolve(log, None, &[repo, repo_user])?;
            let prov = &resolved.provenance;
            ensure_eq!(
                log,
                prov.refused_pins.clone(),
                vec![
                    refused("sandbox.sudo", Scope::Repo, PinRefusal::OutOfScope),
                    refused("", Scope::Repo, PinRefusal::SetsNothing),
                    refused("enforced", Scope::Repo, PinRefusal::SetsNothing),
                    refused("sandbox.debug", Scope::Repo, PinRefusal::SecurityCritical),
                    refused("sandbox.mode", Scope::Repo, PinRefusal::SecurityCritical),
                    refused("unset", Scope::Repo, PinRefusal::SetsNothing),
                    refused("t.a", Scope::RepoUser, PinRefusal::SetsNothing),
                ],
                "refused pins"
            );
            // What was applied: the leaves the repository set under `t`, once.
            let pinned: Vec<(String, Scope)> =
                prov.pinned_by.iter().map(|(k, s)| (k.clone(), *s)).collect();
            ensure_eq!(
                log,
                pinned,
                vec![
                    ("t.a".to_owned(), Scope::Repo),
                    ("t.b.c".to_owned(), Scope::Repo)
                ],
                "applied pins"
            );
            let enforced: Vec<String> = prov.enforced.iter().cloned().collect();
            ensure_eq!(
                log,
                enforced,
                vec!["t.a".to_owned(), "t.b.c".to_owned()],
                "enforced"
            );
            Ok(())
        },
    );
}

#[test]
fn configured_and_invoking_user_pins_are_applied_as_declared() {
    logged(
        "configured_and_invoking_user_pins_are_applied_as_declared",
        |log| {
            for scope in [
                Scope::System,
                Scope::DbOrg,
                Scope::DbTeam,
                Scope::User,
                Scope::DbWorkspace,
                Scope::DbRepo,
                Scope::Env,
                Scope::CliConfig,
                Scope::Flags,
            ] {
                let layer = InjectedLayer::new(scope, json!({"enforced": ["unset", "sandbox"]}));
                let resolved = resolve(log, None, &[layer])?;
                let prov = &resolved.provenance;
                let expected = match scope {
                    Scope::DbWorkspace | Scope::DbRepo => {
                        vec![refused("sandbox.sudo", scope, PinRefusal::OutOfScope)]
                    }
                    _ => Vec::new(),
                };
                ensure_eq!(
                    log,
                    prov.refused_pins.clone(),
                    expected,
                    "{scope:?} refused"
                );
                ensure_eq!(
                    log,
                    prov.pinned_by.get("unset"),
                    Some(&scope),
                    "{scope:?} unset"
                );
                ensure_eq!(
                    log,
                    prov.pinned_by.get("sandbox"),
                    Some(&scope),
                    "{scope:?} sandbox"
                );
            }
            Ok(())
        },
    );
}

/// Which set leaves count as security-critical: the key itself, a path inside
/// it, and a scalar written where a table holding one belongs — never a key
/// that merely shares a prefix.
#[test]
fn security_critical_leaves_are_recognised_exactly() {
    logged("security_critical_leaves_are_recognised_exactly", |log| {
        let critical = Some(PinRefusal::SecurityCritical);
        let sandbox = Some(PinRefusal::SandboxSetting);
        for (document, leaf, reason) in [
            (
                json!({"sandbox": {"debug": true}}),
                "sandbox.debug",
                critical,
            ),
            (
                json!({"secret-shielding": {"secrets": []}}),
                "secret-shielding.secrets",
                critical,
            ),
            (
                json!({"extensions": {"trust": {"unsigned": true}}}),
                "extensions.trust.unsigned",
                critical,
            ),
            (
                json!({"agent-session-user": "alice"}),
                "agent-session-user",
                critical,
            ),
            (
                json!({"extensions": {"default": ["x"]}}),
                "extensions.default",
                critical,
            ),
            (
                json!({"sandbox": {"allow-escape": true}}),
                "sandbox.allow-escape",
                sandbox,
            ),
            (
                json!({"sandbox": {"limits": {"memory-max": "8g"}}}),
                "sandbox.limits.memory-max",
                sandbox,
            ),
            (
                json!({"sandbox-profiles": {"p": {"host-view": "full"}}}),
                "sandbox-profiles.p.host-view",
                sandbox,
            ),
            (
                json!({"sandbox-profile": [{"name": "p", "type": "container"}]}),
                "sandbox-profile",
                sandbox,
            ),
            (json!({"sandbox-extra": 1}), "sandbox-extra", None),
            (
                json!({"sandbox": {"debugger": 1}}),
                "sandbox.debugger",
                None,
            ),
            (
                json!({"plugin-host": {"max-crashes": 2}}),
                "plugin-host.max-crashes",
                None,
            ),
        ] {
            let mut layer = document.clone();
            layer["enforced"] = json!([leaf]);
            let resolved = resolve(log, None, &[InjectedLayer::new(Scope::Repo, layer)])?;
            let prov = &resolved.provenance;
            if let Some(reason) = reason {
                ensure_eq!(
                    log,
                    prov.refused_pins.clone(),
                    vec![refused(leaf, Scope::Repo, reason)],
                    "{leaf}"
                );
                ensure!(log, prov.pinned_by.is_empty(), "{leaf} was pinned");
            } else {
                ensure!(log, prov.refused_pins.is_empty(), "{leaf} was refused");
                ensure_eq!(log, prov.pinned_by.get(leaf), Some(&Scope::Repo), "{leaf}");
            }
        }
        Ok(())
    });
}

/// A repository's layer that gives a protected key, or a table that holds one,
/// a value of another kind contributes nothing: neither its value nor its pin
/// is there to refuse, and the layer's error names the key.
#[test]
fn a_layer_with_a_protected_key_of_another_kind_pins_nothing() {
    logged(
        "a_layer_with_a_protected_key_of_another_kind_pins_nothing",
        |log| {
            for (document, pin, key) in [
                (
                    json!({"agent-session-user": {"x": 1}}),
                    "agent-session-user.x",
                    "agent-session-user",
                ),
                (
                    json!({"extensions": {"trust": 1}}),
                    "extensions.trust",
                    "extensions.trust",
                ),
                (json!({"sandbox": 1}), "sandbox", "sandbox"),
            ] {
                let mut layer = document.clone();
                layer["enforced"] = json!([pin]);
                let resolved = resolve(log, None, &[InjectedLayer::new(Scope::Repo, layer)])?;
                let prov = &resolved.provenance;
                ensure!(log, prov.refused_pins.is_empty(), "{pin} was recorded");
                ensure!(log, prov.pinned_by.is_empty(), "{pin} was pinned");
                ensure_eq!(log, prov.winner.get(key), None, "{key}");
                let errors: Vec<_> = resolved
                    .layer_errors
                    .iter()
                    .map(|error| (error.scope, error.kind, error.faults.len()))
                    .collect();
                ensure_eq!(
                    log,
                    errors,
                    vec![(Scope::Repo, LayerLoadErrorKind::Invalid, 1)],
                    "{key}"
                );
                ensure!(
                    log,
                    matches!(
                        resolved.layer_errors[0].faults.as_slice(),
                        [LayerFault::Key { key: named, .. }] if named == key
                    ),
                    "{key} is not named: {:?}",
                    resolved.layer_errors
                );
            }
            Ok(())
        },
    );
}

#[test]
fn path_covers_matches_the_key_and_its_tables_only() {
    logged("path_covers_matches_the_key_and_its_tables_only", |log| {
        for (pin, key, expected) in [
            ("a", "a", true),
            ("a", "a.b", true),
            ("a.b", "a.b.c", true),
            ("a", "ab", false),
            ("a.b", "a", false),
            ("", "a", false),
            ("b", "a.b", false),
        ] {
            ensure_eq!(
                log,
                path_covers(pin, key),
                expected,
                "{pin:?} covers {key:?}"
            );
        }
        Ok(())
    });
}

#[test]
fn the_covering_pin_is_the_most_foundational_then_the_shortest() {
    logged(
        "the_covering_pin_is_the_most_foundational_then_the_shortest",
        |log| {
            let system = InjectedLayer::new(Scope::System, json!({"enforced": ["t.a"]}));
            let user = InjectedLayer::new(Scope::User, json!({"enforced": ["t"]}));
            let flags = json!({"t": {"a": 1, "b": 2}});
            let resolved = resolve(log, Some(&flags), &[system, user])?;
            let prov = &resolved.provenance;
            ensure_eq!(
                log,
                prov.pin_covering("t.a"),
                Some(("t.a", Scope::System)),
                "t.a"
            );
            ensure_eq!(
                log,
                prov.pin_covering("t.b"),
                Some(("t", Scope::User)),
                "t.b"
            );
            ensure_eq!(log, prov.pin_covering("t"), Some(("t", Scope::User)), "t");
            ensure_eq!(log, prov.pin_covering("u"), None, "u");
            ensure_eq!(log, prov.pin_covering("ta"), None, "ta");
            // Both pins drop the flags' values, each at its own path.
            ensure_eq!(
                log,
                prov.dropped.get("t.a"),
                Some(&vec![(Scope::Flags, json!(1))]),
                "dropped t.a"
            );
            ensure_eq!(
                log,
                prov.dropped.get("t.b"),
                Some(&vec![(Scope::Flags, json!(2))]),
                "dropped t.b"
            );

            // Same scope: the shorter path wins the tie.
            let user = InjectedLayer::new(Scope::User, json!({"enforced": ["t.a", "t"]}));
            let resolved = resolve(log, None, &[user])?;
            ensure_eq!(
                log,
                resolved.provenance.pin_covering("t.a"),
                Some(("t", Scope::User)),
                "tie"
            );
            Ok(())
        },
    );
}

/// `Provenance::pin_refusing_write`: the pin that refuses a write is one bound
/// strictly **below** the target scope, on the key, on a table containing it,
/// or on a key inside it; the most foundational wins, then the shortest path.
#[test]
fn the_pin_refusing_a_write_is_bound_below_the_target_and_overlaps_the_key() {
    logged(
        "the_pin_refusing_a_write_is_bound_below_the_target_and_overlaps_the_key",
        |log| {
            let system = InjectedLayer::new(Scope::System, json!({"enforced": ["t"]}));
            let user = InjectedLayer::new(Scope::User, json!({"enforced": ["u.a", "v"]}));
            let resolved = resolve(log, None, &[system, user])?;
            let prov = &resolved.provenance;
            let refusing = |key: &str, target: Scope| prov.pin_refusing_write(key, target);

            // A table pin binds every key beneath it, the table itself, and
            // nothing that merely shares its prefix.
            ensure_eq!(
                log,
                refusing("t.a", Scope::User),
                Some(("t", Scope::System)),
                "t.a under the system table pin"
            );
            ensure_eq!(
                log,
                refusing("t.a.b", Scope::Flags),
                Some(("t", Scope::System)),
                "t.a.b under the system table pin"
            );
            ensure_eq!(
                log,
                refusing("t", Scope::User),
                Some(("t", Scope::System)),
                "the pinned table itself"
            );
            ensure_eq!(
                log,
                refusing("ta", Scope::User),
                None,
                "ta shares a prefix only"
            );
            // A write of a table containing a pinned key is refused too.
            ensure_eq!(
                log,
                refusing("u", Scope::RepoUser),
                Some(("u.a", Scope::User)),
                "u contains the user pin on u.a"
            );
            ensure_eq!(
                log,
                refusing("u.a", Scope::Repo),
                Some(("u.a", Scope::User)),
                "the leaf pin"
            );
            ensure_eq!(log, refusing("u.b", Scope::Repo), None, "u.b is not pinned");
            // The pin's own scope and the scopes below it are not refused.
            ensure_eq!(log, refusing("u.a", Scope::User), None, "the pinning scope");
            ensure_eq!(log, refusing("v", Scope::DbTeam), None, "below the pin");
            ensure_eq!(log, refusing("t.a", Scope::System), None, "system pins t");
            ensure_eq!(
                log,
                refusing("v", Scope::DbWorkspace),
                Some(("v", Scope::User)),
                "just above the pin"
            );
            Ok(())
        },
    );

    logged(
        "the_pin_refusing_a_write_prefers_the_most_foundational_then_the_shortest",
        |log| {
            let system = InjectedLayer::new(Scope::System, json!({"enforced": ["t.a.b"]}));
            let user = InjectedLayer::new(Scope::User, json!({"enforced": ["t", "t.a"]}));
            let resolved = resolve(log, None, &[system, user])?;
            let prov = &resolved.provenance;
            ensure_eq!(
                log,
                prov.pin_refusing_write("t.a", Scope::Repo),
                Some(("t.a.b", Scope::System)),
                "the system pin inside t.a outranks the user pins over it"
            );
            ensure_eq!(
                log,
                prov.pin_refusing_write("t.c", Scope::Repo),
                Some(("t", Scope::User)),
                "same scope: the shorter path"
            );
            ensure_eq!(
                log,
                prov.pin_refusing_write("t.c", Scope::User),
                None,
                "the user's own pins do not refuse a user write"
            );
            Ok(())
        },
    );
}

#[test]
fn refused_pins_for_selects_the_key_and_its_tables() {
    logged("refused_pins_for_selects_the_key_and_its_tables", |log| {
        let repo = InjectedLayer::new(Scope::Repo, json!({"enforced": ["t", "t.a", "u"]}));
        let resolved = resolve(log, None, &[repo])?;
        let keys = |key: &str| -> Vec<String> {
            resolved.provenance.refused_pins_for(key).map(|r| r.key.clone()).collect()
        };
        ensure_eq!(
            log,
            keys("t.a"),
            vec!["t".to_owned(), "t.a".to_owned()],
            "t.a"
        );
        ensure_eq!(log, keys("t.b"), vec!["t".to_owned()], "t.b");
        ensure_eq!(log, keys("t"), vec!["t".to_owned()], "t");
        ensure!(log, keys("v").is_empty(), "v");
        ensure!(
            log,
            PinRefusal::SetsNothing.describe().contains("may pin only keys it sets"),
            "describe SetsNothing"
        );
        ensure!(
            log,
            PinRefusal::SecurityCritical.describe().contains("security-critical"),
            "describe SecurityCritical"
        );
        ensure!(
            log,
            PinRefusal::SandboxSetting.describe().contains("a sandbox setting"),
            "describe SandboxSetting"
        );
        Ok(())
    });
}
