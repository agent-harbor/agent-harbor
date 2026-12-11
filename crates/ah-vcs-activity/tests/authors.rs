// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M3: the registry's CLI source (`specs/VCS-Activity-Metrics.md`
//! § "The registry", source 3; `ah vcs-activity authors add|link|unlink`):
//! an author added with a chosen or derived key, features linked, moved and
//! unlinked, and every request the configuration or the self source would
//! override refused, against a real migrated SQLite database. A refused
//! `add` stores nothing, an author the CLI declared can be added to again,
//! and a database no VAM-M3 build migrated reads as no stored rows.
//!
//! # Mocks
//!
//! None: the configured authors are parsed from TOML by the real section
//! type, and the self source is a value (the Git read it comes from is
//! exercised by `tests/registry.rs`).

use ah_config_types::vcs_activity_metrics::{ConfiguredAuthor, VcsActivityMetricsConfig};
use ah_local_db::{AnyPool, Database, PoolConfig};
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

/// `authors::registry` over a database no VAM-M3 build migrated: neither
/// registry table exists, which reads as no stored rows, not as an error, so
/// the configured and self sources still resolve (the function's
/// documentation; `specs/VCS-Activity-Metrics.md` § "The registry").
#[tokio::test(flavor = "multi_thread")]
async fn vam_registry_of_a_database_without_the_registry_tables_has_no_stored_rows() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Opening a migrated database installs the `Any` drivers for the process.
    let _migrated =
        Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open");
    let bare = dir.path().join("unmigrated.sqlite");
    let pool = AnyPool::connect(&format!("sqlite://{}?mode=rwc", bare.display()))
        .await
        .expect("an empty database");
    let registry = authors::registry(&pool, &configured(), &own())
        .await
        .expect("missing tables are no rows");
    let configured_author = registry.author("zahary").expect("the configured author");
    assert_eq!(configured_author.source, Source::Config);
    assert_eq!(
        registry
            .owner(FeatureKind::Email, "zahary@work.example")
            .map(|feature| feature.author.as_str()),
        Some("zahary")
    );
    assert_eq!(
        registry
            .owner(FeatureKind::Email, "me@home.example")
            .map(|feature| (feature.author.as_str(), feature.source)),
        Some(("self", Source::SelfIdentity))
    );
}

/// `add` refuses only a key a higher source declares: adding an author the
/// CLI already declared again updates it and links the new features
/// (`ah vcs-activity authors add`, module documentation of `authors`).
#[tokio::test(flavor = "multi_thread")]
async fn vam_cli_source_adds_an_author_it_declared_before_again() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open");
    let pool = db.pool();
    let (configured, own) = (configured(), own());
    authors::add(
        pool,
        &configured,
        &own,
        Some("bob"),
        None,
        &[email("bob@a.example")],
        10,
    )
    .await
    .expect("add bob");
    let (key, outcomes) = authors::add(
        pool,
        &configured,
        &own,
        Some("bob"),
        Some("Bob"),
        &[email("bob@b.example")],
        20,
    )
    .await
    .expect("a CLI author is the CLI's to add to");
    assert_eq!(key, "bob");
    assert_eq!(
        outcomes,
        vec![LinkOutcome::Linked {
            kind: FeatureKind::Email,
            value: "bob@b.example".into()
        }]
    );
    let registry = authors::registry(pool, &configured, &own).await.expect("registry");
    let bob = registry.author("bob").expect("bob");
    assert_eq!(
        (bob.display_name.as_deref(), bob.source),
        (Some("Bob"), Source::Cli)
    );
    for address in ["bob@a.example", "bob@b.example"] {
        assert_eq!(
            registry
                .owner(FeatureKind::Email, address)
                .map(|feature| feature.author.as_str()),
            Some("bob"),
            "{address}"
        );
    }
}

/// An `add` whose feature a higher source assigns to another author is
/// refused before anything is stored: the new author key is not declared
/// either (`ah vcs-activity authors add`, module documentation of
/// `authors`: the CLI never stores what a higher source would override).
#[tokio::test(flavor = "multi_thread")]
async fn vam_cli_source_add_refused_for_a_higher_sources_feature_stores_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
        .await
        .expect("open");
    let pool = db.pool();
    let (configured, own) = (configured(), own());
    for feature in [email("Zahary@Work.Example"), email("me@home.example")] {
        let refused = authors::add(
            pool,
            &configured,
            &own,
            Some("carol"),
            None,
            std::slice::from_ref(&feature),
            10,
        )
        .await
        .expect_err("a higher source's feature");
        assert!(
            format!("{refused:#}").contains("belongs to author"),
            "{refused:#}"
        );
    }
    let registry = authors::registry(pool, &configured, &own).await.expect("registry");
    assert!(registry.author("carol").is_none(), "{registry:#?}");
}
