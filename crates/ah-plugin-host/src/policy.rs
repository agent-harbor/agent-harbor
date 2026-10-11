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
//! hard ceiling, tightening direction, requestability), so the schema, the
//! defaults, the bounds and the merge cannot drift apart. The table is
//! rendered in `specs/Plugin-Framework.md` §"Trusted `[plugin-host]` policy".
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

use serde::{Deserialize, Serialize};

/// Which direction makes a knob stricter for the plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tighter {
    /// A smaller value is stricter (ceilings, budgets, deadlines).
    Lower,
    /// A larger value is stricter (restart delays, crash window, recovery).
    Higher,
}

macro_rules! knobs {
    ($(
        $(#[$meta:meta])*
        $variant:ident => $field:ident, $key:literal, default $default:expr,
        floor $floor:expr, ceiling $ceiling:expr, $tighter:ident, requestable $req:literal;
    )+) => {
        /// One policy knob. The table this enum is generated from is the single
        /// source of truth for the schema key, default, hard floor/ceiling,
        /// tightening direction and whether a manifest may request it.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Knob {
            $( $(#[$meta])* $variant, )+
        }

        impl Knob {
            /// Every knob, in declaration order.
            pub const ALL: &'static [Knob] = &[ $( Knob::$variant, )+ ];

            /// The `[plugin-host]` key (kebab-case).
            pub const fn key(self) -> &'static str {
                match self { $( Knob::$variant => $key, )+ }
            }

            /// The documented default when the trusted policy omits the key.
            pub const fn default_value(self) -> u64 {
                match self { $( Knob::$variant => $default, )+ }
            }

            /// The hard minimum any policy or request may use.
            pub const fn floor(self) -> u64 {
                match self { $( Knob::$variant => $floor, )+ }
            }

            /// The hard maximum any policy or request may use.
            pub const fn ceiling(self) -> u64 {
                match self { $( Knob::$variant => $ceiling, )+ }
            }

            /// Which direction is stricter for the plugin.
            pub const fn tighter(self) -> Tighter {
                match self { $( Knob::$variant => Tighter::$tighter, )+ }
            }

            /// Whether a plugin manifest may request (tighten) this knob.
            pub const fn requestable(self) -> bool {
                match self { $( Knob::$variant => $req, )+ }
            }

            const fn index(self) -> usize {
                self as usize
            }
        }

        /// The raw, deny-unknown-fields `[plugin-host]` table. Every key is
        /// optional; omitted keys take [`Knob::default_value`]. The same shape
        /// is used for a manifest's limit *requests*, which may only tighten.
        #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case", deny_unknown_fields)]
        pub struct PluginHostPolicyConfig {
            $(
                $(#[$meta])*
                #[serde(default, skip_serializing_if = "Option::is_none")]
                pub $field: Option<u64>,
            )+
        }

        impl PluginHostPolicyConfig {
            /// The value set for `knob`, if any.
            pub fn get(&self, knob: Knob) -> Option<u64> {
                match knob { $( Knob::$variant => self.$field, )+ }
            }

            /// Set (or clear) the value for `knob`.
            pub fn set(&mut self, knob: Knob, value: Option<u64>) -> &mut Self {
                match knob { $( Knob::$variant => self.$field = value, )+ }
                self
            }
        }
    };
}

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;
const SECOND_MS: u64 = 1000;
const MINUTE_MS: u64 = 60 * SECOND_MS;
const HOUR_MS: u64 = 60 * MINUTE_MS;
const DAY_MS: u64 = 24 * HOUR_MS;

knobs! {
    /// First restart delay after a crash; doubles per consecutive restart.
    RestartInitialDelayMs => restart_initial_delay_ms, "restart-initial-delay-ms",
        default 250, floor 10, ceiling MINUTE_MS, Higher, requestable true;
    /// Cap on the exponential restart delay; also the open-circuit cool-down
    /// before a half-open probe child is started.
    RestartMaxDelayMs => restart_max_delay_ms, "restart-max-delay-ms",
        default 30 * SECOND_MS, floor 10, ceiling HOUR_MS, Higher, requestable true;
    /// Downward jitter applied to every delay, as a percentage of it.
    RestartJitterPercent => restart_jitter_percent, "restart-jitter-percent",
        default 20, floor 0, ceiling 100, Higher, requestable false;
    /// Sliding window in which crashes are counted toward `max-crashes`.
    CrashWindowMs => crash_window_ms, "crash-window-ms",
        default MINUTE_MS, floor 100, ceiling DAY_MS, Higher, requestable true;
    /// Crashes within `crash-window-ms` that open the circuit and emit the
    /// persistent crash-loop transition.
    MaxCrashes => max_crashes, "max-crashes",
        default 5, floor 1, ceiling 1000, Lower, requestable true;
    /// Restarts allowed in one crash episode; exhaustion halts the child until
    /// an explicit reset.
    RestartBudget => restart_budget, "restart-budget",
        default 20, floor 0, ceiling 10_000, Lower, requestable true;
    /// Continuous ready time that ends a crash episode and clears a persistent
    /// condition.
    StableRecoveryMs => stable_recovery_ms, "stable-recovery-ms",
        default MINUTE_MS, floor 10, ceiling DAY_MS, Higher, requestable true;
    /// Bound on spawn-to-handshake-accepted.
    HandshakeTimeoutMs => handshake_timeout_ms, "handshake-timeout-ms",
        default 10 * SECOND_MS, floor 10, ceiling 5 * MINUTE_MS, Lower, requestable true;
    /// Default and maximum per-request deadline (queueing included).
    RequestDeadlineMs => request_deadline_ms, "request-deadline-ms",
        default 30 * SECOND_MS, floor 1, ceiling HOUR_MS, Lower, requestable true;
    /// Graceful shutdown window before the process tree is force-killed.
    ShutdownGraceMs => shutdown_grace_ms, "shutdown-grace-ms",
        default 2 * SECOND_MS, floor 0, ceiling MINUTE_MS, Lower, requestable true;
    /// Consecutive deadline misses after which the child is treated as hung,
    /// killed and counted as a crash.
    DeadlineMissesBeforeKill => deadline_misses_before_kill, "deadline-misses-before-kill",
        default 3, floor 1, ceiling 1000, Lower, requestable true;
    /// How long a written request that its owner abandoned (deadline, owner
    /// cancellation or a dropped request future) may stay unanswered after the
    /// adapter's cancel notification. The abandoned request keeps its in-flight
    /// slot meanwhile (the child's declared concurrency is never exceeded); a
    /// child still sitting on it when the grace ends is killed as unresponsive.
    AbandonGraceMs => abandon_grace_ms, "abandon-grace-ms",
        default 5 * SECOND_MS, floor 10, ceiling 5 * MINUTE_MS, Lower, requestable true;
    /// Bytes of stderr tail retained per child (older bytes are counted and
    /// discarded; stderr is always drained so a child never blocks on it).
    StderrMaxBytes => stderr_max_bytes, "stderr-max-bytes",
        default 64 * KIB, floor 0, ceiling 16 * MIB, Lower, requestable true;
    /// Maximum NDJSON line in either direction.
    MaxLineBytes => max_line_bytes, "max-line-bytes",
        default MIB, floor KIB, ceiling 64 * MIB, Lower, requestable true;
    /// Maximum JSON array/object nesting of an inbound message.
    MaxJsonDepth => max_json_depth, "max-json-depth",
        default 64, floor 2, ceiling 128, Lower, requestable true;
    /// Requests admitted per child (queued plus in flight); more fail fast.
    QueueCapacity => queue_capacity, "queue-capacity",
        default 64, floor 1, ceiling 65_536, Lower, requestable true;
    /// Requests written to the child but not yet answered. The handshake may
    /// negotiate it lower, never higher.
    MaxInFlight => max_in_flight, "max-in-flight",
        default 8, floor 1, ceiling 4096, Lower, requestable true;
    /// Child-originated notifications/requests buffered for the owner; an
    /// owner that subscribed but stops draining trips only that child.
    InboundQueueCapacity => inbound_queue_capacity, "inbound-queue-capacity",
        default 1024, floor 1, ceiling 65_536, Lower, requestable true;
    /// Memory ceiling for the child (Windows: Job committed memory for the whole
    /// tree; Linux: `RLIMIT_DATA` per process; macOS: not kernel-enforced).
    MemoryMaxBytes => memory_max_bytes, "memory-max-bytes",
        default GIB, floor 16 * MIB, ceiling 64 * GIB, Lower, requestable true;
}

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
