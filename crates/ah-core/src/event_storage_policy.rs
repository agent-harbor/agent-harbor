// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event storage policy configuration.
//!
//! Controls how session events are persisted and served, offering different
//! storage/latency tradeoffs depending on deployment needs.

/// Policy controlling how session events are stored and served.
///
/// Different policies offer different storage/latency tradeoffs:
/// - `AhrOnly`: Minimal storage, higher read latency (decompress on read)
/// - `SqliteIndexed`: Fast reads via SQLite index, AHR for detail/replay
/// - `Hybrid`: Full events in both SQLite and AHR (most storage, fastest reads)
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStoragePolicy {
    /// Events stored only in AHR files (Brotli-compressed).
    /// Historic events reconstructed by reading AHR on demand.
    /// Lowest storage cost, highest read latency for historic sessions.
    AhrOnly,

    /// Lightweight index in SQLite (event type, timestamp, summary, AHR offset).
    /// Full event details read from AHR file on demand.
    /// Moderate storage (small SQLite rows + AHR), fast list queries.
    #[default]
    SqliteIndexed,

    /// Full event JSON stored in both SQLite and AHR.
    /// Fastest reads (no AHR decompression for event serving).
    /// Highest storage cost (event data duplicated).
    Hybrid,
}

impl EventStoragePolicy {
    /// Whether this policy writes events to SQLite.
    pub fn writes_to_sqlite(&self) -> bool {
        matches!(self, Self::SqliteIndexed | Self::Hybrid)
    }

    /// Whether this policy writes full event JSON to SQLite (vs just index).
    pub fn writes_full_events_to_sqlite(&self) -> bool {
        matches!(self, Self::Hybrid)
    }

    /// Whether this policy writes events to AHR files.
    pub fn writes_to_ahr(&self) -> bool {
        // All policies write to AHR — it's the source of truth
        true
    }

    /// Whether historic event serving requires reading AHR files.
    pub fn reads_from_ahr_for_history(&self) -> bool {
        matches!(self, Self::AhrOnly)
    }
}

impl std::fmt::Display for EventStoragePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AhrOnly => write!(f, "ahr_only"),
            Self::SqliteIndexed => write!(f, "sqlite_indexed"),
            Self::Hybrid => write!(f, "hybrid"),
        }
    }
}

impl std::str::FromStr for EventStoragePolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ahr_only" => Ok(Self::AhrOnly),
            "sqlite_indexed" => Ok(Self::SqliteIndexed),
            "hybrid" => Ok(Self::Hybrid),
            other => Err(format!(
                "unknown event storage policy '{}': expected ahr_only, sqlite_indexed, or hybrid",
                other
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn default_is_sqlite_indexed() {
        assert_eq!(
            EventStoragePolicy::default(),
            EventStoragePolicy::SqliteIndexed
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn writes_to_sqlite_per_variant() {
        assert!(!EventStoragePolicy::AhrOnly.writes_to_sqlite());
        assert!(EventStoragePolicy::SqliteIndexed.writes_to_sqlite());
        assert!(EventStoragePolicy::Hybrid.writes_to_sqlite());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn writes_full_events_to_sqlite_per_variant() {
        assert!(!EventStoragePolicy::AhrOnly.writes_full_events_to_sqlite());
        assert!(!EventStoragePolicy::SqliteIndexed.writes_full_events_to_sqlite());
        assert!(EventStoragePolicy::Hybrid.writes_full_events_to_sqlite());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn writes_to_ahr_all_variants() {
        assert!(EventStoragePolicy::AhrOnly.writes_to_ahr());
        assert!(EventStoragePolicy::SqliteIndexed.writes_to_ahr());
        assert!(EventStoragePolicy::Hybrid.writes_to_ahr());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reads_from_ahr_for_history_per_variant() {
        assert!(EventStoragePolicy::AhrOnly.reads_from_ahr_for_history());
        assert!(!EventStoragePolicy::SqliteIndexed.reads_from_ahr_for_history());
        assert!(!EventStoragePolicy::Hybrid.reads_from_ahr_for_history());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn deserialize_from_string() {
        let ahr: EventStoragePolicy = serde_json::from_str(r#""ahr_only""#).unwrap();
        assert_eq!(ahr, EventStoragePolicy::AhrOnly);

        let indexed: EventStoragePolicy = serde_json::from_str(r#""sqlite_indexed""#).unwrap();
        assert_eq!(indexed, EventStoragePolicy::SqliteIndexed);

        let hybrid: EventStoragePolicy = serde_json::from_str(r#""hybrid""#).unwrap();
        assert_eq!(hybrid, EventStoragePolicy::Hybrid);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn from_str_parsing() {
        assert_eq!(
            "ahr_only".parse::<EventStoragePolicy>().unwrap(),
            EventStoragePolicy::AhrOnly
        );
        assert_eq!(
            "sqlite_indexed".parse::<EventStoragePolicy>().unwrap(),
            EventStoragePolicy::SqliteIndexed
        );
        assert_eq!(
            "hybrid".parse::<EventStoragePolicy>().unwrap(),
            EventStoragePolicy::Hybrid
        );
        assert!("unknown".parse::<EventStoragePolicy>().is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn display_roundtrips_with_from_str() {
        for policy in [
            EventStoragePolicy::AhrOnly,
            EventStoragePolicy::SqliteIndexed,
            EventStoragePolicy::Hybrid,
        ] {
            let s = policy.to_string();
            let parsed: EventStoragePolicy = s.parse().unwrap();
            assert_eq!(parsed, policy);
        }
    }
}
