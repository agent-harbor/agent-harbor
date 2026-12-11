// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Published revisions in the database (`db.rs`), on the in-memory SQLite
//! database of the CLI's local mode.

use ah_execution_profiles::contract::{LaunchSettings, resolve_contract};
use ah_execution_profiles::db::{StoredRevisions, publish, team_key};
use ah_execution_profiles::normalize_revision;
use ah_local_db::{Database, ORG_LEVEL_TEAM_KEY};
use serde_json::json;

use crate::support::{layer_origin, profile};

/// A team's published revisions are its own: a revision one team published is
/// stored under that team, read back by it, and found neither at the
/// organization level nor by another team.
///
/// Kills `db.rs` `team_key -> &str` → `""`.
#[tokio::test]
async fn test_db_a_published_revision_belongs_to_its_team() {
    assert_eq!(team_key(None), ORG_LEVEL_TEAM_KEY);
    assert_eq!(team_key(Some("team-a")), "team-a");

    let database = Database::open_in_memory().await.expect("sqlite");
    let org = "00000000-0000-4000-8000-0000000000a1";
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile(vec![(
            layer_origin("db-team", "configured"),
            json!({ "capabilities": ["issues.read"] }),
        )])),
        ..LaunchSettings::default()
    });
    let normalized = normalize_revision(&contract, None, None).expect("normalizes");
    let (stored, created) = publish(
        &database,
        org,
        Some("team-a"),
        "triage",
        &normalized,
        "alice",
    )
    .await
    .expect("publish");
    assert!(created);
    assert_eq!(stored.team_key, "team-a");

    let team = StoredRevisions::new(&database, org, Some("team-a"));
    assert_eq!(
        team.get(&normalized.revision).await.expect("read"),
        Some(stored)
    );
    for (reader, label) in [
        (
            StoredRevisions::new(&database, org, None),
            "the organization level",
        ),
        (
            StoredRevisions::new(&database, org, Some("team-b")),
            "another team",
        ),
    ] {
        assert_eq!(
            reader.get(&normalized.revision).await.expect("read"),
            None,
            "{label} does not see team-a's revision"
        );
    }
}
