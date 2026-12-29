// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The merge rule of every profile field (`specs/Execution-Profiles.md` §
//! "Merge and narrowing rules").
//!
//! A profile is merged field by field. Most fields are tables or scalars that
//! the higher-precedence contributor **replaces**; security grants are
//! **intersected** across every contributor that sets them, so no layer and no
//! override can add to what another layer granted; a few limits are
//! **narrowed** (the stricter value wins); and executor requirements are
//! **accumulated**, because a requirement added anywhere can only shrink the
//! set of executors that qualify.
//!
//! The `executor` and `tools` tables are merged per key (`executor.requires`,
//! `tools.per-adapter`, …), `sandbox.sudo` apart from the rest of `sandbox`, and
//! every other field as a whole. [`FIELD_RULES`] is
//! the complete table; `rules_cover_every_schema_key` (below) fails when a
//! field is added to the schema without a rule.

use serde_json::{Map, Value};

/// How the contributors to one field are combined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeRule {
    /// The highest-precedence contributor's value.
    Replace,
    /// A grant: the intersection of every contributor's list.
    Intersect,
    /// A grant keyed by name: the keys every contributor names, each list
    /// intersected.
    IntersectMap,
    /// The union of every contributor's list (executor requirements).
    Accumulate,
    /// A narrowed value; the stricter one wins.
    Narrow(NarrowKind),
}

/// The order a narrowed field is compared in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NarrowKind {
    /// `network`: `none` strictest, `host` widest; `allowlist` and `brokered`
    /// between and unordered against each other; allowlists intersect.
    Network,
    /// `budget`: the lower total of the same unit.
    Budget,
    /// `max-runtime`: the shorter duration.
    Runtime,
    /// A permission flag: `false` wins.
    Flag,
}

/// Every field path and its rule. Paths are top-level keys, except that the
/// `executor` and `tools` tables are split into their keys and `sandbox.sudo`
/// has its own.
pub const FIELD_RULES: &[(&str, MergeRule)] = &[
    ("description", MergeRule::Replace),
    ("workspace", MergeRule::Replace),
    ("snapshot-preference", MergeRule::Replace),
    ("projects", MergeRule::Replace),
    ("repositories", MergeRule::Intersect),
    ("repository-source", MergeRule::Replace),
    ("workspace-path", MergeRule::Replace),
    ("sandbox-profile", MergeRule::Replace),
    ("sandbox", MergeRule::Replace),
    (SANDBOX_SUDO, MergeRule::Replace),
    ("sudo", MergeRule::Replace),
    ("secret-shielding", MergeRule::Replace),
    ("starting-point", MergeRule::Replace),
    ("working-copy-mode", MergeRule::Replace),
    ("agent", MergeRule::Replace),
    ("model", MergeRule::Replace),
    ("agents", MergeRule::Replace),
    ("task-executor", MergeRule::Replace),
    ("extensions", MergeRule::Replace),
    ("auto-answer", MergeRule::Replace),
    ("workspace-template", MergeRule::Replace),
    ("capabilities", MergeRule::Intersect),
    ("credential-refs", MergeRule::Intersect),
    ("data-sources", MergeRule::Intersect),
    ("tools.adapter-installs", MergeRule::Intersect),
    ("tools.per-adapter", MergeRule::IntersectMap),
    ("tools.network-agnostic", MergeRule::Intersect),
    ("tools.external-mcp", MergeRule::Intersect),
    ("network", MergeRule::Narrow(NarrowKind::Network)),
    (
        "allow-lower-tier-sandbox",
        MergeRule::Narrow(NarrowKind::Flag),
    ),
    ("allow-wildcard-egress", MergeRule::Narrow(NarrowKind::Flag)),
    ("runtime", MergeRule::Replace),
    ("executor.requires", MergeRule::Accumulate),
    ("executor.required-hosts", MergeRule::Accumulate),
    ("executor.optional-hosts", MergeRule::Replace),
    ("executor.fleet", MergeRule::Replace),
    ("budget", MergeRule::Narrow(NarrowKind::Budget)),
    ("max-runtime", MergeRule::Narrow(NarrowKind::Runtime)),
    ("delivery", MergeRule::Replace),
    ("sub-sessions", MergeRule::Replace),
];

/// The tables merged per key.
pub const SPLIT_TABLES: &[&str] = &["executor", "tools"];

/// The `sudo` table of `sandbox`, merged apart from the rest of `sandbox`: a
/// layer that may not set it (`specs/Configuration.md` § "`[sudo]` Section")
/// does not replace it by setting another key of `sandbox`.
const SANDBOX_SUDO: &str = "sandbox.sudo";

/// The grant fields: never widened by a later layer, an override or a child.
pub const GRANT_FIELDS: &[&str] = &[
    "repositories",
    "capabilities",
    "credential-refs",
    "data-sources",
    "tools.adapter-installs",
    "tools.per-adapter",
    "tools.network-agnostic",
    "tools.external-mcp",
];

/// The rule of `path`, if it is a field.
pub fn rule_of(path: &str) -> Option<MergeRule> {
    FIELD_RULES.iter().find(|(field, _)| *field == path).map(|(_, rule)| *rule)
}

/// Whether an inline launch and a profile that set `a` and `b` set one field: a
/// request's `sandbox` holds its `sudo`, so a caller who sends one does not get
/// a profile's other part unseen.
pub fn is_one_inline_field(a: &str, b: &str) -> bool {
    let whole = |path| {
        if path == SANDBOX_SUDO {
            "sandbox"
        } else {
            path
        }
    };
    whole(a) == whole(b)
}

/// A profile table as `path → value`, splitting [`SPLIT_TABLES`]. Keys that are
/// not fields are kept under their own name, so validation can report them.
pub fn flatten(table: &Map<String, Value>) -> Vec<(String, Value)> {
    let mut out = Vec::new();
    for (key, value) in table {
        match (SPLIT_TABLES.contains(&key.as_str()), value) {
            (true, Value::Object(inner)) => {
                for (inner_key, inner_value) in inner {
                    out.push((format!("{key}.{inner_key}"), inner_value.clone()));
                }
            }
            // A null sets nothing, so it replaces no other layer's `sandbox.sudo`.
            (_, Value::Null) if key == "sandbox" => {}
            (_, Value::Object(sandbox)) if key == "sandbox" && sandbox.contains_key("sudo") => {
                let mut rest = sandbox.clone();
                let sudo = rest.remove("sudo").unwrap_or_default();
                if !rest.is_empty() {
                    out.push((key.clone(), Value::Object(rest)));
                }
                out.push((SANDBOX_SUDO.to_string(), sudo));
            }
            _ => out.push((key.clone(), value.clone())),
        }
    }
    out
}

/// The inverse of [`flatten`].
pub fn unflatten<'a>(fields: impl IntoIterator<Item = (&'a str, &'a Value)>) -> Map<String, Value> {
    let mut out = Map::new();
    for (path, value) in fields {
        match path.split_once('.') {
            Some((table, key)) if SPLIT_TABLES.contains(&table) || path == SANDBOX_SUDO => {
                let entry =
                    out.entry(table.to_string()).or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(inner) = entry {
                    inner.insert(key.to_string(), value.clone());
                }
            }
            _ => {
                let mut value = value.clone();
                // `sandbox.sudo` may have come first.
                if let (Value::Object(table), Some(Value::Object(earlier))) =
                    (&mut value, out.get_mut(path))
                {
                    table.append(earlier);
                }
                out.insert(path.to_string(), value);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_config_types::execution_profiles::{
        ExecutionProfileBody, ProfileExecutor, ProfileTools,
    };
    use std::collections::BTreeSet;

    fn schema_keys<T: schemars::JsonSchema>() -> BTreeSet<String> {
        let schema = schemars::schema_for!(T);
        schema
            .schema
            .object
            .as_ref()
            .map(|object| object.properties.keys().cloned().collect())
            .unwrap_or_default()
    }

    #[test]
    fn rules_cover_every_schema_key() {
        let mut expected = BTreeSet::from([SANDBOX_SUDO.to_string()]);
        for key in schema_keys::<ExecutionProfileBody>() {
            match key.as_str() {
                "executor" => {
                    for inner in schema_keys::<ProfileExecutor>() {
                        expected.insert(format!("executor.{inner}"));
                    }
                }
                "tools" => {
                    for inner in schema_keys::<ProfileTools>() {
                        expected.insert(format!("tools.{inner}"));
                    }
                }
                _ => {
                    expected.insert(key);
                }
            }
        }
        let ruled: BTreeSet<String> = FIELD_RULES.iter().map(|(p, _)| p.to_string()).collect();
        assert_eq!(
            ruled, expected,
            "every profile field needs exactly one merge rule"
        );
        for grant in GRANT_FIELDS {
            assert!(
                matches!(
                    rule_of(grant),
                    Some(MergeRule::Intersect | MergeRule::IntersectMap)
                ),
                "grant {grant} must be intersected"
            );
        }
    }

    #[test]
    fn flatten_and_unflatten_are_inverse() {
        let table = serde_json::json!({
            "workspace": "ws",
            "executor": { "required-hosts": ["a"], "requires": [] },
            "tools": { "per-adapter": { "i": ["t"] } },
            "sandbox": { "mode": "static", "sudo": { "run-as": "r" } },
        });
        let flat = flatten(table.as_object().unwrap());
        assert!(flat.iter().any(|(p, _)| p == "executor.required-hosts"));
        let back = unflatten(flat.iter().map(|(p, v)| (p.as_str(), v)));
        assert_eq!(Value::Object(back), table);
        let back = unflatten(flat.iter().rev().map(|(p, v)| (p.as_str(), v)));
        assert_eq!(Value::Object(back), table);
        for sandbox in [serde_json::json!({}), serde_json::json!({ "sudo": {} })] {
            let table = serde_json::json!({ "sandbox": sandbox });
            let flat = flatten(table.as_object().unwrap());
            assert_eq!(flat.len(), 1, "{flat:?}");
            let back = unflatten(flat.iter().map(|(p, v)| (p.as_str(), v)));
            assert_eq!(Value::Object(back), table);
        }
    }
}
