// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX14: the roles that a merged configuration document configures
//! (`ah_extensions::role::configured_role_extensions`). The `extensions`,
//! `with` and `without` lists of each `[[review_agents]]` entry are a role's
//! Extension set. They are added under the reviewer's name beside the
//! session-loop `[roles.<role>]` tables, because a review role is just another
//! role by name. A role declares nothing only when all three lists are empty
//! (`RoleExtensions::is_empty`).
//!
//! See `specs/Extensions.md` §"Per-Role & Sub-Agent Extensions".

mod support;

use std::collections::BTreeMap;
use std::io::Write;

use ah_extensions::RoleExtensions;
use ah_extensions::role::configured_role_extensions;
use serde_json::json;
use support::logged;

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// A role's Extension lists.
fn role(extensions: &[&str], with: &[&str], without: &[&str]) -> RoleExtensions {
    RoleExtensions {
        extensions: v(extensions),
        with: v(with),
        without: v(without),
    }
}

/// A role declares nothing only when its `extensions`, `with` and `without`
/// lists are all empty. Any one non-empty list is a declaration.
///
/// Kills `crates/ah-extensions/src/role.rs:87:36: replace && with || in
/// RoleExtensions::is_empty` and `crates/ah-extensions/src/role.rs:87:60:
/// replace && with || in RoleExtensions::is_empty`. Under either mutant, a
/// role that declares exactly one list reads as empty.
#[test]
fn role_is_empty_only_when_it_declares_no_extension_list() {
    logged("role-is-empty", |log| {
        let empty = role(&[], &[], &[]);
        writeln!(log, "no lists: is_empty = {}", empty.is_empty())?;
        assert!(
            empty.is_empty(),
            "a role with no Extension lists declares nothing"
        );
        for (field, declared) in [
            ("extensions", role(&["schema-lint"], &[], &[])),
            ("with", role(&[], &["spec-review"], &[])),
            ("without", role(&[], &[], &["legacy-linter"])),
        ] {
            writeln!(log, "only `{field}`: is_empty = {}", declared.is_empty())?;
            assert!(
                !declared.is_empty(),
                "a role that declares only `{field}` declares an Extension set: {declared:?}"
            );
        }
        Ok(())
    });
}

/// Every `[[review_agents]]` entry that declares an Extension list is a role
/// by its name. Its `extensions`, `with` and `without` lists are added under
/// that name beside the session-loop `[roles.<role>]` tables. A reviewer with
/// the same name as a session-loop role extends that role's set.
///
/// Kills `crates/ah-extensions/src/role.rs:87:36: replace && with || in
/// RoleExtensions::is_empty` and `crates/ah-extensions/src/role.rs:87:60:
/// replace && with || in RoleExtensions::is_empty`. Each reviewer below
/// declares exactly one list, so under either mutant every one of them is
/// skipped as empty and only the `[roles]` tables remain.
#[test]
fn configured_roles_add_every_review_agent_that_declares_an_extension_list() {
    logged("configured-role-extensions", |log| {
        let merged = json!({
            "roles": {
                "planning": { "extensions": ["repo-stats"] },
                "reviewer": { "extensions": ["figma"] }
            },
            "review_agents": [
                { "name": "migrations", "model": "sonnet", "extensions": ["schema-lint"] },
                { "name": "style", "with": ["spec-review"] },
                { "name": "quiet", "without": ["legacy-linter"] },
                { "name": "reviewer", "blocking": true, "with": ["spec-review"] }
            ]
        });

        let configured = configured_role_extensions(&merged);
        writeln!(log, "configured roles: {configured:?}")?;
        assert_eq!(
            configured,
            BTreeMap::from([
                ("migrations".to_string(), role(&["schema-lint"], &[], &[])),
                ("planning".to_string(), role(&["repo-stats"], &[], &[])),
                ("quiet".to_string(), role(&[], &[], &["legacy-linter"])),
                (
                    "reviewer".to_string(),
                    role(&["figma"], &["spec-review"], &[])
                ),
                ("style".to_string(), role(&[], &["spec-review"], &[])),
            ]),
            "each reviewer's declared lists are its role's set, merged by name with `[roles]`"
        );
        Ok(())
    });
}
