// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[badges]` section of the user's own configuration, as the per-user
//! daemon and `ah server start` run the periodic badge merge detector with
//! it (`specs/Configuration.md` § "`[badges]` Section"; badge milestone M6,
//! operator decision D7 of 2026-11-24).
//!
//! The section is machine-wide, read as `[repository-fetcher]` is
//! ([`crate::host_section_config`]): from the system, managed and user files
//! of the host configuration only; any other layer's value is ignored with a
//! warning naming its scope. A malformed or out-of-range value, or one of
//! those files not loading at all, turns the **detector** off (logged with
//! the key or the file) and nothing else: running it on the defaults would
//! watch requests the user chose not to, or pass at a cadence they turned
//! down. Sessions' finalizations still observe merges (badge M3).

use ah_config_types::badges::BadgesConfig;
use ah_rest_server::badge_periodic_merge::DetectorSettings;

use crate::config::ConfigResult;

/// The detector's settings under `config`: the built-in defaults with the
/// section laid over them, or `None` (the detector off) when the section is
/// refused. An ignored value is logged.
pub fn detector_settings(config: &ConfigResult) -> Option<DetectorSettings> {
    let resolved = match crate::host_section_config::resolve::<BadgesConfig>(config) {
        Ok(resolved) => resolved,
        Err(error) => return refused(&error),
    };
    crate::host_section_config::log_ignored::<BadgesConfig>(&resolved.ignored);
    Some(DetectorSettings::default().with_badges_settings(&resolved.settings))
}

/// [`detector_settings`] of the host configuration loaded now
/// ([`crate::config::load_host_config`]). A configuration that does not load
/// turns the detector off, as a refused value does.
pub fn configured_detector_settings() -> Option<DetectorSettings> {
    match crate::config::load_host_config() {
        Ok(config) => detector_settings(&config),
        Err(error) => refused(&error),
    }
}

fn refused(error: &anyhow::Error) -> Option<DetectorSettings> {
    tracing::error!(
        error = %format!("{error:#}"),
        "badge merge detector: the [badges] configuration is refused; periodic merge detection \
         is off until it is corrected"
    );
    None
}

#[cfg(test)]
mod tests {
    //! The daemon's reading of the user's own file over the real
    //! `config-core` loader, as [`crate::repository_fetcher_config`]'s tests
    //! read it: each test points the per-user locations at a private
    //! directory ([`crate::test_env::TestUserProfile`], so the user file is
    //! `$AH_HOME/config.toml`) and writes a real file there.

    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::test_env::{EnvSnapshot, TestUserProfile};

    fn write_user_config(text: &str) -> PathBuf {
        let home = std::env::var_os("AH_HOME").expect("the test profile sets AH_HOME");
        let path = PathBuf::from(home).join("config.toml");
        std::fs::write(&path, text).expect("write the user configuration");
        path
    }

    /// The user's file sets the cadence and the lookback; a key it does not
    /// set keeps its default.
    #[test]
    #[serial_test::serial(env)]
    fn the_users_file_sets_the_detectors_cadence_and_lookback() {
        let _env = EnvSnapshot::take();
        let _profile = TestUserProfile::enter();
        write_user_config(
            "[badges]\nmerge-detector-interval = \"5m\"\nmerge-detector-lookback = \"30d\"\n",
        );
        let settings = configured_detector_settings().expect("the detector runs");
        assert_eq!(settings.candidate_refresh, Duration::from_secs(300));
        assert_eq!(settings.max_age, Duration::from_secs(30 * 86_400));

        write_user_config("[badges]\nmerge-detector-lookback = \"7d\"\n");
        let settings = configured_detector_settings().expect("the detector runs");
        assert_eq!(
            settings.candidate_refresh,
            DetectorSettings::default().candidate_refresh
        );
        assert_eq!(settings.max_age, Duration::from_secs(7 * 86_400));

        write_user_config("");
        assert_eq!(
            configured_detector_settings(),
            Some(DetectorSettings::default())
        );
    }

    /// An out-of-range value turns the detector off rather than running it
    /// on the defaults; so does a user file the loader drops whole.
    #[test]
    #[serial_test::serial(env)]
    fn a_refused_value_turns_the_detector_off() {
        let _env = EnvSnapshot::take();
        let _profile = TestUserProfile::enter();
        for text in [
            "[badges]\nmerge-detector-interval = \"5s\"\n",
            "[badges]\nmerge-detector-lookback = \"120d\"\n",
            "[badges]\nmerge-detector-lookback = \"0d\"\n",
            // A number where a duration string belongs: the schema refuses
            // the whole file.
            "[badges]\nmerge-detector-interval = 60\n",
        ] {
            write_user_config(text);
            assert_eq!(configured_detector_settings(), None, "{text}");
        }
    }
}
