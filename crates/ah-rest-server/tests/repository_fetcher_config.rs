// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 4: the REST server's `[repository-fetcher]` section
//! (`specs/Configuration.md` § "`[repository-fetcher]` Section";
//! `specs/Repository-State-Fetcher.md` § "Configuration" and § "Reprobuild
//! clone-cache mode", rule 9).
//!
//! The server reads the section from its own TOML file, with unknown keys
//! refused, and refuses to start when an entry is malformed or out of range;
//! a multi-tenant server refuses `mirror-location = "reprobuild-clones"`.
//! With no section it runs a server's defaults
//! (`FetcherConfig::server`), not the daemon's.
//!
//! # Stand-ins
//!
//! None. Real TOML files in a temporary directory, loaded by the server's own
//! `ServerConfig::load_toml_file`.

use std::path::PathBuf;
use std::time::Duration;

use ah_repository_fetcher::{FetcherConfig, MirrorFilter, MirrorLocationChoice};
use ah_rest_server::DeploymentMode;
use ah_rest_server::config::{ConfigError, ServerConfig};
use ah_rest_server::repository_fetcher::check_repository_fetcher_deployment;

/// Load `text` as the server's TOML file, as `ah-rest-server --config` does.
fn load(text: &str) -> Result<ServerConfig, ConfigError> {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("server.toml");
    std::fs::write(&path, text).expect("write the configuration");
    ServerConfig::default().load_toml_file(&path.to_string_lossy())
}

#[test]
fn a_server_without_the_section_runs_a_servers_defaults() {
    let config = load("[server]\ncors = true\n").expect("loads");
    assert_eq!(config.repository_fetcher, FetcherConfig::server());
    assert_eq!(config.repository_fetcher.interval, Duration::from_secs(60));
    assert_eq!(config.repository_fetcher.filter, MirrorFilter::None);
    assert_eq!(
        config.repository_fetcher.dormant_interval,
        Duration::from_secs(3600)
    );
    assert!(config.repository_fetcher.enabled);
}

#[test]
fn every_key_of_the_section_reaches_the_fetcher() {
    let config = load(
        r#"
[repository-fetcher]
enabled = false
interval = "2m"
dormant-interval = "3h"
active-window = "14d"
max-concurrent = 8
max-per-host = 3
probe-timeout = "30s"
fetch-timeout = "20m"
max-backoff = "2h"
filter = "blob:none"
exclude = ["github.com/some-org/*", "~/scratch/**"]
mirror-retention = "60d"
mirror-location = "reprobuild-clones"
reprobuild-clones-root = "/srv/reprobuild/clones"
"#,
    )
    .expect("loads");
    let fetcher = &config.repository_fetcher;
    assert!(!fetcher.enabled);
    assert_eq!(fetcher.interval, Duration::from_secs(120));
    assert_eq!(fetcher.dormant_interval, Duration::from_secs(3 * 3600));
    assert_eq!(fetcher.active_window, Duration::from_secs(14 * 86_400));
    assert_eq!(fetcher.max_concurrent, 8);
    assert_eq!(fetcher.max_per_host, 3);
    assert_eq!(fetcher.probe_timeout, Duration::from_secs(30));
    assert_eq!(fetcher.fetch_timeout, Duration::from_secs(1200));
    assert_eq!(fetcher.max_backoff, Duration::from_secs(7200));
    assert_eq!(fetcher.filter, MirrorFilter::BlobNone);
    assert_eq!(
        fetcher.exclude,
        vec![
            "github.com/some-org/*".to_string(),
            "~/scratch/**".to_string()
        ]
    );
    assert_eq!(fetcher.mirror_retention, Duration::from_secs(60 * 86_400));
    assert_eq!(
        fetcher.mirror_location,
        MirrorLocationChoice::ReprobuildClones {
            root: Some(PathBuf::from("/srv/reprobuild/clones"))
        }
    );
    // The scheduler's own cadences are not configuration keys.
    let server = FetcherConfig::server();
    assert_eq!(fetcher.pass_interval, server.pass_interval);
    assert_eq!(fetcher.nudge_spacing, server.nudge_spacing);
}

#[test]
fn a_key_the_section_does_not_set_keeps_the_servers_default() {
    let config = load("[repository-fetcher]\nmax-per-host = 1\n").expect("loads");
    assert_eq!(
        config.repository_fetcher,
        FetcherConfig {
            max_per_host: 1,
            ..FetcherConfig::server()
        }
    );
    let config =
        load("[repository-fetcher]\nmirror-location = \"reprobuild-clones\"\n").expect("loads");
    assert_eq!(
        config.repository_fetcher.mirror_location,
        MirrorLocationChoice::ReprobuildClones { root: None },
        "an unset root is resolved as Reprobuild resolves it, when the fetcher starts"
    );
}

#[test]
fn a_malformed_or_out_of_range_entry_refuses_the_file_naming_its_key() {
    for (text, key) in [
        ("interval = \"0\"", "repository-fetcher.interval"),
        ("interval = \"soon\"", "repository-fetcher.interval"),
        (
            "dormant-interval = \"1.5h\"",
            "repository-fetcher.dormant-interval",
        ),
        ("max-concurrent = 0", "repository-fetcher.max-concurrent"),
        ("max-per-host = 0", "repository-fetcher.max-per-host"),
        ("fetch-timeout = \"0m\"", "repository-fetcher.fetch-timeout"),
        (
            "mirror-retention = \"0d\"",
            "repository-fetcher.mirror-retention",
        ),
        (
            "exclude = [\"github.com/[unclosed\"]",
            "repository-fetcher.exclude",
        ),
        ("exclude = [\"\"]", "repository-fetcher.exclude"),
        (
            "reprobuild-clones-root = \"relative/clones\"",
            "repository-fetcher.reprobuild-clones-root",
        ),
    ] {
        match load(&format!("[repository-fetcher]\n{text}\n")) {
            Err(ConfigError::InvalidValue { key: refused, .. }) => {
                assert_eq!(refused, key, "{text}");
            }
            other => panic!("{text}: expected an invalid {key}, got {other:?}"),
        }
    }
}

#[test]
fn unknown_keys_and_values_do_not_parse() {
    for text in [
        "intervall = \"5m\"",
        "filter = \"tree:0\"",
        "mirror-location = \"elsewhere\"",
        "max-concurrent = -2",
        "interval = 300",
    ] {
        assert!(
            matches!(
                load(&format!("[repository-fetcher]\n{text}\n")),
                Err(ConfigError::ParseError { .. })
            ),
            "{text} must be refused"
        );
    }
}

#[test]
fn a_multi_tenant_server_refuses_to_start_with_reprobuild_clones() {
    let refused = load(
        "[server]\ndeployment_mode = \"multi-tenant\"\n\n\
         [repository-fetcher]\nmirror-location = \"reprobuild-clones\"\n",
    );
    match refused {
        Err(ConfigError::Invalid { message, .. }) => {
            assert!(message.contains("reprobuild-clones"), "{message}");
            assert!(message.contains("multi-tenant"), "{message}");
        }
        other => panic!("expected a refusal, got {other:?}"),
    }
    // The same server with daemon-owned mirrors starts, and a single-user
    // server may use the pools.
    load(
        "[server]\ndeployment_mode = \"multi-tenant\"\n\n\
         [repository-fetcher]\nmirror-location = \"daemon\"\n",
    )
    .expect("daemon-owned mirrors are allowed");
    load(
        "[server]\ndeployment_mode = \"single-user\"\n\n\
         [repository-fetcher]\nmirror-location = \"reprobuild-clones\"\n",
    )
    .expect("a single-user server may use the user's pools");
}

#[test]
fn the_boot_check_refuses_reprobuild_clones_on_a_multi_tenant_server() {
    // The boot check covers a configuration that reached the server other
    // than through its TOML file (`ah server start`'s own configuration).
    let pools = FetcherConfig {
        mirror_location: MirrorLocationChoice::ReprobuildClones { root: None },
        ..FetcherConfig::server()
    };
    assert!(check_repository_fetcher_deployment(&pools, DeploymentMode::MultiTenant).is_err());
    assert!(check_repository_fetcher_deployment(&pools, DeploymentMode::SingleUser).is_ok());
    assert!(
        check_repository_fetcher_deployment(&FetcherConfig::server(), DeploymentMode::MultiTenant)
            .is_ok()
    );
}

/// The boot check is wired into the server's own boot path, not only into
/// `load_toml_file`: a multi-tenant configuration with
/// `mirror-location = "reprobuild-clones"` that never went through the TOML
/// file (as `ah server start` builds one) is refused by `Server::with_state`,
/// and the same configuration with daemon-owned mirrors boots. The
/// dependencies are the server's real read-only ones over an in-memory
/// SQLite database, as `tests/user_preferences.rs` builds them.
#[tokio::test]
async fn a_multi_tenant_server_with_reprobuild_clones_does_not_boot() {
    use ah_rest_server::Server;
    use ah_rest_server::config::AcpConfig;
    use ah_rest_server::dependencies::DefaultServerDependencies;

    let recordings = tempfile::tempdir().expect("recordings directory");
    let config = |mirror_location| ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        recordings_dir: Some(recordings.path().to_path_buf()),
        jwt_secret: Some(format!("rsf-boot-secret-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::MultiTenant,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp address"),
            ..AcpConfig::default()
        },
        repository_fetcher: FetcherConfig {
            mirror_location,
            ..FetcherConfig::server()
        },
        ..ServerConfig::default()
    };
    let boot = |config: ServerConfig| async move {
        let dependencies = DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("server dependencies");
        let (state, _aborts) = dependencies.into_state_with_abort_handles();
        Server::with_state(config, state).await.map(drop)
    };

    let refused = boot(config(MirrorLocationChoice::ReprobuildClones {
        root: None,
    }))
    .await
    .expect_err("a multi-tenant server must not boot with reprobuild-clones");
    let message = refused.to_string();
    assert!(message.contains("reprobuild-clones"), "{message}");
    assert!(message.contains("multi-tenant"), "{message}");

    boot(config(MirrorLocationChoice::Daemon))
        .await
        .expect("a multi-tenant server with daemon-owned mirrors boots");
}
