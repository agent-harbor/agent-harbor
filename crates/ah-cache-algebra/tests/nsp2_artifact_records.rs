// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP2: artifact records are immutable (`specs/Named-Starting-Points.md`
//! § "Cache algebra" → "Artifact records").
//!
//! No mocks: the records are of artifacts the composable reference backend
//! really produced and combined over a workspace on the real filesystem, and
//! the record store is a real directory.

mod common;

use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::protocol::{CombineParams, Member};
use ah_cache_algebra::records::{ArtifactRecord, RecordError, RecordStore, Registration};
use ah_cache_algebra::reference::{StoreBackend, SyntheticBuilder};
use common::{Workspace, revision};
use std::sync::{Arc, Barrier};

/// Registering an artifact whose identity exists with different content or
/// parents is refused and the original record is unchanged; registering
/// identical content again succeeds idempotently.
/// @tag nsp2
/// @tag cache-algebra
#[test]
fn test_artifact_record_immutability() {
    let dir = tempfile::tempdir().expect("dir");
    let workspace = Workspace::new(dir.path(), 3);
    let backend = StoreBackend::composable(dir.path().join("store"), Box::new(SyntheticBuilder))
        .expect("backend");
    let description = backend.describe().expect("describe");
    let at = |_: &str| revision(42);
    let config = serde_json::json!({ "profile": "debug" });
    let a = backend.produce(workspace.params(&["r0"], &at, config.clone())).expect("r0");
    let b = backend.produce(workspace.params(&["r1"], &at, config.clone())).expect("r1");
    let c = backend.produce(workspace.params(&["r2"], &at, config.clone())).expect("r2");
    let ab = backend
        .combine(CombineParams {
            artifacts: vec![a.identity.clone(), b.identity.clone()],
        })
        .expect("combine");
    assert_eq!(ab.parents.len(), 2, "a combined artifact has its parents");

    let store = RecordStore::open(dir.path().join("records")).expect("records");
    let record = ArtifactRecord::new("web", &description, &ab);
    // The record holds what the spec lists.
    assert_eq!(record.identity, ab.identity);
    assert_eq!(record.backend.name, description.name);
    assert_eq!(record.members.keys().collect::<Vec<_>>(), vec!["r0", "r1"]);
    assert_eq!(record.members["r0"].revision, revision(42));
    assert_eq!(record.content_digest, ab.content_digest);
    let mut parents = vec![a.identity.clone(), b.identity.clone()];
    parents.sort();
    assert_eq!(record.parents, parents);
    assert_eq!(
        record.starting_points.iter().collect::<Vec<_>>(),
        vec!["web"]
    );

    assert_eq!(
        store.register(&record).expect("first"),
        Registration::Registered
    );
    let path = store.path_of(&record.identity);
    let original = std::fs::read(&path).expect("stored record");
    assert_eq!(
        store.get(&record.identity).expect("get"),
        Some(record.clone())
    );

    // Identical content again: idempotent, byte-for-byte.
    assert_eq!(
        store.register(&record).expect("again"),
        Registration::Unchanged
    );
    assert_eq!(std::fs::read(&path).expect("record"), original);

    // Each immutable field changed alone is refused, naming the field, and
    // leaves the stored record byte-identical.
    let other_member = Member {
        revision: revision(43),
        path: "repos/r1".into(),
    };
    let cases: Vec<(&str, ArtifactRecord)> = vec![
        ("content_digest", {
            let mut changed = record.clone();
            changed.content_digest = c.content_digest.clone();
            changed
        }),
        ("parents", {
            let mut changed = record.clone();
            changed.parents = vec![a.identity.clone(), c.identity.clone()];
            changed
        }),
        ("members", {
            let mut changed = record.clone();
            changed.members.insert("r1".into(), other_member);
            changed
        }),
        ("backend", {
            let mut changed = record.clone();
            changed.backend.version = "999.0.0".into();
            changed
        }),
    ];
    for (field, changed) in &cases {
        // Vacuity guard: the case differs from the stored record in exactly
        // its field.
        assert_eq!(record.immutable_differences(changed), vec![*field]);
        match store.register(changed) {
            Err(RecordError::Conflict { identity, fields }) => {
                assert_eq!(identity, record.identity);
                assert_eq!(fields, vec![*field], "the refusal names the field");
            }
            other => panic!("registering another {field} was answered {other:?}"),
        }
        assert_eq!(
            std::fs::read(&path).expect("record"),
            original,
            "a refused {field} change altered the stored record"
        );
    }
    // A conflicting change with a new starting-point name is refused too,
    // and the name is not added.
    let mut sneaky = cases[0].1.clone();
    sneaky.starting_points.insert("api".into());
    assert!(matches!(
        store.register(&sneaky),
        Err(RecordError::Conflict { .. })
    ));
    assert_eq!(std::fs::read(&path).expect("record"), original);

    // The same artifact used by another starting point adds the name only.
    let api = ArtifactRecord::new("api", &description, &ab);
    assert_eq!(
        store.register(&api).expect("another starting point"),
        Registration::StartingPointsAdded(vec!["api".into()])
    );
    let stored = store.get(&record.identity).expect("get").expect("stored");
    assert_eq!(
        stored.starting_points.iter().collect::<Vec<_>>(),
        vec!["api", "web"]
    );
    assert_eq!(stored.immutable_differences(&record), Vec::<&str>::new());
    assert_eq!(
        store.register(&api).expect("again"),
        Registration::Unchanged
    );

    // A malformed identity is refused before anything is touched.
    let mut bad = record.clone();
    bad.identity = "../escape".into();
    assert!(matches!(
        store.register(&bad),
        Err(RecordError::InvalidIdentity(_))
    ));

    // Concurrent first registrations of one identity with different contents:
    // exactly one wins, every other is refused, and the winner's record
    // stands.
    let fresh = backend
        .produce(workspace.params(&["r2"], &|_| revision(99), config))
        .expect("r2'");
    let contenders: Vec<ArtifactRecord> = (0..8)
        .map(|i| {
            let mut contender = ArtifactRecord::new("race", &description, &fresh);
            contender.content_digest = format!("sha256:{:064x}", i);
            contender
        })
        .collect();
    let barrier = Arc::new(Barrier::new(contenders.len()));
    let outcomes: Vec<(String, bool)> = std::thread::scope(|scope| {
        let handles: Vec<_> = contenders
            .iter()
            .map(|contender| {
                let barrier = Arc::clone(&barrier);
                let store = store.clone();
                scope.spawn(move || {
                    barrier.wait();
                    let outcome = store.register(contender);
                    (
                        contender.content_digest.clone(),
                        matches!(outcome, Ok(Registration::Registered)),
                    )
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("thread")).collect()
    });
    let winners: Vec<&String> = outcomes.iter().filter(|(_, won)| *won).map(|(d, _)| d).collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one registration wins: {outcomes:?}"
    );
    let stored = store.get(&fresh.identity).expect("get").expect("stored");
    assert_eq!(&stored.content_digest, winners[0]);
}
