// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: generated, vendored and lock files are classified, not dropped
//! (`specs/VCS-Activity-Metrics.md` § "Generated, vendored and lock
//! files"): `linguist-generated` and `linguist-vendored` are read from the
//! commit's own tree (`git check-attr --source`, through the mirror reader,
//! whose blob-less mirror reads the `.gitattributes` blob lazily), and the
//! path rules apply before the extension map. VAM-M6 (Q2) adds `*.snap` and
//! `*.designer.cs` to the name-based `generated` list and the `documentation`
//! class for paths marked `linguist-documentation`, which comes after the
//! three reserved classes. Fixtures: `common`.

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
                Some(
                    b"gen/*.rs linguist-generated\n\
                      extern/** linguist-vendored=true\n\
                      manual/** linguist-documentation\n\
                      manual/example.rs -linguist-documentation\n\
                      manual/notes.txt linguist-documentation=false\n",
                ),
            ),
            ("gen/schema.rs", Some(b"g1\ng2\n")),
            ("extern/lib.c", Some(b"x\n")),
            ("vendor/dep/dep.go", Some(b"v1\nv2\nv3\n")),
            ("Cargo.lock", Some(b"l1\nl2\nl3\nl4\n")),
            ("web/app.min.js", Some(b"m\n")),
            ("src/main.rs", Some(b"r\n")),
            // VAM-M6: the two new name rules (a Jest snapshot; a Windows
            // Forms designer file, matched without regard to case).
            ("web/__snapshots__/app.test.js.snap", Some(b"s1\ns2\n")),
            ("ui/Form1.Designer.cs", Some(b"d1\nd2\nd3\n")),
            // VAM-M6: `linguist-documentation` marks a path documentation...
            ("manual/guide.md", Some(b"u1\nu2\nu3\nu4\n")),
            // ...after the three reserved classes, which keep their lines...
            ("manual/api.min.js", Some(b"a\n")),
            ("manual/vendor/notes.md", Some(b"n\n")),
            ("manual/Cargo.lock", Some(b"c\n")),
            // ...and an unset or false attribute marks nothing.
            ("manual/example.rs", Some(b"e\n")),
            ("manual/notes.txt", Some(b"t\n")),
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
    // gen/schema.rs 2, web/app.min.js 1, the snapshot 2, the designer
    // file 3, manual/api.min.js 1 (generated before documentation).
    assert_eq!(
        thirty.get(&added("generated")),
        Some(&(2 + 1 + 2 + 3 + 1)),
        "{report:#?}"
    );
    // extern/lib.c 1, vendor/dep/dep.go 3, manual/vendor/notes.md 1.
    assert_eq!(thirty.get(&added("vendored")), Some(&(1 + 3 + 1)));
    // Cargo.lock 4, manual/Cargo.lock 1.
    assert_eq!(thirty.get(&added("lockfile")), Some(&(4 + 1)));
    assert_eq!(thirty.get(&added("documentation")), Some(&4));
    assert_eq!(thirty.get(&added("markdown")), None);
    assert_eq!(thirty.get(&added("text")), Some(&1));
    // `.gitattributes`: 5 lines added, then 4 removed; it has no extension
    // the map knows.
    assert_eq!(thirty.get(&added("other")), Some(&5));
    // src/main.rs 1, manual/example.rs 1, then gen/schema.rs 1.
    assert_eq!(thirty.get(&added("rust")), Some(&(1 + 1 + 1)));
    let seven = lines_of(&report, &r, alice, "7d");
    assert_eq!(seven.get(&added("rust")), Some(&1), "{report:#?}");
    assert_eq!(seven.get(&added("generated")), Some(&0));
    assert_eq!(seven.get(&added("documentation")), Some(&0));
    assert_eq!(report.pending.get("blob_unavailable"), Some(&0));
}
