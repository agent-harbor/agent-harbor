// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1: commits and lines per author, repository and file type
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ1, § "Lines"), counted by the
//! real engine from the real fetcher's blob-less mirrors of two local
//! forges. Fixtures: `common` (module documentation); no stand-in but the
//! test clock.

mod common;

use common::{ALICE, BOB, DAY, World, commits, git, lines, lines_of, repo, unix_now};

/// The figures `git show --numstat` gives `commit`'s `path` in `work`:
/// `(added, removed)`.
fn numstat(work: &std::path::Path, commit: &str, path: &str) -> (u64, u64) {
    let out = git(
        work,
        &[
            "show",
            "--numstat",
            "--format=",
            "--diff-algorithm=myers",
            "-M",
            commit,
            "--",
            path,
        ],
    );
    let mut fields = out.split_whitespace();
    let added = fields.next().and_then(|v| v.parse().ok()).expect("added");
    let removed = fields.next().and_then(|v| v.parse().ok()).expect("removed");
    (added, removed)
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_counts_commits_and_lines_per_author_repo_and_file_type() {
    let now = unix_now();
    let mut world = World::new().await;
    let alpha = world.forge("acme", "alpha", now - 10 * DAY);
    let beta = world.forge("acme", "beta", now - 40 * DAY);

    alpha.commit(
        &ALICE,
        now - 2 * DAY,
        "add the library and readme",
        &[
            ("src/lib.rs", Some(b"a\nb\nc\nd\ne\n")),
            ("README.md", Some(b"x\ny\nz\n")),
        ],
    );
    let replace = alpha.commit(
        &BOB,
        now - DAY,
        "rework b and c; add a logo",
        &[
            ("src/lib.rs", Some(b"a\nB\nC\nC2\nd\ne\n")),
            ("logo.png", Some(b"\x89PNG\r\n\x1a\n\0\0\0binary")),
        ],
    );
    std::fs::create_dir_all(alpha.work.join("docs")).expect("mkdir");
    alpha.git(&["mv", "README.md", "docs/GUIDE.md"]);
    std::fs::write(alpha.work.join("docs/GUIDE.md"), "x\nY\nz\n").expect("write");
    let moved = alpha.commit(&ALICE, now - DAY + 3_600, "move the readme", &[]);
    // A submodule bump: a gitlink to some commit, then to another.
    alpha.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{replace},vendorlib"),
    ]);
    alpha.git_as(
        &BOB,
        now - DAY + 7_200,
        &["commit", "-q", "-m", "add the submodule"],
    );
    alpha.git(&[
        "update-index",
        "--cacheinfo",
        &format!("160000,{moved},vendorlib"),
    ]);
    alpha.git_as(
        &BOB,
        now - DAY + 7_300,
        &["commit", "-q", "-m", "bump the submodule"],
    );
    alpha.push("main");
    beta.commit(
        &BOB,
        now - 3 * DAY,
        "main",
        &[("src/main.rs", Some(b"fn main() {\n    run();\n}\n// end\n"))],
    );
    beta.push("main");

    world.track(&alpha).await;
    world.track(&beta).await;
    let engine = world.engine(|_| {});
    let report = engine.pass(now).await.expect("pass");
    let (a, b) = (repo(&alpha), repo(&beta));
    let (alice, bob, seed) = ("alice@example.com", "bob@example.com", "seed@example.com");

    // Commits per author and repository, per window; a pair with no change
    // in a window is exported at 0.
    assert_eq!(commits(&report, &a, alice, "7d"), Some(2), "{report:#?}");
    assert_eq!(commits(&report, &a, bob, "7d"), Some(3));
    assert_eq!(commits(&report, &a, seed, "7d"), Some(0));
    assert_eq!(commits(&report, &a, seed, "30d"), Some(1));
    assert_eq!(commits(&report, &b, bob, "7d"), Some(1));
    assert_eq!(commits(&report, &b, seed, "30d"), Some(0));
    assert_eq!(commits(&report, &b, seed, "90d"), Some(1));
    assert_eq!(commits(&report, &b, alice, "90d"), None);

    // Lines per file type: the new files are added; the rename counts its
    // content diff under the new path's type; the binary file and the
    // submodule bumps count none.
    let expected_alice = [
        (("markdown".to_string(), "added".to_string()), 3),
        (("markdown".to_string(), "edited".to_string()), 1),
        (("rust".to_string(), "added".to_string()), 5),
    ]
    .into_iter()
    .collect();
    assert_eq!(lines_of(&report, &a, alice, "7d"), expected_alice);
    let expected_bob = [
        (("rust".to_string(), "added".to_string()), 1),
        (("rust".to_string(), "edited".to_string()), 2),
    ]
    .into_iter()
    .collect();
    assert_eq!(lines_of(&report, &a, bob, "7d"), expected_bob);
    assert_eq!(lines(&report, &b, bob, "rust", "added", "7d"), Some(4));
    assert_eq!(lines(&report, &a, seed, "text", "added", "30d"), Some(1));
    assert_eq!(lines(&report, &a, seed, "text", "added", "7d"), Some(0));
    assert!(
        !report
            .series
            .iter()
            .any(|s| s.labels.get("file_type").map(String::as_str) == Some("other")),
        "the binary file counted lines: {report:#?}"
    );

    // The figures equal the fixture's own diff: added + edited and
    // removed + edited are what --numstat reports.
    let (added, removed) = numstat(&alpha.work, &replace, "src/lib.rs");
    assert_eq!((added, removed), (3, 2));
    assert_eq!(1 + 2, added);
    assert_eq!(2, removed);

    // Nothing is pending once every commit was read.
    assert_eq!(report.pending.get("backlog"), Some(&0));
    assert_eq!(
        report.pending.get("blob_unavailable"),
        Some(&0),
        "{report:#?}"
    );
    assert_eq!(report.remotes.len(), 2);

    // A second pass reads nothing new and gives the same counts.
    let again = engine.pass(now).await.expect("pass");
    assert_eq!(again.series, report.series);
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_edited_lines_follow_zero_context_hunks() {
    let now = unix_now();
    let mut world = World::new().await;
    let forge = world.forge("acme", "hunks", now - 20 * DAY);
    forge.commit(
        &ALICE,
        now - 3 * DAY,
        "base",
        &[(
            "src/lib.rs",
            Some(b"1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n12\n"),
        )],
    );
    // One hunk replaces lines 2-4 (3 lines) with 5; a second removes line 11.
    let change = forge.commit(
        &BOB,
        now - 2 * DAY,
        "replace three lines with five, drop one",
        &[(
            "src/lib.rs",
            Some(b"1\ntwo\nthree\nfour\nfour-b\nfour-c\n5\n6\n7\n8\n9\n10\n12\n"),
        )],
    );
    forge.push("main");
    world.track(&forge).await;
    let report = world.engine(|_| {}).pass(now).await.expect("pass");
    let r = repo(&forge);
    let bob = "bob@example.com";
    assert_eq!(
        lines(&report, &r, bob, "rust", "edited", "7d"),
        Some(3),
        "{report:#?}"
    );
    assert_eq!(lines(&report, &r, bob, "rust", "added", "7d"), Some(2));
    assert_eq!(lines(&report, &r, bob, "rust", "removed", "7d"), Some(1));
    let (added, removed) = numstat(&forge.work, &change, "src/lib.rs");
    assert_eq!(added, 3 + 2, "added + edited is numstat's added");
    assert_eq!(removed, 3 + 1, "removed + edited is numstat's removed");
}
