// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolution of `--auto-answer-timing`, **when** the Manager evaluates a
//! waiting item (`specs/Inbox-Prioritization.md` § "Deadline-anchored
//! timing"; the schedule itself is `ah_manager_agent::decision::timing`).
//!
//! The flag participates in the standard precedence chain
//! (`specs/Configuration.md`): `--auto-answer-timing`, then the `--config`
//! file, then `AH_AUTO_ANSWER_TIMING`, then the repo-user, repo, user and
//! system `[manager] auto-answer-timing`. Like every precedence-participating
//! flag it is an `Option` with **no clap default**; the default (`elapsed`) is
//! applied here, after the layers merge.
//!
//! The environment and the files spell the setting differently, so it is read
//! from the provenance ([`crate::layered_setting`]). The file key is a plain
//! string in `crate::config::ManagerConfig`, so a misspelled mode reaches this
//! resolver, which names the layer, instead of silently dropping its whole
//! file.

use crate::layered_setting::LayeredSetting;
use ah_domain_types::AutoAnswerTiming;
use anyhow::Result;
use config_core::provenance::Provenance;

/// The environment variable that sets the timing below the flag.
pub const AUTO_ANSWER_TIMING_ENV_VAR: &str = "AH_AUTO_ANSWER_TIMING";

/// The configuration key every file layer spells the timing with.
pub const AUTO_ANSWER_TIMING_KEY: &str = "manager.auto-answer-timing";

/// The setting's environment and file spellings.
const AUTO_ANSWER_TIMING_SETTING: LayeredSetting = LayeredSetting {
    env_var: AUTO_ANSWER_TIMING_ENV_VAR,
    // `AH_` stripped and kebab-cased by the environment layer.
    env_key: "auto-answer-timing",
    env_label: "auto-answer timing",
    file_key: AUTO_ANSWER_TIMING_KEY,
    file_label: "[manager] auto-answer-timing",
    expected: "one of elapsed, cache-deadline, earliest",
};

/// Resolve the timing mode of the tasks the current command creates.
///
/// `flag` is `--auto-answer-timing` as clap parsed it (clap has already
/// refused an unknown mode there). Every layer that set a value is validated,
/// even under the flag, so a broken configuration is reported when it is
/// first read rather than when the override goes away.
pub fn resolve_auto_answer_timing(
    flag: Option<AutoAnswerTiming>,
    provenance: &Provenance,
) -> Result<AutoAnswerTiming> {
    let layered = AUTO_ANSWER_TIMING_SETTING.effective::<AutoAnswerTiming>(provenance)?;
    Ok(flag.or(layered.map(|(_, mode)| mode)).unwrap_or_default())
}

/// [`resolve_auto_answer_timing`] against a loaded configuration.
pub fn resolve_auto_answer_timing_from_config(
    flag: Option<AutoAnswerTiming>,
    config: &crate::config::ConfigResult,
) -> Result<AutoAnswerTiming> {
    resolve_auto_answer_timing(flag, &config.provenance)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    /// One layer file's body: the mode under `[manager]`, or a layer that
    /// says nothing about the timing (so the test also proves an unrelated
    /// file does not reset the value).
    fn body(mode: Option<&str>) -> String {
        match mode {
            Some(mode) => format!("[manager]\nauto-answer-timing = \"{mode}\"\n"),
            None => "ui = \"tui\"\n".to_string(),
        }
    }

    fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(format!("{name}.toml"));
        std::fs::write(&path, body).expect("write layer");
        path
    }

    /// Load the four file scopes (lowest first: system, user, repo,
    /// repo-user), an optional `--config` file and an optional environment
    /// value through the real loader, and resolve.
    fn resolve_with(
        dir: &Path,
        files: [String; 4],
        cli_config: Option<&str>,
        env: Option<&str>,
        flag: Option<AutoAnswerTiming>,
    ) -> Result<AutoAnswerTiming> {
        let [system, user, repo, repo_user] = files;
        let paths = config_core::paths::Paths {
            system: write(dir, "system", &system),
            user: write(dir, "user", &user),
            repo: Some(write(dir, "repo", &repo)),
            repo_user: Some(write(dir, "repo-user", &repo_user)),
            cli_config: cli_config.map(|mode| write(dir, "cli", &body(Some(mode)))),
        };
        // The real loader reads the environment layer from the process
        // environment, which is what makes these tests `#[serial]`; the
        // snapshot puts a developer's own value back afterwards.
        let _env = crate::test_env::EnvSnapshot::take();
        match env {
            Some(value) => unsafe { std::env::set_var(AUTO_ANSWER_TIMING_ENV_VAR, value) },
            None => unsafe { std::env::remove_var(AUTO_ANSWER_TIMING_ENV_VAR) },
        }
        let resolved = config_core::load_all(&paths, None).expect("load layers");
        assert!(
            resolved.layer_errors.is_empty(),
            "every layer must load (an invalid mode must reach the resolver, not drop \
             its file): {:?}",
            resolved.layer_errors
        );
        resolve_auto_answer_timing(flag, &resolved.provenance)
    }

    fn resolve(
        dir: &Path,
        files: [Option<&str>; 4],
        env: Option<&str>,
        flag: Option<AutoAnswerTiming>,
    ) -> Result<AutoAnswerTiming> {
        resolve_with(dir, files.map(body), None, env, flag)
    }

    /// `--auto-answer-timing` beats `AH_AUTO_ANSWER_TIMING`, which beats
    /// repo-user, repo, user and system `[manager] auto-answer-timing`;
    /// nothing set resolves to elapsed; an invalid value in any layer is an
    /// error naming the layer, even when a higher layer overrides it.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Inbox-Prioritization.md#deadline-anchored-timing
    #[test]
    #[serial_test::serial(env)]
    fn test_auto_answer_timing_resolution_precedence() {
        use AutoAnswerTiming::{CacheDeadline, Earliest, Elapsed};
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();

        // Nothing set anywhere: the default, applied after the merge.
        assert_eq!(resolve(dir, [None; 4], None, None).unwrap(), Elapsed);

        // Each file scope alone is honored...
        for (index, files) in [
            [Some("earliest"), None, None, None],
            [None, Some("earliest"), None, None],
            [None, None, Some("earliest"), None],
            [None, None, None, Some("earliest")],
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(
                resolve(dir, files, None, None).unwrap(),
                Earliest,
                "scope {index}"
            );
        }
        // ...and each beats every scope below it.
        let stacked = [
            Some("earliest"),
            Some("cache-deadline"),
            Some("earliest"),
            Some("cache-deadline"),
        ];
        let repo_over = [
            Some("earliest"),
            Some("cache-deadline"),
            Some("earliest"),
            None,
        ];
        let user_over = [Some("earliest"), Some("cache-deadline"), None, None];
        assert_eq!(
            resolve(dir, stacked, None, None).unwrap(),
            CacheDeadline,
            "repo-user wins"
        );
        assert_eq!(
            resolve(dir, repo_over, None, None).unwrap(),
            Earliest,
            "repo beats user and system"
        );
        assert_eq!(
            resolve(dir, user_over, None, None).unwrap(),
            CacheDeadline,
            "user beats system"
        );

        // The environment beats every file layer; the flag beats the
        // environment.
        assert_eq!(
            resolve(dir, stacked, Some("elapsed"), None).unwrap(),
            Elapsed
        );
        assert_eq!(
            resolve(dir, stacked, Some("elapsed"), Some(Earliest)).unwrap(),
            Earliest
        );

        // An invalid value in any layer is an error naming the layer, by its
        // exact phrase up to the parser's own reason, also under a higher
        // layer or the flag.
        type Case<'a> = ([Option<&'a str>; 4], Option<&'a str>, &'a str);
        let cases: [Case; 6] = [
            (
                [Some("deadline"), Some("earliest"), None, None],
                None,
                "invalid [manager] auto-answer-timing in the system configuration layer: ",
            ),
            (
                [None, Some("deadline"), None, None],
                None,
                "invalid [manager] auto-answer-timing in the user configuration layer: ",
            ),
            (
                [None, None, Some("deadline"), None],
                None,
                "invalid [manager] auto-answer-timing in the repo configuration layer: ",
            ),
            (
                [None, None, None, Some("deadline")],
                Some("elapsed"),
                "invalid [manager] auto-answer-timing in the repo-user configuration layer: ",
            ),
            (
                [None; 4],
                Some("deadline"),
                "invalid auto-answer timing in the AH_AUTO_ANSWER_TIMING environment variable: ",
            ),
            (
                [None; 4],
                Some("deadline"),
                "invalid auto-answer timing in the AH_AUTO_ANSWER_TIMING environment variable: ",
            ),
        ];
        for (index, (files, env, prefix)) in cases.into_iter().enumerate() {
            // The last case is also given the flag: it must not hide the
            // invalid layer.
            let flag = (index == cases.len() - 1).then_some(Earliest);
            let error = resolve(dir, files, env, flag).expect_err("invalid value").to_string();
            assert!(
                error.starts_with(prefix),
                "expected {prefix:?}…, got {error:?}"
            );
            assert!(error.contains("\"deadline\""), "names the value: {error}");
        }
    }

    /// The `--config` file sits above the environment, as for every other
    /// key; a file that writes the environment's bare top-level spelling is
    /// not taken for the environment.
    ///
    /// @tag inbox-prioritization
    /// @spec specs/Configuration.md
    #[test]
    #[serial_test::serial(env)]
    fn test_auto_answer_timing_ranks_layers_by_scope() {
        use AutoAnswerTiming::{CacheDeadline, Earliest};
        let dir = tempfile::tempdir().expect("tempdir");
        let dir = dir.path();
        let none = [None; 4].map(body);

        assert_eq!(
            resolve_with(
                dir,
                none.clone(),
                Some("earliest"),
                Some("cache-deadline"),
                None
            )
            .unwrap(),
            Earliest,
            "the --config file beats the environment"
        );

        // The system file writes the environment's spelling at the top
        // level; the user file's `[manager]` value still wins over it.
        let mut files = none;
        files[0] = "auto-answer-timing = \"earliest\"\n".to_string();
        files[1] = body(Some("cache-deadline"));
        assert_eq!(
            resolve_with(dir, files, None, None, None).unwrap(),
            CacheDeadline,
            "a top-level key in a file does not pose as the environment"
        );
    }
}
