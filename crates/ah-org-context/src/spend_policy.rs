// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Monotonic resolution of hierarchical `[spend]` ceilings across layers.
//!
//! Each configuration layer contributes normalised [`SpendCeilings`] (see
//! `ah_config_types::spend`) and the spend keys it pins. This module combines
//! them under [`specs/Configuration.md`] §"Non-overridable pins" and
//! [`specs/Spend-Circuit-Breakers.md`] §"Layered Precedence and Monotonic
//! Tightening":
//!
//! - **A pin comes only from a layer's `enforced` list.** A plain value is a
//!   setting, not a pin. A layer that declares `spend` pins every spend key it
//!   sets; `spend.<key>` pins one key. A pin on the table and a pin on a key both
//!   count.
//! - **Numeric caps tighten with `min()`.** Every layer's value applies under
//!   the minimum, so a lower layer can tighten a cap. A value above the binding
//!   pin is clamped to that pin and recorded as a [`PinDiagnostic`]. When two
//!   layers pin the same key, the tighter pin binds and is reported in
//!   `pinned_by`.
//! - **Unpinned values override.** Where no pin is in force, the more local
//!   explicit value replaces the earlier one. The built-in defaults are applied
//!   first, so every configured layer overrides them.
//! - **Enumerated modes are final once pinned.** A pinned `subscription_accounting`
//!   or `unpriced_model_policy` cannot be changed by a less-trusted layer. A
//!   differing request is recorded as a diagnostic.
//!
//! The functions are pure. The caller supplies the layers it loaded, so the same
//! merge serves the REST projection, `ah config --explain spend`, and the admission
//! path later.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;

use serde::Serialize;

use ah_config_types::spend::{SpendCeilings, SubscriptionAccountingMode, UnpricedModelPolicy};

/// Default soft warning threshold when no layer sets one.
pub const DEFAULT_SOFT_WARN_PERCENT: u8 = 80;
/// Default hard limit when no layer sets one.
pub const DEFAULT_HARD_LIMIT_PERCENT: u8 = 100;
/// Default grace, in seconds, before the idle agent process of a session
/// paused by budget is retired: 90 minutes (the operator's decision of
/// 2026-11-24, `specs/Spend-Circuit-Breakers.md` § "`SessionStatus::PausedByBudget`").
pub const DEFAULT_PAUSED_PROCESS_RETIRE_AFTER_SECS: u64 = 5_400;
/// Default time, in seconds, a trip page of a workspace spend circuit breaker
/// waits for an acknowledgement before the next reachable person of the
/// `spend.approve` chain is paged: 30 minutes (the operator's answer M7-3 (b)
/// of 2026-11-29, `specs/Spend-Circuit-Breakers.md` § "Workspace-Template
/// Circuit Breaker", item 10).
pub const DEFAULT_BREAKER_ESCALATION_AFTER_SECS: u64 = 1_800;

/// A configuration layer that can carry spend policy. The variants are declared
/// in trust order, most trusted first, so the derived `Ord` is precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum SpendLayer {
    /// Machine-wide configuration.
    System,
    /// Organization configuration in the database.
    OrgDb,
    /// Team configuration in the database.
    TeamDb,
    /// The repository's `.agents/config.toml`.
    Repo,
    /// The developer's user configuration.
    User,
    /// Flags given on the command line.
    Cli,
    /// The built-in defaults applied when no layer sets a value. Least
    /// authoritative: every configured layer overrides it.
    BuiltInDefault,
}

impl SpendLayer {
    /// A stable, human-readable name for CLI and REST output.
    pub fn label(self) -> &'static str {
        match self {
            SpendLayer::System => "system",
            SpendLayer::OrgDb => "org-db",
            SpendLayer::TeamDb => "team-db",
            SpendLayer::Repo => "repo",
            SpendLayer::User => "user",
            SpendLayer::Cli => "cli",
            SpendLayer::BuiltInDefault => "built-in default",
        }
    }
}

/// The spend keys one layer pins, read from its `enforced` list.
///
/// `spend` (the table) pins every spend key the layer sets. `spend.<key>` pins
/// one key. Other entries are not spend keys and are ignored here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SpendPins {
    all: bool,
    keys: BTreeSet<String>,
}

impl SpendPins {
    /// Build the pins from a layer's dotted `enforced` paths.
    pub fn from_enforced<'a>(enforced: impl IntoIterator<Item = &'a str>) -> Self {
        let mut pins = Self::default();
        for path in enforced {
            if path == "spend" {
                pins.all = true;
            } else if let Some(key) = path.strip_prefix("spend.") {
                pins.keys.insert(key.to_string());
            }
        }
        pins
    }

    /// Whether this layer pins the authored spend key `key`.
    pub fn pins(&self, key: &str) -> bool {
        self.all || self.keys.contains(key)
    }
}

/// One layer's contribution: the layer, its normalised ceilings, and the keys it pins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpendLayerPolicy {
    /// Which layer this came from.
    pub layer: SpendLayer,
    /// The caps and thresholds this layer sets. Absent fields are `None`.
    pub ceilings: SpendCeilings,
    /// The spend keys this layer pins, from its `enforced` list.
    pub pins: SpendPins,
}

/// A resolved value and the layers that decided it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resolved<T> {
    /// The effective value.
    pub value: T,
    /// The layer whose value is in effect. For a clamped value this is the
    /// pinning layer whose value it was clamped to.
    pub set_by: SpendLayer,
    /// The tightest pin that binds this field, if any layer pins it.
    pub pinned_by: Option<SpendLayer>,
}

/// A value a less-trusted layer requested that a pin refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinDiagnostic {
    /// The authored key, e.g. `monthly_usd`.
    pub field: &'static str,
    /// The layer whose request was refused.
    pub layer: SpendLayer,
    /// The value that layer asked for, rendered for the operator.
    pub requested: String,
    /// The value kept, rendered for the operator.
    pub kept: String,
    /// The pinning layer that refused it.
    pub pinned_by: SpendLayer,
}

/// The merged policy: every key that some layer or the built-in defaults set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct EffectiveSpendPolicy {
    /// Numeric ceilings and thresholds keyed by authored name, e.g.
    /// `daily_usd` (value in microdollars), `daily_tokens`, `soft_warn_percent`.
    pub numeric: BTreeMap<&'static str, Resolved<u64>>,
    /// The subscription accounting mode. Always set, because a built-in default applies.
    pub subscription_accounting: Option<Resolved<SubscriptionAccountingMode>>,
    /// The unpriced-model policy. Always set, because a built-in default applies.
    pub unpriced_model_policy: Option<Resolved<UnpricedModelPolicy>>,
    /// Every request a pin refused, in resolution order.
    pub diagnostics: Vec<PinDiagnostic>,
}

/// Sort key that puts the built-in defaults first (least authoritative, so every
/// configured layer overrides them), then the configured layers in trust order.
fn precedence_key(layer: SpendLayer) -> (bool, SpendLayer) {
    (layer != SpendLayer::BuiltInDefault, layer)
}

/// Merge the numeric values of one field.
///
/// `values` carries each layer's value and whether that layer pins the field.
/// Layers are applied in precedence order. With no pin in force, a value
/// replaces the earlier one. With a pin in force, a value only tightens the
/// effective value (`min`), and a value above the binding pin is clamped and
/// reported.
fn resolve_numeric(
    field: &'static str,
    values: &[(SpendLayer, u64, bool)],
    diagnostics: &mut Vec<PinDiagnostic>,
) -> Option<Resolved<u64>> {
    let mut sorted = values.to_vec();
    sorted.sort_by_key(|(layer, _, _)| precedence_key(*layer));

    let mut effective: Option<Resolved<u64>> = None;
    // The tightest pin seen so far and the layer that declared it.
    let mut pin: Option<(u64, SpendLayer)> = None;

    for (layer, raw, pins_field) in sorted {
        let (value, set_by) = match pin {
            Some((pinned, pinned_by)) if raw > pinned => {
                // A default cannot pin, so it is never reported as a refusal.
                if layer != SpendLayer::BuiltInDefault {
                    diagnostics.push(PinDiagnostic {
                        field,
                        layer,
                        requested: raw.to_string(),
                        kept: pinned.to_string(),
                        pinned_by,
                    });
                }
                (pinned, pinned_by)
            }
            _ => (raw, layer),
        };

        let take = match (&effective, pin) {
            // No pin in force yet: the more local explicit value overrides.
            (_, None) => true,
            (None, Some(_)) => true,
            // A pin is in force: only a tighter value may replace the current one.
            (Some(current), Some(_)) => value < current.value,
        };
        if take {
            effective = Some(Resolved {
                value,
                set_by,
                pinned_by: None,
            });
        }

        if pins_field {
            pin = match pin {
                // A later pin never replaces a tighter or equal foundational one.
                Some((pinned, _)) if raw >= pinned => pin,
                _ => Some((raw, layer)),
            };
        }
    }

    let pinned_by = pin.map(|(_, layer)| layer);
    effective.map(|mut resolved| {
        resolved.pinned_by = pinned_by;
        resolved
    })
}

/// Merge an enumerated value. A pinned value is final: the first layer in
/// precedence order that pins it sets the value, and any later differing request
/// is refused. With no pin, the more local explicit value overrides.
fn resolve_pinned<T: Copy + PartialEq + Debug>(
    field: &'static str,
    values: &[(SpendLayer, T, bool)],
    diagnostics: &mut Vec<PinDiagnostic>,
) -> Option<Resolved<T>> {
    let mut sorted = values.to_vec();
    sorted.sort_by_key(|(layer, _, _)| precedence_key(*layer));

    let mut pin: Option<(T, SpendLayer)> = None;
    let mut current: Option<Resolved<T>> = None;
    for (layer, value, pins_field) in sorted {
        if let Some((pinned, pinned_by)) = pin {
            if value != pinned && layer != SpendLayer::BuiltInDefault {
                diagnostics.push(PinDiagnostic {
                    field,
                    layer,
                    requested: format!("{value:?}"),
                    kept: format!("{pinned:?}"),
                    pinned_by,
                });
            }
            continue;
        }
        current = Some(Resolved {
            value,
            set_by: layer,
            pinned_by: None,
        });
        if pins_field {
            pin = Some((value, layer));
        }
    }
    match pin {
        Some((value, layer)) => Some(Resolved {
            value,
            set_by: layer,
            pinned_by: Some(layer),
        }),
        None => current,
    }
}

/// A numeric ceiling accessor: reads one cap or threshold from a layer's ceilings.
type CeilingAccessor = fn(&SpendCeilings) -> Option<u64>;

/// Every numeric key, with its accessor on [`SpendCeilings`].
fn numeric_fields() -> Vec<(&'static str, CeilingAccessor)> {
    vec![
        ("daily_usd", |c| c.daily.usd_microdollars),
        ("weekly_usd", |c| c.weekly.usd_microdollars),
        ("monthly_usd", |c| c.monthly.usd_microdollars),
        ("per_campaign_usd", |c| c.per_campaign.usd_microdollars),
        ("per_branch_usd", |c| c.per_branch.usd_microdollars),
        ("daily_tokens", |c| c.daily.tokens),
        ("weekly_tokens", |c| c.weekly.tokens),
        ("monthly_tokens", |c| c.monthly.tokens),
        ("per_campaign_tokens", |c| c.per_campaign.tokens),
        ("per_branch_tokens", |c| c.per_branch.tokens),
        ("soft_warn_percent", |c| c.soft_warn_percent.map(u64::from)),
        ("hard_limit_percent", |c| {
            c.hard_limit_percent.map(u64::from)
        }),
        ("subscription_window_max_percent", |c| {
            c.subscription_window_max_percent.map(u64::from)
        }),
        ("paused_process_retire_after_secs", |c| {
            c.paused_process_retire_after_secs
        }),
        ("breaker_escalation_after_secs", |c| {
            c.breaker_escalation_after_secs
        }),
    ]
}

/// Resolve every spend key across `layers`, with the built-in defaults applied
/// as the least authoritative layer.
///
/// `layers` may be given in any order; they are sorted by precedence. Passing
/// two entries for the same layer is a caller error, so callers pass one per layer.
pub fn resolve_spend_policy(layers: &[SpendLayerPolicy]) -> EffectiveSpendPolicy {
    let defaults = SpendLayerPolicy {
        layer: SpendLayer::BuiltInDefault,
        ceilings: SpendCeilings {
            soft_warn_percent: Some(DEFAULT_SOFT_WARN_PERCENT),
            hard_limit_percent: Some(DEFAULT_HARD_LIMIT_PERCENT),
            subscription_accounting: Some(SubscriptionAccountingMode::ApiEquivalent),
            unpriced_model_policy: Some(UnpricedModelPolicy::Refuse),
            paused_process_retire_after_secs: Some(DEFAULT_PAUSED_PROCESS_RETIRE_AFTER_SECS),
            breaker_escalation_after_secs: Some(DEFAULT_BREAKER_ESCALATION_AFTER_SECS),
            ..SpendCeilings::default()
        },
        pins: SpendPins::default(),
    };
    let all: Vec<&SpendLayerPolicy> = layers.iter().chain(std::iter::once(&defaults)).collect();

    let mut diagnostics = Vec::new();
    let mut numeric = BTreeMap::new();
    for (name, get) in numeric_fields() {
        let values: Vec<(SpendLayer, u64, bool)> = all
            .iter()
            .filter_map(|l| get(&l.ceilings).map(|v| (l.layer, v, l.pins.pins(name))))
            .collect();
        if let Some(resolved) = resolve_numeric(name, &values, &mut diagnostics) {
            numeric.insert(name, resolved);
        }
    }

    let accounting: Vec<(SpendLayer, SubscriptionAccountingMode, bool)> = all
        .iter()
        .filter_map(|l| {
            l.ceilings
                .subscription_accounting
                .map(|v| (l.layer, v, l.pins.pins("subscription_accounting")))
        })
        .collect();
    let unpriced: Vec<(SpendLayer, UnpricedModelPolicy, bool)> = all
        .iter()
        .filter_map(|l| {
            l.ceilings
                .unpriced_model_policy
                .map(|v| (l.layer, v, l.pins.pins("unpriced_model_policy")))
        })
        .collect();

    EffectiveSpendPolicy {
        numeric,
        subscription_accounting: resolve_pinned(
            "subscription_accounting",
            &accounting,
            &mut diagnostics,
        ),
        unpriced_model_policy: resolve_pinned("unpriced_model_policy", &unpriced, &mut diagnostics),
        diagnostics,
    }
}
