// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: generated, vendored and lock files are classified, not dropped
//! (`specs/VCS-Activity-Metrics.md` § "Generated, vendored and lock
//! files"): `linguist-generated` and `linguist-vendored` are read from the
//! commit's own tree (`git check-attr --source`, through the mirror reader,
//! whose blob-less mirror reads the `.gitattributes` blob lazily), and the
//! path rules apply before the extension map. Fixtures: `common`.

mod common;

use common::{ALICE, DAY, World, lines_of, repo, unix_now};

#[tokio::test(flavor = "multi_thread")]
async fn vam_generated_vendored_and_lock_files_are_classified() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "classes", now - 60 * DAY);
    forge.commit(
        &ALICE,
        now - 20 * DAY,
        "classes",
        &[
            (
                ".gitattributes",
                Some(b"gen/*.rs linguist-generated\nextern/** linguist-vendored=true\n"),
            ),
            ("gen/schema.rs", Some(b"g1\ng2\n")),
            ("extern/lib.c", Some(b"x\n")),
            ("vendor/dep/dep.go", Some(b"v1\nv2\nv3\n")),
            ("Cargo.lock", Some(b"l1\nl2\nl3\nl4\n")),
            ("web/app.min.js", Some(b"m\n")),
            ("src/main.rs", Some(b"r\n")),
        ],
    );
    // The attribute is read at each commit: once `.gitattributes` no longer
    // names gen/, its files are Rust again.
    forge.commit(
        &ALICE,
        now - 2 * DAY,
        "unmark gen",
        &[
            (
                ".gitattributes",
                Some(b"extern/** linguist-vendored=true\n"),
            ),
            ("gen/schema.rs", Some(b"g1\ng2\ng3\n")),
        ],
    );
    forge.push("main");
    world.track(&forge).await;
    let report = world.engine(|_| {}).pass(now).await.expect("pass");
    let r = repo(&forge);
    let alice = "alice@example.com";
    let added = |file_type: &str| (file_type.to_string(), "added".to_string());
    let thirty = lines_of(&report, &r, alice, "30d");
    assert_eq!(thirty.get(&added("generated")), Some(&3), "{report:#?}");
    assert_eq!(thirty.get(&added("vendored")), Some(&4));
    assert_eq!(thirty.get(&added("lockfile")), Some(&4));
    // `.gitattributes`: 2 lines added, then 1 removed; it has no extension
    // the map knows.
    assert_eq!(thirty.get(&added("other")), Some(&2));
    assert_eq!(thirty.get(&added("rust")), Some(&(1 + 1)));
    let seven = lines_of(&report, &r, alice, "7d");
    assert_eq!(seven.get(&added("rust")), Some(&1), "{report:#?}");
    assert_eq!(seven.get(&added("generated")), Some(&0));
    assert_eq!(report.pending.get("blob_unavailable"), Some(&0));
}
