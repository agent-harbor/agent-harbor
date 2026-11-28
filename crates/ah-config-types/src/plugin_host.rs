// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted `[plugin-host]` configuration table (Plugin Framework X10).
//!
//! The table configures every `ah_plugin_host::PluginHost` an owner embeds:
//! restart/backoff/crash-window/circuit parameters and the bounded I/O and
//! resource ceilings every plugin child of that owner runs under. It is
//! **trusted** input — settable only from trusted configuration scopes, never
//! from a repository's `.agents/config*.toml` nor from a plugin manifest (a
//! manifest may only *request* tighter values, through
//! `ah_plugin_host::PluginHostPolicy::tighten`). The layered-configuration
//! loader that enforces this is `ah_plugin_host::config`.
//!
//! Every knob is declared once in [`Knob`]'s table — key, default, hard
//! floor, hard ceiling, tightening direction, requestability and description —
//! so the deserialized shape ([`PluginHostPolicyConfig`]), its JSON Schema
//! (part of `config_core::SchemaRoot` and of
//! `specs/config.schema.expected.json`), the defaults, the bounds and the
//! tighten-only merge cannot drift apart. The table is rendered in
//! `specs/Plugin-Framework.md` §"Trusted `[plugin-host]` policy" and
//! `specs/Configuration.md` §"`[plugin-host]` Section".
//!
//! ```toml
//! [plugin-host]
//! restart-initial-delay-ms = 250
//! restart-max-delay-ms = 30000
//! max-crashes = 5
//! queue-capacity = 64
//! ```
//!
//! # Self-contained on purpose
//!
//! `config-core`'s build script renders `specs/config.schema.expected.json`
//! from a mirror of `SchemaRoot`, and a build script cannot depend on the
//! crates it describes. It includes **this file** by path
//! (`#[path = "…/ah-config-types/src/plugin_host.rs"]`) instead of
//! transcribing the table, so the checked-in schema is generated from the
//! same declaration as the runtime type. Keep this file dependent on `std`,
//! `serde` and `schemars` only, and free of `crate::` paths.

use serde::{Deserialize, Serialize};

/// The configuration table's name.
pub const TABLE: &str = "plugin-host";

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
        $(#[doc = $doc:literal])+
        $variant:ident => $field:ident, $key:literal, default $default:expr,
        floor $floor:expr, ceiling $ceiling:expr, $tighter:ident, requestable $req:literal;
    )+) => {
        /// One policy knob. The table this enum is generated from is the single
        /// source of truth for the schema key, default, hard floor/ceiling,
        /// tightening direction, whether a manifest may request it, and its
        /// description.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Knob {
            $( $(#[doc = $doc])+ $variant, )+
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

            /// The knob's documentation, one doc-comment line per element
            /// (each with the leading space `///` leaves).
            const fn doc_lines(self) -> &'static [&'static str] {
                match self { $( Knob::$variant => &[ $( $doc, )+ ], )+ }
            }

            /// The position of this knob in [`Knob::ALL`].
            pub const fn index(self) -> usize {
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
                $(#[doc = $doc])+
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

impl Knob {
    /// The knob with configuration key `key`, if any.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|knob| knob.key() == key)
    }

    /// The knob's documentation as one line of prose (its doc comment with
    /// the lines joined), as the JSON Schema and the docs show it.
    pub fn description(self) -> String {
        self.doc_lines().iter().map(|line| line.trim()).collect::<Vec<_>>().join(" ")
    }
}

/// `value` as the JSON value type `schemars` uses for a schema's `default`,
/// built through `serde` alone: this crate deliberately does not depend on
/// `serde_json` (the `platform/` workspace pins this crate's dependency set in
/// its own lock file), so the value type is inferred from the field rather
/// than named.
fn json_integer<T: serde::de::DeserializeOwned>(value: u64) -> Option<T> {
    use serde::de::IntoDeserializer;
    T::deserialize(IntoDeserializer::<serde::de::value::Error>::into_deserializer(value)).ok()
}

/// The JSON Schema of the table, generated from [`Knob`]'s table: every key
/// an optional non-negative integer with its default, hard floor (`minimum`)
/// and hard ceiling (`maximum`); no other key (`additionalProperties: false`,
/// matching `deny_unknown_fields`).
///
/// Implemented by hand rather than derived: `schemars`' `range` attribute
/// takes literals only, and the bounds here are the table's expressions.
impl schemars::JsonSchema for PluginHostPolicyConfig {
    fn is_referenceable() -> bool {
        // Inlined into `SchemaRoot`'s `plugin-host` property, like the
        // derived sections (the snapshot is generated with inlined
        // subschemas).
        false
    }

    fn schema_name() -> String {
        "PluginHostPolicyConfig".to_owned()
    }

    fn json_schema(_generator: &mut schemars::r#gen::SchemaGenerator) -> schemars::schema::Schema {
        use schemars::schema::{
            InstanceType, Metadata, NumberValidation, ObjectValidation, Schema, SchemaObject,
        };
        let mut properties = schemars::Map::new();
        for knob in Knob::ALL {
            let property = SchemaObject {
                metadata: Some(Box::new(Metadata {
                    description: Some(knob.description()),
                    default: json_integer(knob.default_value()),
                    ..Metadata::default()
                })),
                instance_type: Some(InstanceType::Integer.into()),
                format: Some("uint64".to_owned()),
                number: Some(Box::new(NumberValidation {
                    // Every bound is far below 2^53, so it is exact as f64.
                    minimum: Some(knob.floor() as f64),
                    maximum: Some(knob.ceiling() as f64),
                    ..NumberValidation::default()
                })),
                ..SchemaObject::default()
            };
            properties.insert(knob.key().to_owned(), Schema::Object(property));
        }
        Schema::Object(SchemaObject {
            metadata: Some(Box::new(Metadata {
                description: Some(
                    "Trusted plugin-host policy (Plugin Framework X10): restart, crash-window, \
                     circuit, deadline, I/O and resource limits for every plugin child an \
                     owner supervises. Settable only from trusted scopes (system, user, \
                     database, environment, --config, flags); a repository's \
                     .agents/config.toml or .agents/config.user.toml may not set it. Every \
                     key is optional and takes its default."
                        .to_owned(),
                ),
                ..Metadata::default()
            })),
            instance_type: Some(InstanceType::Object.into()),
            object: Some(Box::new(ObjectValidation {
                properties,
                additional_properties: Some(Box::new(Schema::Bool(false))),
                ..ObjectValidation::default()
            })),
            ..SchemaObject::default()
        })
    }
}
