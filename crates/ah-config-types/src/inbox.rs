// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[inbox]` — how the inbox orders the items waiting for the user
//! (`specs/Inbox-Prioritization.md`, Configuration).
//!
//! ```toml
//! [inbox]
//! default-priority = "normal"
//! cache-boost = true
//! boost-threshold = 25000
//! local-boost-threshold = "10s"
//! recency-window = "10m"      # or "off"
//! reach-margin = "auto"       # or a duration
//! notify-before = "off"       # or a duration
//! ```
//!
//! Every key but `default-priority` is read by the server that orders the
//! inbox (`ah-rest-server`'s `inbox` module). A malformed value is reported
//! naming its key and the section's defaults apply, so a typo in an ordering
//! preference never keeps a server from starting. Durations use the configuration duration syntax
//! ([`crate::duration`]) and are typed as strings, like `default-priority`,
//! so that a bad value is reported where it is read instead of dropping the
//! whole layer at schema validation.

use serde::{Deserialize, Serialize};

/// `[inbox]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct InboxConfig {
    /// Priority of a session created without one: `urgent`, `high`, `normal`
    /// or `low`. Participates in the standard precedence chain below
    /// `--priority` and `AH_PRIORITY`; `normal` when no layer sets it.
    ///
    /// Typed as a string rather than as the level enum on purpose: a layer
    /// that fails schema validation is dropped whole, so a misspelled level
    /// would silently discard every other key of its file. The CLI resolver
    /// validates the value and reports which layer holds a bad one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_priority: Option<String>,

    /// Apply the cache-warm boost (`true` when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_boost: Option<bool>,

    /// Minimum stake, in base-input-token equivalents, for a cache-warm
    /// boost (25000 when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boost_threshold: Option<u64>,

    /// Minimum expected prefill time for a cache-warm boost on local
    /// inference, a duration (`10s` when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_boost_threshold: Option<String>,

    /// How long a session that just stopped stays boosted: a duration or
    /// `off` (`10m` when unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recency_window: Option<String>,

    /// Time an operator needs to read and answer an item: a duration or
    /// `auto` (60 s for caches of 10 minutes or less, 3 minutes above; the
    /// default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach_margin: Option<String>,

    /// Raise `SessionCacheExpiring` this long before a boosted cache
    /// deadline: a duration or `off` (the default).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_before: Option<String>,
}

impl InboxConfig {
    /// The `[inbox]` section of a resolved configuration document; the
    /// default section when it has none.
    pub fn from_resolved(resolved: &serde_json::Value) -> Result<Self, String> {
        match resolved.get("inbox") {
            None | Some(serde_json::Value::Null) => Ok(Self::default()),
            Some(section) => serde_json::from_value(section.clone())
                .map_err(|e| format!("invalid [inbox] section: {e}")),
        }
    }
}
