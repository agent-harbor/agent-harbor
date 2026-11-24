// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[repository-fetcher]` section of the user's own configuration, as the
//! per-user daemon and `ah server start` run it
//! (`specs/Configuration.md` § "`[repository-fetcher]` Section";
//! `specs/Repository-State-Fetcher.md` § "Configuration"; RSF-M1 stage 4).
//!
//! The section is read from the system, managed and user files only
//! ([`ah_config_types::repository_fetcher::resolve_repository_fetcher`]);
//! a value any other layer set (a repository's `.agents/config.toml`, a
//! workspace file, a database layer, the environment) is ignored with a
//! warning naming its scope, and `ah config --explain-security` reports a
//! repository's as ignored (every key is `TrustedScopesOnly`). The keys reach
//! the fetcher through the same function the REST server's TOML file uses
//! ([`ah_rest_server::repository_fetcher::apply_repository_fetcher_settings`]),
//! over the built-in defaults of the process: the daemon's
//! ([`FetcherConfig::daemon`]) for a device daemon, a server's
//! ([`FetcherConfig::server`]) for `ah server start`.
//!
//! The configuration is the host's ([`crate::config::load_host_config`]: no
//! workspace or repository is detected from the working directory), as for
//! the daemon's other machine-wide settings. Loading it in a workspace would
//! not change which layers are read, but it would read (and, for an enrolled
//! workspace, ask its server for) layers whose pins `config-core` applies
//! before this reader sees them: a pin in a workspace or database layer below
//! the user's file would mask the user's own `exclude`.
//!
//! A malformed or out-of-range value does not stop the daemon, which serves
//! much more than the fetcher, but it does stop the fetcher: running it on
//! defaults the user overrode could fetch what they excluded, or at an
//! interval they turned down. A system, managed or user file that does not
//! load at all is the same case (`config-core` drops the whole layer, the
//! user's `exclude` with it), so it stops the fetcher too. The error is
//! logged with the key or the file, and `ah workspace repos` shows the model
//! as not being refreshed.

use std::collections::BTreeSet;

use ah_config_types::repository_fetcher::{
    DAEMON_SCOPE_TAGS, RepositoryFetcherLayer, ResolvedRepositoryFetcher,
    resolve_repository_fetcher,
};
use ah_repository_fetcher::FetcherConfig;
use anyhow::Context;

use crate::config::ConfigResult;

/// The section's layers of `config` (lowest precedence first) resolved as
/// the daemon reads them. A layer the daemon reads that failed to load is an
/// error (module documentation).
pub fn resolve(config: &ConfigResult) -> anyhow::Result<ResolvedRepositoryFetcher> {
    if let Some(error) = config
        .layer_errors
        .iter()
        .find(|error| DAEMON_SCOPE_TAGS.contains(&error.scope.policy_tag()))
    {
        // `LayerLoadError`'s `Display` names the file and the fault's key or
        // position, never a value from it.
        anyhow::bail!("{error}");
    }
    let layers = config
        .effective
        .layers()
        .iter()
        .filter_map(|view| {
            RepositoryFetcherLayer::from_layer_document(view.scope.clone(), &view.document)
                .transpose()
        })
        .collect::<Result<Vec<_>, _>>()
        .context("reading the [repository-fetcher] configuration")?;
    resolve_repository_fetcher(&layers).map_err(|error| anyhow::anyhow!("{error}"))
}

/// `base` with the section of `config` laid over it (module documentation).
/// An ignored value is logged; a refused one turns the fetcher off.
pub fn fetcher_config(config: &ConfigResult, base: FetcherConfig) -> FetcherConfig {
    let resolved = match resolve(config) {
        Ok(resolved) => resolved,
        Err(error) => return refused(base, &error),
    };
    log_ignored(&resolved);
    match ah_rest_server::repository_fetcher::apply_repository_fetcher_settings(
        base.clone(),
        &resolved.settings,
    ) {
        Ok(config) => config,
        Err(error) => refused(base, &anyhow::anyhow!("{error}")),
    }
}

/// [`fetcher_config`] of the host configuration loaded now
/// ([`crate::config::load_host_config`]). A configuration that does not load
/// turns the fetcher off, as a refused value does.
pub fn configured_fetcher_config(base: FetcherConfig) -> FetcherConfig {
    match crate::config::load_host_config() {
        Ok(config) => fetcher_config(&config, base),
        Err(error) => refused(base, &error),
    }
}

/// Whether the daemon's fetcher runs under the host configuration as it is
/// now (the one [`configured_fetcher_config`] reads): `enabled`, and no value
/// refused. `ah workspace repos` marks the model as not being refreshed
/// otherwise.
pub fn refreshing() -> bool {
    match crate::config::load_host_config() {
        Ok(config) => match resolve(&config) {
            Ok(resolved) => resolved.settings.enabled.unwrap_or(true),
            Err(_) => false,
        },
        Err(_) => false,
    }
}

fn refused(base: FetcherConfig, error: &anyhow::Error) -> FetcherConfig {
    tracing::error!(
        error = %format!("{error:#}"),
        "repository fetcher: the [repository-fetcher] configuration is refused; background \
         fetching is off until it is corrected"
    );
    FetcherConfig {
        enabled: false,
        ..base
    }
}

fn log_ignored(resolved: &ResolvedRepositoryFetcher) {
    let scopes: BTreeSet<&str> =
        resolved.ignored.iter().map(|ignored| ignored.scope.as_str()).collect();
    for scope in scopes {
        let keys: Vec<&str> = resolved
            .ignored
            .iter()
            .filter(|ignored| ignored.scope == scope)
            .map(|ignored| ignored.key)
            .collect();
        tracing::warn!(
            scope,
            keys = ?keys,
            "repository fetcher: ignoring [repository-fetcher] values from a layer the daemon \
             does not take them from (only the system, managed and user configuration files)"
        );
    }
}

#[cfg(test)]
mod tests {
    //! The daemon's reading of the user's own file
    //! ([`configured_fetcher_config`], [`refreshing`]) over the real
    //! `config-core` loader. No stand-ins: each test points the per-user
    //! locations at a private directory ([`crate::test_env::TestUserProfile`],
    //! so the user file is `$AH_HOME/config.toml`) and writes a real file
    //! there.

    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::test_env::{EnvSnapshot, TestUserProfile};

    /// Write `text` as the user's configuration file of the test profile.
    fn write_user_config(text: &str) -> PathBuf {
        let home = std::env::var_os("AH_HOME").expect("the test profile sets AH_HOME");
        let path = PathBuf::from(home).join("config.toml");
        std::fs::write(&path, text).expect("write the user configuration");
        path
    }

    /// The section of the user's file reaches the daemon's fetcher over the
    /// daemon's defaults: the keys it sets replace them, the rest stand.
    #[test]
    #[serial_test::serial(env)]
    fn the_users_file_reaches_the_daemons_fetcher() {
        let _env = EnvSnapshot::take();
        let _profile = TestUserProfile::enter();
        write_user_config(
            "[repository-fetcher]\ninterval = \"7m\"\nexclude = [\"github.com/excluded/*\"]\n",
        );
        let defaults = FetcherConfig::daemon();
        let config = configured_fetcher_config(defaults.clone());
        assert!(config.enabled);
        assert_eq!(config.interval, Duration::from_secs(7 * 60));
        assert_eq!(config.exclude, vec!["github.com/excluded/*".to_string()]);
        assert_eq!(config.dormant_interval, defaults.dormant_interval);
        assert_eq!(config.filter, defaults.filter);
        assert!(refreshing());

        write_user_config("[repository-fetcher]\nenabled = false\n");
        assert!(!configured_fetcher_config(FetcherConfig::daemon()).enabled);
        assert!(!refreshing());
    }

    /// A value the reader refuses (an `exclude` glob that does not compile,
    /// which the schema cannot see) turns the fetcher off instead of running
    /// it on defaults, which would fetch what the user meant to exclude.
    #[test]
    #[serial_test::serial(env)]
    fn a_refused_value_turns_the_daemons_fetcher_off() {
        let _env = EnvSnapshot::take();
        let _profile = TestUserProfile::enter();
        write_user_config("[repository-fetcher]\nenabled = true\nexclude = [\"a[b\"]\n");
        let config = configured_fetcher_config(FetcherConfig::daemon());
        assert!(!config.enabled, "a refused exclude must stop the fetcher");
        assert!(config.exclude.is_empty(), "{:?}", config.exclude);
    }

    /// A user file the loader drops whole (a duration written as a number)
    /// takes the user's `exclude` with it, so the fetcher is off rather than
    /// running on the defaults.
    #[test]
    #[serial_test::serial(env)]
    fn a_user_file_that_does_not_load_turns_the_daemons_fetcher_off() {
        let _env = EnvSnapshot::take();
        let _profile = TestUserProfile::enter();
        write_user_config("[repository-fetcher]\nexclude = [\"**\"]\ninterval = 300\n");
        assert!(!configured_fetcher_config(FetcherConfig::daemon()).enabled);
        assert!(!refreshing());
    }
}
