// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M3: the registry's CLI source (`specs/VCS-Activity-Metrics.md`
//! § "The registry", source 3; `ah vcs-activity authors add|link|unlink`):
//! an author added with a chosen or derived key, features linked, moved and
//! unlinked, and every request the configuration or the self source would
//! override refused, against a real migrated SQLite database.
//!
//! # Mocks
//!
//! None: the configured authors are parsed from TOML by the real section
//! type, and the self source is a value (the Git read it comes from is
//! exercised by `tests/registry.rs`).

use ah_config_types::vcs_activity_metrics::{ConfiguredAuthor, VcsActivityMetricsConfig};
use ah_local_db::{Database, PoolConfig};
use ah_vcs_activity::authors::{self, FeatureArg, LinkOutcome};
use ah_vcs_activity::{FeatureKind, SelfIdentity, Source};

fn configured() -> Vec<ConfiguredAuthor> {
    let section: VcsActivityMetricsConfig = toml::from_str(
        "[authors.zahary]\nemails = [\"zahary@work.example\"]\n\
         openpgp-keys = [\"98495F57B1A58A5CEECCCA7379382D0B41C919BA\"]",
    )
    .expect("parses");
    section.validate().expect("valid").authors.expect("authors")
}

fn own() -> SelfIdentity {
    SelfIdentity {
        email: Some("me@home.example".into()),
        signing_key: None,
    }
}

fn email(value: &str) -> FeatureArg {
    FeatureArg {
        kind: FeatureKind::Email,
        value: value.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_cli_source_adds_links_and_unlinks_below_the_higher_sources() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open");
    let pool = db.pool();
    let (configured, own) = (configured(), own());

    // A derived key, with its features normalized.
    let (key, outcomes) = authors::add(
        pool,
        &configured,
        &own,
        None,
        Some("Carol"),
        &[email(" Carol.D+git@Example.com ")],
        10,
    )
    .await
    .expect("add carol");
    assert_eq!(key, "carol.d-git");
    assert_eq!(
        outcomes,
        vec![LinkOutcome::Linked {
            kind: FeatureKind::Email,
            value: "carol.d+git@example.com".into()
        }]
    );
    // A chosen key; a second email moves from carol to bob.
    authors::add(pool, &configured, &own, Some("bob"), None, &[], 20)
        .await
        .expect("add bob");
    let moved = authors::link(
        pool,
        &configured,
        &own,
        "bob",
        &[email("carol.d+git@example.com")],
        30,
    )
    .await
    .expect("move");
    assert_eq!(
        moved,
        vec![LinkOutcome::Moved {
            kind: FeatureKind::Email,
            value: "carol.d+git@example.com".into(),
            from: "carol.d-git".into()
        }]
    );
    // Linking a configured author's own feature to it again stores nothing.
    let already = authors::link(
        pool,
        &configured,
        &own,
        "zahary",
        &[FeatureArg {
            kind: FeatureKind::OpenpgpKey,
            value: "0x79382D0B41C919BA".into(),
        }],
        40,
    )
    .await
    .expect("already");
    assert!(matches!(
        already.as_slice(),
        [LinkOutcome::AlreadyThe {
            source: Source::Config,
            ..
        }]
    ));

    // The higher sources win, so the CLI refuses to fight them.
    for (author, feature) in [
        ("bob", email("Zahary@Work.Example")),
        ("bob", email("me@home.example")),
        (
            "bob",
            FeatureArg {
                kind: FeatureKind::OpenpgpKey,
                value: "79382D0B41C919BA".into(),
            },
        ),
    ] {
        let refused = authors::link(
            pool,
            &configured,
            &own,
            author,
            std::slice::from_ref(&feature),
            50,
        )
        .await
        .expect_err("a higher source's feature");
        assert!(
            format!("{refused:#}").contains("belongs to author"),
            "{refused:#}"
        );
    }
    let refused = authors::add(pool, &configured, &own, Some("zahary"), None, &[], 50)
        .await
        .expect_err("a configured author key");
    assert!(
        format!("{refused:#}").contains("host configuration"),
        "{refused:#}"
    );
    for bad in [
        authors::add(pool, &configured, &own, Some("Bad Key"), None, &[], 50).await,
        authors::add(pool, &configured, &own, None, None, &[], 50).await,
        authors::add(
            pool,
            &configured,
            &own,
            Some("x"),
            None,
            &[FeatureArg {
                kind: FeatureKind::SshKey,
                value: "MD5:00".into(),
            }],
            50,
        )
        .await,
    ] {
        assert!(bad.is_err());
    }
    assert!(
        authors::link(pool, &configured, &own, "nobody", &[email("n@x.io")], 50)
            .await
            .is_err(),
        "an unknown author"
    );

    // Unlink: a stored feature goes; a configured or self one is refused.
    let removed = authors::unlink(pool, &configured, &own, &[email("carol.d+git@example.com")])
        .await
        .expect("unlink");
    assert_eq!(
        removed,
        vec![(
            FeatureKind::Email,
            "carol.d+git@example.com".to_string(),
            "bob".to_string()
        )]
    );
    for feature in [
        email("zahary@work.example"),
        email("me@home.example"),
        email("n@x.io"),
    ] {
        assert!(
            authors::unlink(pool, &configured, &own, &[feature]).await.is_err(),
            "nothing the CLI stored"
        );
    }

    let registry = authors::registry(pool, &configured, &own).await.expect("registry");
    let keys: Vec<(&str, Source)> =
        registry.authors().map(|a| (a.key.as_str(), a.source)).collect();
    assert_eq!(
        keys,
        vec![
            ("bob", Source::Cli),
            ("carol.d-git", Source::Cli),
            ("self", Source::SelfIdentity),
            ("zahary", Source::Config),
        ]
    );
    assert_eq!(
        registry.author("carol.d-git").and_then(|a| a.display_name.as_deref()),
        Some("Carol")
    );
    db.close().await;
}
