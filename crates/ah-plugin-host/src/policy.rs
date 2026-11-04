// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted `[plugin-host]` policy schema and the tighten-only merge.
//!
//! The policy is **trusted** input: owner-local or administrator configuration
//! (never repository content or a plugin manifest). It fixes, per owner, the
//! restart/backoff/crash-window/circuit parameters and the bounded I/O and
//! resource ceilings every child of that owner runs under.
//!
//! A plugin's manifest may *request* limits ([`PluginHostPolicy::tighten`]).
//! A request may only make the effective plan **tighter**; a request that would
//! widen any value, names a knob that is not requestable, or falls outside the
//! hard bounds is rejected before any child starts.
//!
//! Every knob is declared once in [`Knob`]'s table (key, default, hard floor,
//! hard ceiling, tightening direction, requestability, description), which
//! lives with the other configuration sections in
//! [`ah_config_types::plugin_host`] — so the configuration schema
//! (`config_core::SchemaRoot`, `specs/config.schema.expected.json`), the
//! defaults, the bounds and the merge cannot drift apart. This module
//! re-exports it. The table is rendered in `specs/Plugin-Framework.md`
//! §"Trusted `[plugin-host]` policy"; [`crate::config`] loads the table from
//! the layered configuration, from trusted scopes only.
//!
//! ```toml
//! [plugin-host]
//! restart-initial-delay-ms = 250
//! restart-max-delay-ms = 30000
//! max-crashes = 5
//! queue-capacity = 64
//! ```

use std::fmt;
use std::time::Duration;

pub use ah_config_types::plugin_host::{Knob, PluginHostPolicyConfig, Tighter};
use serde::Deserialize;

/// Why a policy or a manifest request was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// A value lies outside the knob's hard `[floor, ceiling]`.
    #[error("`{key}` = {value} is outside the hard bounds [{floor}, {ceiling}]")]
    OutOfBounds {
        /// The knob key.
        key: &'static str,
        /// The rejected value.
        value: u64,
        /// Hard floor.
        floor: u64,
        /// Hard ceiling.
        ceiling: u64,
    },
    /// A manifest requested a knob only trusted policy may set.
    #[error("`{key}` may only be set by trusted policy, not requested by a manifest")]
    NotRequestable {
        /// The knob key.
        key: &'static str,
    },
    /// A manifest request would widen the trusted policy.
    #[error("`{key}` request {requested} widens the trusted policy value {allowed}")]
    Widens {
        /// The knob key.
        key: &'static str,
        /// The requested value.
        requested: u64,
        /// The trusted value it would widen.
        allowed: u64,
    },
    /// The combination of values cannot be honoured.
    #[error("impossible policy: {0}")]
    Impossible(&'static str),
    /// The TOML document could not be parsed or carried an unknown key.
    #[error("invalid [plugin-host] policy: {0}")]
    Parse(String),
}

/// A validated, effective policy: every knob has a value inside its hard
/// bounds and the combination is satisfiable.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PluginHostPolicy {
    values: [u64; Knob::ALL.len()],
}

impl Default for PluginHostPolicy {
    /// The documented defaults (always valid).
    fn default() -> Self {
        let mut values = [0; Knob::ALL.len()];
        for knob in Knob::ALL {
            values[knob.index()] = knob.default_value();
        }
        Self { values }
    }
}

impl fmt::Debug for PluginHostPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        for knob in Knob::ALL {
            map.entry(&knob.key(), &self.get(*knob));
        }
        map.finish()
    }
}

impl PluginHostPolicy {
    /// Build the trusted policy from a parsed `[plugin-host]` table: omitted
    /// keys take their defaults; every value must lie within its hard bounds
    /// and the combination must be satisfiable.
    pub fn from_config(config: &PluginHostPolicyConfig) -> Result<Self, PolicyError> {
        let mut policy = Self::default();
        for knob in Knob::ALL {
            if let Some(value) = config.get(*knob) {
                check_bounds(*knob, value)?;
                policy.values[knob.index()] = value;
            }
        }
        policy.check_satisfiable()?;
        Ok(policy)
    }

    /// Parse the `[plugin-host]` table out of a TOML document. Other top-level
    /// tables are ignored (they belong to other subsystems); unknown keys
    /// *inside* `[plugin-host]` are rejected. A document without the table
    /// yields the defaults.
    pub fn from_toml_document(document: &str) -> Result<Self, PolicyError> {
        let value: toml::Table =
            toml::from_str(document).map_err(|error| PolicyError::Parse(error.to_string()))?;
        let config = match value.get("plugin-host") {
            Some(table) => PluginHostPolicyConfig::deserialize(table.clone())
                .map_err(|error| PolicyError::Parse(error.to_string()))?,
            None => PluginHostPolicyConfig::default(),
        };
        Self::from_config(&config)
    }

    /// The effective value of `knob`.
    pub fn get(&self, knob: Knob) -> u64 {
        self.values[knob.index()]
    }

    /// Apply a manifest's limit requests. Each requested knob must be
    /// requestable, inside its hard bounds and no wider than this policy;
    /// the result must remain satisfiable. Omitted knobs keep this policy's
    /// value. `self` is never modified.
    pub fn tighten(&self, requests: &PluginHostPolicyConfig) -> Result<Self, PolicyError> {
        let mut effective = self.clone();
        for knob in Knob::ALL {
            let Some(requested) = requests.get(*knob) else {
                continue;
            };
            if !knob.requestable() {
                return Err(PolicyError::NotRequestable { key: knob.key() });
            }
            check_bounds(*knob, requested)?;
            let allowed = self.get(*knob);
            let widens = match knob.tighter() {
                Tighter::Lower => requested > allowed,
                Tighter::Higher => requested < allowed,
            };
            if widens {
                return Err(PolicyError::Widens {
                    key: knob.key(),
                    requested,
                    allowed,
                });
            }
            effective.values[knob.index()] = requested;
        }
        effective.check_satisfiable()?;
        Ok(effective)
    }

    /// Reject combinations no child could run under.
    fn check_satisfiable(&self) -> Result<(), PolicyError> {
        if self.get(Knob::RestartMaxDelayMs) < self.get(Knob::RestartInitialDelayMs) {
            return Err(PolicyError::Impossible(
                "restart-max-delay-ms is below restart-initial-delay-ms",
            ));
        }
        if self.get(Knob::MaxInFlight) > self.get(Knob::QueueCapacity) {
            return Err(PolicyError::Impossible(
                "max-in-flight exceeds queue-capacity (in-flight requests occupy queue slots)",
            ));
        }
        Ok(())
    }

    /// The restart/circuit parameters as a [`RestartPolicy`].
    pub fn restart_policy(&self) -> RestartPolicy {
        RestartPolicy {
            initial_delay: self.millis(Knob::RestartInitialDelayMs),
            max_delay: self.millis(Knob::RestartMaxDelayMs),
            jitter_percent: u8::try_from(self.get(Knob::RestartJitterPercent)).unwrap_or(100),
            crash_window: self.millis(Knob::CrashWindowMs),
            max_crashes: self.count(Knob::MaxCrashes),
            restart_budget: self.count(Knob::RestartBudget),
            stable_recovery: self.millis(Knob::StableRecoveryMs),
        }
    }

    /// The knob as a millisecond [`Duration`].
    pub fn millis(&self, knob: Knob) -> Duration {
        Duration::from_millis(self.get(knob))
    }

    /// The knob as a `u32` count (all count knobs have ceilings below
    /// `u32::MAX`, so this never saturates for a validated policy).
    pub fn count(&self, knob: Knob) -> u32 {
        u32::try_from(self.get(knob)).unwrap_or(u32::MAX)
    }

    /// The knob as a `usize` size (saturating on 32-bit targets).
    pub fn size(&self, knob: Knob) -> usize {
        usize::try_from(self.get(knob)).unwrap_or(usize::MAX)
    }
}

fn check_bounds(knob: Knob, value: u64) -> Result<(), PolicyError> {
    if value < knob.floor() || value > knob.ceiling() {
        return Err(PolicyError::OutOfBounds {
            key: knob.key(),
            value,
            floor: knob.floor(),
            ceiling: knob.ceiling(),
        });
    }
    Ok(())
}

/// Restart, crash-window and circuit parameters for one child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RestartPolicy {
    /// First restart delay; doubles per consecutive restart.
    pub initial_delay: Duration,
    /// Cap on the restart delay and the open-circuit cool-down.
    pub max_delay: Duration,
    /// Downward jitter as a percentage (0–100) of each delay.
    pub jitter_percent: u8,
    /// Sliding crash-counting window.
    pub crash_window: Duration,
    /// Crashes within the window that open the circuit.
    pub max_crashes: u32,
    /// Restarts allowed per crash episode.
    pub restart_budget: u32,
    /// Continuous ready time that ends an episode / clears a condition.
    pub stable_recovery: Duration,
}
