// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Field-by-field merging of profile contributions under [`crate::rules`].
//!
//! A contribution is one table that sets some profile fields — a
//! configuration layer's `[execution-profiles.<name>]`, a binding's
//! `execution-overrides`, a launch's explicit overrides — tagged with its
//! origin. Contributions are applied lowest precedence first. Every resolved
//! field remembers the origins that shaped it: one for a replaced field, every
//! contributor for a grant or a narrowed limit, because each of them
//! constrains the result.

use std::collections::{BTreeMap, BTreeSet};

use ah_config_types::execution_profiles::{
    ExecutionProfileBody, ProfileBudget, ProfileNetwork, parse_max_runtime, render_max_runtime,
};
use ah_config_types::sandbox_profiles::NetworkSetting;
use ah_rest_api_contract::{DiagnosticCode, FieldDiagnostic, FieldOrigin};
use serde_json::{Map, Value};

use crate::rules::{MergeRule, NarrowKind, flatten, rule_of, unflatten};

/// One table of profile fields and where it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Contribution {
    /// Where the table came from.
    pub origin: FieldOrigin,
    /// The fields it sets, in profile spelling.
    pub table: Map<String, Value>,
}

impl Contribution {
    /// A contribution from a typed body.
    pub fn from_body(origin: FieldOrigin, body: &ExecutionProfileBody) -> Self {
        let table = match serde_json::to_value(body) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        };
        Self { origin, table }
    }
}

/// A resolved field: its value and every origin that shaped it.
#[derive(Clone, Debug, PartialEq)]
pub struct MergedField {
    /// The value.
    pub value: Value,
    /// The origins, lowest precedence first.
    pub origins: Vec<FieldOrigin>,
}

/// The result of merging contributions.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Merged {
    fields: BTreeMap<String, MergedField>,
    diagnostics: Vec<FieldDiagnostic>,
}

impl Merged {
    /// Merge `contributions`, lowest precedence first.
    pub fn of(contributions: &[Contribution]) -> Self {
        let mut merged = Self::default();
        for contribution in contributions {
            merged.apply(contribution);
        }
        merged
    }

    /// Apply one more contribution, of higher precedence than every one
    /// applied so far.
    pub fn apply(&mut self, contribution: &Contribution) {
        for (path, value) in flatten(&contribution.table) {
            let Some(rule) = rule_of(&path) else {
                // Not a field; validation reports it.
                continue;
            };
            let origin = contribution.origin.clone();
            let existing = self.fields.remove(&path);
            let merged = match existing {
                None => first_value(&path, rule, value, origin, &mut self.diagnostics),
                Some(existing) => {
                    combine(&path, rule, existing, value, origin, &mut self.diagnostics)
                }
            };
            if let Some(field) = merged {
                self.fields.insert(path, field);
            }
        }
    }

    /// The resolved field at `path`.
    pub fn field(&self, path: &str) -> Option<&MergedField> {
        self.fields.get(path)
    }

    /// Every resolved field.
    pub fn fields(&self) -> &BTreeMap<String, MergedField> {
        &self.fields
    }

    /// Remove a field (an ambiguous inline value that is refused).
    pub fn remove(&mut self, path: &str) -> Option<MergedField> {
        self.fields.remove(path)
    }

    /// Set a field outright (the contract builder's inline layer).
    pub fn set(&mut self, path: &str, field: MergedField) {
        self.fields.insert(path.to_string(), field);
    }

    /// Diagnostics raised while merging.
    pub fn diagnostics(&self) -> &[FieldDiagnostic] {
        &self.diagnostics
    }

    /// Take the diagnostics raised while merging.
    pub fn take_diagnostics(&mut self) -> Vec<FieldDiagnostic> {
        std::mem::take(&mut self.diagnostics)
    }

    /// The resolved fields as a profile table.
    pub fn table(&self) -> Map<String, Value> {
        unflatten(self.fields.iter().map(|(path, field)| (path.as_str(), &field.value)))
    }

    /// The origins of every resolved field.
    pub fn origins(&self) -> BTreeMap<String, Vec<FieldOrigin>> {
        self.fields
            .iter()
            .map(|(path, field)| (path.clone(), field.origins.clone()))
            .collect()
    }
}

fn schema_error(path: &str, expected: &str, origin: &FieldOrigin) -> FieldDiagnostic {
    FieldDiagnostic::error(
        path,
        DiagnosticCode::SchemaViolation,
        format!("must be {expected}"),
        vec![origin.clone()],
    )
}

/// A list of strings, or a schema diagnostic.
fn string_list(
    path: &str,
    value: &Value,
    origin: &FieldOrigin,
) -> Result<Vec<String>, FieldDiagnostic> {
    serde_json::from_value::<Vec<String>>(value.clone())
        .map(dedupe)
        .map_err(|_| schema_error(path, "a list of strings", origin))
}

fn dedupe(list: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    list.into_iter().filter(|item| seen.insert(item.clone())).collect()
}

fn string_map(
    path: &str,
    value: &Value,
    origin: &FieldOrigin,
) -> Result<BTreeMap<String, Vec<String>>, FieldDiagnostic> {
    serde_json::from_value::<BTreeMap<String, Vec<String>>>(value.clone())
        .map(|map| map.into_iter().map(|(k, v)| (k, dedupe(v))).collect())
        .map_err(|_| schema_error(path, "a table of string lists", origin))
}

/// The value of a field set by its first contributor, normalized as its rule
/// combines it later.
fn first_value(
    path: &str,
    rule: MergeRule,
    value: Value,
    origin: FieldOrigin,
    diagnostics: &mut Vec<FieldDiagnostic>,
) -> Option<MergedField> {
    let value = match rule {
        MergeRule::Intersect | MergeRule::Accumulate if path != "executor.requires" => {
            match string_list(path, &value, &origin) {
                Ok(list) => serde_json::json!(list),
                Err(diagnostic) => {
                    diagnostics.push(diagnostic);
                    return None;
                }
            }
        }
        MergeRule::Accumulate => match value {
            Value::Array(items) => Value::Array(dedupe_values(items)),
            _ => {
                diagnostics.push(schema_error(path, "a list", &origin));
                return None;
            }
        },
        MergeRule::IntersectMap => match string_map(path, &value, &origin) {
            Ok(map) => serde_json::json!(map),
            Err(diagnostic) => {
                diagnostics.push(diagnostic);
                return None;
            }
        },
        MergeRule::Narrow(NarrowKind::Runtime) => match value.as_str().map(parse_max_runtime) {
            Some(Ok(seconds)) => Value::String(render_max_runtime(seconds)),
            _ => {
                diagnostics.push(FieldDiagnostic::error(
                    path,
                    DiagnosticCode::InvalidValue,
                    "must be a duration such as 30m, 2h or 1d",
                    vec![origin],
                ));
                return None;
            }
        },
        _ => value,
    };
    Some(MergedField {
        value,
        origins: vec![origin],
    })
}

fn dedupe_values(items: Vec<Value>) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Combine a resolved field with a higher-precedence contribution.
fn combine(
    path: &str,
    rule: MergeRule,
    existing: MergedField,
    value: Value,
    origin: FieldOrigin,
    diagnostics: &mut Vec<FieldDiagnostic>,
) -> Option<MergedField> {
    let mut origins = existing.origins.clone();
    let combined = match rule {
        MergeRule::Replace => {
            return Some(MergedField {
                value,
                origins: vec![origin],
            });
        }
        MergeRule::Intersect => {
            let new = match string_list(path, &value, &origin) {
                Ok(list) => list,
                Err(diagnostic) => {
                    diagnostics.push(diagnostic);
                    return Some(existing);
                }
            };
            let current: Vec<String> =
                serde_json::from_value(existing.value.clone()).unwrap_or_default();
            let allowed: BTreeSet<&String> = new.iter().collect();
            serde_json::json!(
                current.into_iter().filter(|item| allowed.contains(item)).collect::<Vec<_>>()
            )
        }
        MergeRule::IntersectMap => {
            let new = match string_map(path, &value, &origin) {
                Ok(map) => map,
                Err(diagnostic) => {
                    diagnostics.push(diagnostic);
                    return Some(existing);
                }
            };
            let current: BTreeMap<String, Vec<String>> =
                serde_json::from_value(existing.value.clone()).unwrap_or_default();
            let mut out = BTreeMap::new();
            for (key, list) in current {
                if let Some(other) = new.get(&key) {
                    let allowed: BTreeSet<&String> = other.iter().collect();
                    out.insert(
                        key,
                        list.into_iter().filter(|item| allowed.contains(item)).collect::<Vec<_>>(),
                    );
                }
            }
            serde_json::json!(out)
        }
        MergeRule::Accumulate => {
            let Value::Array(new) = value else {
                diagnostics.push(schema_error(path, "a list", &origin));
                return Some(existing);
            };
            let mut items = match existing.value {
                Value::Array(items) => items,
                _ => Vec::new(),
            };
            for item in new {
                if path == "executor.requires" {
                    if !items.contains(&item) {
                        items.push(item);
                    }
                } else if item.is_string() && !items.contains(&item) {
                    items.push(item);
                } else if !item.is_string() {
                    diagnostics.push(schema_error(path, "a list of strings", &origin));
                }
            }
            Value::Array(items)
        }
        MergeRule::Narrow(kind) => {
            match narrow(path, kind, &existing, &value, &origin, diagnostics) {
                Some(value) => value,
                None => return Some(existing),
            }
        }
    };
    origins.push(origin);
    Some(MergedField {
        value: combined,
        origins,
    })
}

/// The strictness rank of a network mode; `allowlist` and `brokered` share
/// one and are unordered against each other.
fn network_rank(mode: NetworkSetting) -> u8 {
    match mode {
        NetworkSetting::None => 0,
        NetworkSetting::Allowlist | NetworkSetting::Brokered => 1,
        NetworkSetting::Host => 2,
    }
}

/// The meet of two network allowances: the widest allowance within both.
pub fn network_meet(a: &ProfileNetwork, b: &ProfileNetwork) -> ProfileNetwork {
    use NetworkSetting as N;
    match (a.mode, b.mode) {
        (N::None, _) | (_, N::None) => ProfileNetwork {
            mode: N::None,
            allowlist: None,
        },
        (N::Host, _) => b.clone(),
        (_, N::Host) => a.clone(),
        (N::Brokered, N::Brokered) => a.clone(),
        (N::Allowlist, N::Allowlist) => {
            let other: BTreeSet<&String> = b.allowlist.iter().flatten().collect();
            ProfileNetwork {
                mode: N::Allowlist,
                allowlist: Some(
                    a.allowlist
                        .iter()
                        .flatten()
                        .filter(|host| other.contains(host))
                        .cloned()
                        .collect(),
                ),
            }
        }
        // Unordered: the only allowance within both is no egress.
        (N::Allowlist, N::Brokered) | (N::Brokered, N::Allowlist) => ProfileNetwork {
            mode: N::None,
            allowlist: None,
        },
    }
}

/// Whether `child` is within `parent`.
pub fn network_within(child: &ProfileNetwork, parent: &ProfileNetwork) -> bool {
    use NetworkSetting as N;
    match (child.mode, parent.mode) {
        (N::None, _) | (_, N::Host) => true,
        (N::Brokered, N::Brokered) => true,
        (N::Allowlist, N::Allowlist) => {
            let allowed: BTreeSet<&String> = parent.allowlist.iter().flatten().collect();
            child.allowlist.iter().flatten().all(|host| allowed.contains(host))
        }
        _ => network_rank(child.mode) < network_rank(parent.mode),
    }
}

fn narrow(
    path: &str,
    kind: NarrowKind,
    existing: &MergedField,
    value: &Value,
    origin: &FieldOrigin,
    diagnostics: &mut Vec<FieldDiagnostic>,
) -> Option<Value> {
    match kind {
        NarrowKind::Flag => match (existing.value.as_bool(), value.as_bool()) {
            (Some(a), Some(b)) => Some(Value::Bool(a && b)),
            _ => {
                diagnostics.push(schema_error(path, "true or false", origin));
                None
            }
        },
        NarrowKind::Runtime => {
            let current = existing.value.as_str().and_then(|s| parse_max_runtime(s).ok());
            match (current, value.as_str().map(parse_max_runtime)) {
                (Some(a), Some(Ok(b))) => Some(Value::String(render_max_runtime(a.min(b)))),
                _ => {
                    diagnostics.push(FieldDiagnostic::error(
                        path,
                        DiagnosticCode::InvalidValue,
                        "must be a duration such as 30m, 2h or 1d",
                        vec![origin.clone()],
                    ));
                    None
                }
            }
        }
        NarrowKind::Budget => {
            let current: Option<ProfileBudget> =
                serde_json::from_value(existing.value.clone()).ok();
            let new: Option<ProfileBudget> = serde_json::from_value(value.clone()).ok();
            match (current, new) {
                (Some(a), Some(b)) if a.unit == b.unit => Some(serde_json::json!(ProfileBudget {
                    unit: a.unit,
                    total: a.total.min(b.total),
                })),
                (Some(_), Some(_)) => {
                    let mut origins = existing.origins.clone();
                    origins.push(origin.clone());
                    diagnostics.push(FieldDiagnostic::error(
                        path,
                        DiagnosticCode::BudgetUnitMismatch,
                        "two contributors set budgets in different units; a ceiling in one \
                         unit cannot narrow a ceiling in another",
                        origins,
                    ));
                    None
                }
                _ => {
                    diagnostics.push(schema_error(path, "{ unit, total }", origin));
                    None
                }
            }
        }
        NarrowKind::Network => {
            let current: Option<ProfileNetwork> =
                serde_json::from_value(existing.value.clone()).ok();
            let new: Option<ProfileNetwork> = serde_json::from_value(value.clone()).ok();
            match (current, new) {
                (Some(a), Some(b)) => {
                    let meet = network_meet(&a, &b);
                    if meet.mode == NetworkSetting::None
                        && a.mode != NetworkSetting::None
                        && b.mode != NetworkSetting::None
                    {
                        let mut origins = existing.origins.clone();
                        origins.push(origin.clone());
                        diagnostics.push(FieldDiagnostic::warning(
                            path,
                            DiagnosticCode::NetworkNarrowedToNone,
                            "an allowlist and a brokered network allowance have no common \
                             egress, so the run gets none",
                            origins,
                        ));
                    }
                    Some(serde_json::json!(meet))
                }
                _ => {
                    diagnostics.push(schema_error(path, "{ mode, allowlist }", origin));
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn layer(scope: &str, table: Value) -> Contribution {
        Contribution {
            origin: FieldOrigin::Layer {
                scope: scope.to_string(),
                tier: "configured".to_string(),
                source: None,
            },
            table: table.as_object().unwrap().clone(),
        }
    }

    #[test]
    fn grants_intersect_and_scalars_replace() {
        let merged = Merged::of(&[
            layer(
                "system",
                json!({ "repositories": ["a", "b", "c"], "agent": "claude" }),
            ),
            layer(
                "user",
                json!({ "repositories": ["c", "b", "d"], "agent": "codex" }),
            ),
        ]);
        assert_eq!(
            merged.field("repositories").unwrap().value,
            json!(["b", "c"])
        );
        assert_eq!(merged.field("repositories").unwrap().origins.len(), 2);
        assert_eq!(merged.field("agent").unwrap().value, json!("codex"));
        assert_eq!(merged.field("agent").unwrap().origins.len(), 1);
    }

    #[test]
    fn limits_narrow_and_requirements_accumulate() {
        let merged = Merged::of(&[
            layer(
                "system",
                json!({
                    "max-runtime": "2h",
                    "budget": { "unit": "usd", "total": 10.0 },
                    "network": { "mode": "allowlist", "allowlist": ["a.com", "b.com"] },
                    "executor": { "required-hosts": ["h1"] },
                    "allow-wildcard-egress": true,
                }),
            ),
            layer(
                "user",
                json!({
                    "max-runtime": "3h",
                    "budget": { "unit": "usd", "total": 5.0 },
                    "network": { "mode": "host" },
                    "executor": { "required-hosts": ["h2"] },
                    "allow-wildcard-egress": false,
                }),
            ),
        ]);
        assert_eq!(merged.field("max-runtime").unwrap().value, json!("2h"));
        assert_eq!(merged.field("budget").unwrap().value["total"], json!(5.0));
        assert_eq!(
            merged.field("network").unwrap().value,
            json!({ "mode": "allowlist", "allowlist": ["a.com", "b.com"] })
        );
        assert_eq!(
            merged.field("executor.required-hosts").unwrap().value,
            json!(["h1", "h2"])
        );
        assert_eq!(
            merged.field("allow-wildcard-egress").unwrap().value,
            json!(false)
        );
    }

    #[test]
    fn budget_units_must_agree() {
        let merged = Merged::of(&[
            layer(
                "system",
                json!({ "budget": { "unit": "usd", "total": 10.0 } }),
            ),
            layer(
                "user",
                json!({ "budget": { "unit": "tokens", "total": 5.0 } }),
            ),
        ]);
        let diagnostic = &merged.diagnostics()[0];
        assert_eq!(diagnostic.code, DiagnosticCode::BudgetUnitMismatch);
        assert_eq!(diagnostic.origins.len(), 2);
    }

    #[test]
    fn network_meet_and_within_agree() {
        let n = |mode: NetworkSetting, list: Option<&[&str]>| ProfileNetwork {
            mode,
            allowlist: list.map(|l| l.iter().map(|s| s.to_string()).collect()),
        };
        let all = [
            n(NetworkSetting::None, None),
            n(NetworkSetting::Allowlist, Some(&["a", "b"])),
            n(NetworkSetting::Allowlist, Some(&["b", "c"])),
            n(NetworkSetting::Brokered, None),
            n(NetworkSetting::Host, None),
        ];
        for a in &all {
            for b in &all {
                let meet = network_meet(a, b);
                assert!(network_within(&meet, a), "{meet:?} within {a:?}");
                assert!(network_within(&meet, b), "{meet:?} within {b:?}");
            }
        }
        assert!(!network_within(&all[1], &all[2]));
        assert!(!network_within(&all[3], &all[1]));
    }
}
