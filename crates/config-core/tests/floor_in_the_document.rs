// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The merged document holds the policy floor's value of every
//! security-critical key (`specs/Configuration.md` § "Security-critical keys
//! and the monotonic policy floor").
//!
//! The rows go over [`SecurityCriticalKey::ALL`] and take their values from a
//! key's own order, so a new key has its rows without an edit here. A key that
//! names an entry of a table is decided somewhere else, and
//! `a_key_decided_elsewhere_is_named` asks for its reason.

use ah_config_types::policy_floor::{
    AbsentFloor, ConfigScopeTier, GrantFloor, KeyRequest, Monotonicity, PolicyFloorReport,
    SecurityCriticalKey, SecurityValue, SessionPolicy, apply_policy_floor, at_least_default,
};
use config_core::Scope;
use config_core::applied_floor::{apply_floor_to_document, decided_elsewhere};
use config_core::merge::{insert_dotted, merge_two_json};
use config_core::provenance::Provenance;
use serde_json::{Value as J, json};

/// The merged document of some layers, and where its values come from.
#[derive(Clone, Default)]
struct Merged {
    document: J,
    provenance: Provenance,
}

/// `layers`, lowest precedence first, each with one value of `key`.
fn merged(key: SecurityCriticalKey, layers: &[(Scope, &J)]) -> Merged {
    let mut merged = Merged {
        document: json!({}),
        ..Default::default()
    };
    let dotted = key.dotted().to_string();
    for (scope, value) in layers {
        let mut layer = json!({});
        insert_dotted(&mut layer, &dotted, (*value).clone());
        merge_two_json(&mut merged.document, layer);
        merged.provenance.winner.insert(dotted.clone(), *scope);
        let history = merged.provenance.changes.entry(dotted.clone()).or_default();
        history.push((*scope, (*value).clone()));
    }
    merged
}

/// `value` as the floor compares it for `key`.
fn floor_value(key: SecurityCriticalKey, value: &J) -> SecurityValue {
    match value {
        J::Bool(flag) => SecurityValue::Bool(*flag),
        J::String(text) => SecurityValue::text(text),
        J::Number(number) if key.lattice() == Monotonicity::AtLeast => {
            SecurityValue::Count(number.as_u64().expect("a count"))
        }
        J::Array(items) if items.iter().all(J::is_string) => {
            SecurityValue::list(items.iter().filter_map(J::as_str))
        }
        other => SecurityValue::text(other.to_string()),
    }
}

fn floor(key: SecurityCriticalKey, merged: &Merged, session: SessionPolicy) -> PolicyFloorReport {
    let history = merged.provenance.changes.get(key.dotted()).into_iter().flatten();
    let history = history
        .map(|(scope, value)| {
            (
                merged.provenance.policy_scope_ref(*scope),
                floor_value(key, value),
            )
        })
        .collect();
    apply_policy_floor(&[KeyRequest { key, history }], session)
}

fn applied(key: SecurityCriticalKey, before: &Merged, session: SessionPolicy) -> Merged {
    let report = floor(key, before, session);
    let mut after = before.clone();
    apply_floor_to_document(&mut after.document, &mut after.provenance, &report);
    assert_eq!(
        after.provenance.changes,
        before.provenance.changes,
        "{}",
        key.dotted()
    );
    after
}

fn value_of(key: SecurityCriticalKey, document: &J) -> Option<&J> {
    key.dotted().split('.').try_fold(document, |table, name| table.get(name))
}

/// A stricter and a weaker value of `key`, by its order; `None` for a key
/// without one. For a key that only a trusted layer sets, just two values.
fn stricter_and_weaker(key: SecurityCriticalKey) -> Option<(J, J)> {
    Some(match key.lattice() {
        Monotonicity::BoolSafe(safe) => (json!(safe), json!(!safe)),
        Monotonicity::Ladder(rungs) => (json!(rungs[rungs.len() - 1]), json!(rungs[0])),
        Monotonicity::GrowIsRelaxing | Monotonicity::Intersection { .. } => {
            (json!(["a"]), json!(["a", "b"]))
        }
        Monotonicity::GrowIsTightening => (json!(["a", "b"]), json!(["a"])),
        Monotonicity::AtMost => (json!("1m"), json!("2m")),
        Monotonicity::AtLeast => {
            let default = at_least_default(key).expect("a default");
            (json!(default + 1), json!(default - 1))
        }
        Monotonicity::TrustedScopesOnly => (json!("own"), json!("other")),
        Monotonicity::Unordered => return None,
    })
}

/// The value of `key` when a repository alone sets `weaker`.
fn alone(key: SecurityCriticalKey, weaker: &J) -> Option<J> {
    if key.lattice() == Monotonicity::TrustedScopesOnly {
        return None;
    }
    match key.absent_floor() {
        AbsentFloor::LowerScopeStands => return Some(weaker.clone()),
        // `weaker` is the lowest rung, below the built-in one.
        AbsentFloor::BuiltInRungIsTheFloor(rung) => return Some(json!(rung)),
        AbsentFloor::SafeValueIsTheDefault => {}
    }
    Some(match key.lattice() {
        Monotonicity::BoolSafe(safe) => json!(safe),
        Monotonicity::Ladder(rungs) => json!(rungs[rungs.len() - 1]),
        Monotonicity::GrowIsRelaxing => json!([]),
        Monotonicity::AtLeast => json!(at_least_default(key).expect("a default")),
        other => panic!("{}: a safe value in {other:?}", key.dotted()),
    })
}

fn written_keys() -> impl Iterator<Item = SecurityCriticalKey> {
    let all = SecurityCriticalKey::ALL.iter().copied();
    all.filter(|key| decided_elsewhere(*key).is_none())
}

/// `document` holds what the floor's report gives for `key`.
#[track_caller]
fn check_against_the_report(key: SecurityCriticalKey, before: &Merged, after: &Merged) {
    let report = floor(key, before, SessionPolicy::UNRESTRICTED);
    let effective = report.row(key).expect("its row").effective.clone();
    let held = value_of(key, &after.document).map(|value| floor_value(key, value));
    assert_eq!(held, effective, "{}", key.dotted());
}

#[test]
fn every_key_has_the_floors_value() {
    let (user, repo) = (Scope::User, Scope::Repo);
    let mut ordered = 0;
    for key in written_keys() {
        let name = key.dotted();
        let Some((stricter, weaker)) = stricter_and_weaker(key) else {
            // No order: a trusted layer's value stands, with its layer, and a
            // repository's counts only where no trusted layer sets one.
            let (own, other) = (json!("own"), json!("other"));
            let before = merged(key, &[(user, &own), (repo, &other)]);
            let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
            assert_eq!(value_of(key, &after.document), Some(&own), "{name}");
            assert_eq!(after.provenance.winner.get(name), Some(&user), "{name}");
            check_against_the_report(key, &before, &after);

            let before = merged(key, &[(repo, &other)]);
            let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
            assert_eq!(after.document, before.document, "{name}");
            assert_eq!(after.provenance.winner.get(name), Some(&repo), "{name}");
            continue;
        };
        ordered += 1;

        let before = merged(key, &[(user, &stricter), (repo, &weaker)]);
        let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
        assert_eq!(value_of(key, &after.document), Some(&stricter), "{name}");
        assert_eq!(after.provenance.winner.get(name), Some(&user), "{name}");
        check_against_the_report(key, &before, &after);

        // A repository's stricter value stands, where values can be compared.
        let before = merged(key, &[(user, &weaker), (repo, &stricter)]);
        let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
        let (value, winner) = match key.lattice() {
            Monotonicity::TrustedScopesOnly | Monotonicity::AtMost => (&weaker, user),
            _ => (&stricter, repo),
        };
        assert_eq!(value_of(key, &after.document), Some(value), "{name}");
        assert_eq!(after.provenance.winner.get(name), Some(&winner), "{name}");
        check_against_the_report(key, &before, &after);

        // The user's own weaker value is the user's to set.
        let before = merged(key, &[(Scope::System, &stricter), (user, &weaker)]);
        let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
        check_against_the_report(key, &before, &after);
    }
    assert!(ordered > 0);
}

/// What a repository alone sets. A value that is removed is read like one that
/// no layer sets, and the floor gives the same for both, so a reader's own
/// default is what the user has without the repository.
#[test]
fn a_repositorys_lone_value_is_the_floors() {
    for key in written_keys() {
        let Some((_, weaker)) = stricter_and_weaker(key) else {
            continue;
        };
        let name = key.dotted();
        let before = merged(key, &[(Scope::Repo, &weaker)]);
        let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
        let expected = alone(key, &weaker);
        assert_eq!(value_of(key, &after.document), expected.as_ref(), "{name}");
        check_against_the_report(key, &before, &after);
        let origin = (expected.as_ref() == Some(&weaker)).then_some(&Scope::Repo);
        assert_eq!(after.provenance.winner.get(name), origin, "{name}");
        if expected.is_none() {
            let unset = floor(key, &Merged::default(), SessionPolicy::UNRESTRICTED);
            let removed = floor(key, &before, SessionPolicy::UNRESTRICTED);
            assert_eq!(
                removed.row(key).expect("its row").effective,
                unset.row(key).expect("its row").effective,
                "{name}"
            );
        }
    }
}

/// A document with another kind of value in the place of a key's table, or with
/// none, gets the user's value.
#[test]
fn a_table_of_another_kind_gives_way() {
    for key in written_keys() {
        let Some((stricter, _)) = stricter_and_weaker(key) else {
            continue;
        };
        let name = key.dotted();
        let names: Vec<&str> = name.split('.').collect();
        for depth in 1..names.len() {
            let table = names[..depth].join(".");
            for stand_in in [json!([]), json!(["a"]), json!("a"), json!({})] {
                let mut before = merged(key, &[(Scope::User, &stricter)]);
                before.document = json!({});
                insert_dotted(&mut before.document, &table, stand_in.clone());
                let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
                assert_eq!(
                    value_of(key, &after.document),
                    Some(&stricter),
                    "{name}, {table} = {stand_in}"
                );
            }
        }
        let mut before = merged(key, &[(Scope::User, &stricter)]);
        before.document = json!({});
        let after = applied(key, &before, SessionPolicy::UNRESTRICTED);
        assert_eq!(value_of(key, &after.document), Some(&stricter), "{name}");
    }
}

/// A key that a third-party grant refuses holds the value that the grant
/// requires, and the refusal stays in the report. A key that no layer sets
/// stays unset.
#[test]
fn a_refused_key_holds_what_the_grant_requires() {
    let grant = SessionPolicy::THIRD_PARTY;
    for key in written_keys() {
        let name = key.dotted();
        let unset = applied(key, &Merged::default(), grant);
        assert_eq!(unset.document, J::Null, "{name}");
        assert!(unset.provenance.winner.is_empty(), "{name}");

        let (asked, required) = match key.grant_floor() {
            GrantFloor::Pin { required, .. } => (json!("another"), json!(required)),
            GrantFloor::PinBool { required, .. } => (json!(!required), json!(required)),
            GrantFloor::Forbid {
                forbidden, floor, ..
            } => (json!(forbidden), json!(floor)),
            GrantFloor::WorkspaceRelativeOnly { .. }
                if key.lattice() == Monotonicity::GrowIsRelaxing =>
            {
                (json!(["/outside"]), json!([]))
            }
            // No value satisfies the grant: the refusal is the answer.
            GrantFloor::WorkspaceRelativeOnly { .. } => (json!(["/outside"]), json!(["/outside"])),
            GrantFloor::ConfiguredScopesOnly { .. } => (json!("another"), json!("another")),
            GrantFloor::LatticeOnly => continue,
        };
        let before = merged(key, &[(Scope::Repo, &asked)]);
        assert!(
            floor(key, &before, grant).first_refusal().is_some(),
            "{name}"
        );
        let after = applied(key, &before, grant);
        assert_eq!(value_of(key, &after.document), Some(&required), "{name}");
    }
}

/// A trusted layer's `[branch]` hook stands against a repository's, with its
/// layer; a repository's hook stands with its layer where no trusted layer sets
/// one, and that layer decides whether it runs. Under a grant, a hook that no
/// configured layer sets is refused, and the document keeps it as it is.
#[test]
fn a_branch_hook_keeps_its_value_and_its_layer() {
    let own = json!("own");
    for key in [
        SecurityCriticalKey::BranchPreCreate,
        SecurityCriticalKey::BranchPostCreate,
    ] {
        let name = key.dotted();
        for (session, grant) in [
            (SessionPolicy::UNRESTRICTED, false),
            (SessionPolicy::THIRD_PARTY, true),
        ] {
            for scope in Scope::ALL.iter().copied() {
                let untrusted = scope.trust_tier() == ConfigScopeTier::Untrusted;
                let refused = grant && scope.trust_tier() != ConfigScopeTier::Configured;
                for hook in [json!("a command"), json!(["a", "command"])] {
                    let before = merged(key, &[(scope, &hook)]);
                    let after = applied(key, &before, session);
                    assert_eq!(
                        value_of(key, &after.document),
                        Some(&hook),
                        "{name}, {scope:?} alone"
                    );
                    assert_eq!(after.provenance.winner.get(name), Some(&scope), "{name}");
                    let report = floor(key, &before, session);
                    assert_eq!(
                        report.first_refusal().is_some(),
                        refused,
                        "{name}, {scope:?}"
                    );

                    let before = merged(key, &[(Scope::User, &own), (scope, &hook)]);
                    let after = applied(key, &before, session);
                    let (value, winner) = if untrusted && !grant {
                        (&own, Scope::User)
                    } else {
                        (&hook, scope)
                    };
                    assert_eq!(
                        value_of(key, &after.document),
                        Some(value),
                        "{name}, {scope:?} over the user's"
                    );
                    assert_eq!(after.provenance.winner.get(name), Some(&winner), "{name}");
                    let report = floor(key, &before, session);
                    assert_eq!(
                        report.first_refusal().is_some(),
                        refused,
                        "{name}, {scope:?}"
                    );
                }
            }
        }
    }
}

/// The list of secret sources that the launch hands to the shield is a trusted
/// layer's: a repository's list, an empty one included, does not take its place,
/// and counts only where no trusted layer sets one.
#[test]
fn a_repositorys_secret_sources_do_not_replace_the_users() {
    let key = SecurityCriticalKey::SecretShieldingSources;
    let name = key.dotted();
    let users = json!(["~/.aws/credentials", ".env"]);
    for (session, grant) in [
        (SessionPolicy::UNRESTRICTED, false),
        (SessionPolicy::THIRD_PARTY, true),
    ] {
        for repos in [json!([]), json!(["secrets/token"])] {
            let before = merged(key, &[(Scope::User, &users), (Scope::Repo, &repos)]);
            let after = applied(key, &before, session);
            if grant {
                // The user's home-anchored source is refused under a grant.
                assert!(
                    floor(key, &before, session).first_refusal().is_some(),
                    "{repos}"
                );
                continue;
            }
            assert_eq!(
                value_of(key, &after.document),
                Some(&users),
                "{name}, {repos}"
            );
            assert_eq!(
                after.provenance.winner.get(name),
                Some(&Scope::User),
                "{repos}"
            );
            check_against_the_report(key, &before, &after);
        }
        let repos = json!(["secrets/token"]);
        let before = merged(key, &[(Scope::Repo, &repos)]);
        let after = applied(key, &before, session);
        assert_eq!(value_of(key, &after.document), Some(&repos), "{name} alone");
        assert_eq!(
            after.provenance.winner.get(name),
            Some(&Scope::Repo),
            "{name} alone"
        );
        assert!(
            floor(key, &before, session).first_refusal().is_none(),
            "{name} alone"
        );
    }
}

/// A key that has no path of its own in the document, a key of `[agent-config]`
/// and `[extensions] default` are named with what decides them. Their own rows are in
/// `ah-config-types` (`data_sources/tests.rs`, `account_policy.rs`,
/// `tests/agent_config_sac_m1.rs`, `tests/vcs_activity_metrics.rs`), in
/// `ah-credentials` (`config.rs`), in `ah-extensions` (`floor.rs`) and in
/// `otel_trusted_layers.rs`.
#[test]
fn a_key_decided_elsewhere_is_named() {
    for key in SecurityCriticalKey::ALL.iter().copied() {
        let name = key.dotted();
        let elsewhere = name.contains('*')
            || name.starts_with("agent-config.")
            || key == SecurityCriticalKey::TelemetryOtelHeadersEnv
            || key == SecurityCriticalKey::ExtensionsDefault;
        assert_eq!(decided_elsewhere(key).is_some(), elsewhere, "{name}");
    }
}
