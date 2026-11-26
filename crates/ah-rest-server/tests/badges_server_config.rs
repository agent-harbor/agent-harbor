// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Badge milestone M6 (D7): the standalone REST server's `[badges]` section
//! (`specs/Configuration.md` § "`[badges]` Section", "Readers" and
//! "Refusal").
//!
//! The server reads the section from its own TOML file, with unknown keys
//! refused, and refuses to start when an entry is malformed or out of range.
//! With no section the periodic detector runs on the built-in defaults (one
//! minute, 90 days).
//!
//! # Stand-ins
//!
//! None. Real TOML files in a temporary directory, loaded by the server's own
//! `ServerConfig::load_toml_file`.

use std::time::Duration;

use ah_rest_server::badge_periodic_merge::DetectorSettings;
use ah_rest_server::config::{ConfigError, ServerConfig};

/// Load `text` as the server's TOML file, as `ah-rest-server --config` does.
fn load(text: &str) -> Result<ServerConfig, ConfigError> {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("server.toml");
    std::fs::write(&path, text).expect("write the configuration");
    ServerConfig::default().load_toml_file(&path.to_string_lossy())
}

#[test]
fn the_servers_badges_section_sets_the_detector_and_refuses_bad_values() {
    let defaults = load("[server]\ncors = true\n").expect("loads");
    assert_eq!(
        defaults.badge_merge_detector,
        Some(DetectorSettings::default())
    );
    assert_eq!(
        DetectorSettings::default().candidate_refresh,
        Duration::from_secs(60)
    );

    let set =
        load("[badges]\nmerge-detector-interval = \"2m\"\nmerge-detector-lookback = \"30d\"\n")
            .expect("loads");
    let settings = set.badge_merge_detector.expect("the detector runs");
    assert_eq!(settings.candidate_refresh, Duration::from_secs(120));
    assert_eq!(settings.max_age, Duration::from_secs(30 * 86_400));

    for (text, key) in [
        (
            "[badges]\nmerge-detector-interval = \"1s\"\n",
            "badges.merge-detector-interval",
        ),
        (
            "[badges]\nmerge-detector-lookback = \"100d\"\n",
            "badges.merge-detector-lookback",
        ),
    ] {
        match load(text) {
            Err(ConfigError::InvalidValue { key: refused, .. }) => assert_eq!(refused, key),
            other => panic!("{text} must refuse the file naming {key}: {other:?}"),
        }
    }
    assert!(
        load("[badges]\nmerge-detector-intervall = \"2m\"\n").is_err(),
        "an unknown key refuses the file"
    );
}
