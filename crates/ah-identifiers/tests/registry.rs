// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The registry's lookup contract (`specs/Clickable-Identifiers.md` § "The
//! registry", § "Registry sources"): a token resolves to zero, one or many
//! targets, and what a source adds or removes is visible to the next lookup.
//!
//! No mocks: the real registry, fed by the real update path sources use
//! ([`Registry::apply`]) and, for files, by the real file-index source over a
//! real directory.

use std::io::Write;
use std::path::PathBuf;

use ah_identifiers::sources::{SourceUpdate, files};
use ah_identifiers::token::Candidate;
use ah_identifiers::{
    DocTarget, EntryRef, KeyTable, Kind, LookupContext, Registry, RegistryKey, Scratch, Target,
};

/// One log file per test run; its path is printed only when an assertion
/// fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-identifiers");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!(
            "{name}-{}-{}.log",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log: {} ({size} bytes)", self.path.display())
    }
}

fn lookup(registry: &Registry, text: &str) -> (Option<Kind>, Vec<EntryRef>) {
    let candidate = Candidate {
        text,
        char_start: 0,
        char_end: text.chars().count(),
        url: false,
    };
    let mut out = Vec::new();
    let kind = registry.resolve(
        &candidate,
        &LookupContext::default(),
        &mut Scratch::default(),
        &mut out,
    );
    (kind, out)
}

/// The targets a token names, as their target keys, in the registry's order.
fn target_keys(registry: &Registry, text: &str) -> Vec<String> {
    lookup(registry, text)
        .1
        .into_iter()
        .map(|entry| registry.target_key(entry).expect("a looked-up entry is registered"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn test_registry_lookup_zero_one_many() {
    let mut log = TestLog::new("test_registry_lookup_zero_one_many");

    // A real workspace walked by the file-index source.
    let workspace = tempfile::tempdir().expect("workspace");
    for path in [
        "crates/a/src/lib.rs",
        "crates/b/src/lib.rs",
        "crates/a/Cargo.toml",
        "README.md",
    ] {
        let full = workspace.path().join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, b"x").unwrap();
    }
    let root = workspace.path().to_str().expect("utf-8 workspace path");
    let mut registry = Registry::new(root, 20);
    for update in files::initial_load(workspace.path()).expect("walk the workspace") {
        registry.apply(&update).expect("a walked file is a valid path");
    }
    log.line(format!("root={root} generation={}", registry.generation()));

    // One: a cited relative path names exactly its file; an absolute path
    // inside the root likewise.
    assert_eq!(
        target_keys(&registry, "a/src/lib.rs:12"),
        vec!["file:crates/a/src/lib.rs"],
        "{}",
        log.hint()
    );
    assert_eq!(
        target_keys(&registry, &format!("{root}/README.md")),
        vec!["file:README.md"],
        "{}",
        log.hint()
    );

    // Many: a bare name two files share names both, in the order of their
    // registration (the stage ranks them; the registry returns them all).
    let mut many = target_keys(&registry, "lib.rs");
    log.line(format!("lib.rs -> {many:?}"));
    many.sort();
    assert_eq!(
        many,
        vec!["file:crates/a/src/lib.rs", "file:crates/b/src/lib.rs"],
        "{}",
        log.hint()
    );

    // Zero: identifier-shaped tokens that name nothing registered.
    for text in [
        "src/missing.rs",
        "ib.rs",
        "rates/a/src/lib.rs",
        "/elsewhere/README.md",
        "deadbeefcafe",
        "CLK-AREQ99",
        "M99",
        "2026-11-16-not-an-issue",
        "1b2c3d4e-5f6a",
    ] {
        assert_eq!(
            lookup(&registry, text),
            (None, vec![]),
            "{text}: {}",
            log.hint()
        );
    }

    // Updates from sources are visible to the next lookup: a file created
    // after the walk, a milestone defined in two plans, a commit, a session.
    let generation = registry.generation();
    let applied = registry
        .apply(&SourceUpdate::AddFile("crates/a/src/new.rs".into()))
        .expect("add a file");
    assert!(registry.generation() > generation, "{}", log.hint());
    assert!(applied.added.is_some(), "{}", log.hint());
    assert!(
        applied
            .added_keys
            .contains(&RegistryKey::new(KeyTable::FileSuffix, "src/new.rs")),
        "an addition reports every component suffix it registers: {:?} {}",
        applied.added_keys,
        log.hint()
    );
    assert_eq!(
        target_keys(&registry, "new.rs"),
        vec!["file:crates/a/src/new.rs"],
        "{}",
        log.hint()
    );
    // Adding what is already there registers nothing new.
    let again = registry
        .apply(&SourceUpdate::AddFile("crates/a/src/new.rs".into()))
        .expect("add the same file again");
    assert_eq!(again.added, None, "{}", log.hint());

    for file in ["milestones/a.milestones.org", "milestones/b.milestones.org"] {
        registry
            .apply(&SourceUpdate::AddDoc(
                Kind::Milestone,
                DocTarget {
                    id: "M1".into(),
                    file: file.into(),
                    line: 3,
                },
            ))
            .expect("add a milestone");
    }
    assert_eq!(
        lookup(&registry, "M1").0,
        Some(Kind::Milestone),
        "{}",
        log.hint()
    );
    assert_eq!(lookup(&registry, "M1").1.len(), 2, "{}", log.hint());

    let commit: Vec<u8> = (0..20u8).map(|i| i.wrapping_mul(29).wrapping_add(0x3f)).collect();
    let commit_hex = hex(&commit);
    registry.apply(&SourceUpdate::AddCommit(commit.clone())).expect("add a commit");
    assert_eq!(
        target_keys(&registry, &commit_hex[..7]),
        vec![format!("commit:{commit_hex}")],
        "{}",
        log.hint()
    );
    assert_eq!(
        lookup(&registry, &commit_hex[..6]),
        (None, vec![]),
        "{}",
        log.hint()
    );

    let session: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(17).wrapping_add(0x1b)).collect();
    registry
        .apply(&SourceUpdate::AddSession {
            id: session.clone(),
            spellings: vec!["host-1:review@mgr".into()],
        })
        .expect("add a session");
    let (kind, entries) = lookup(&registry, "HOST-1:review@mgr");
    assert_eq!(kind, Some(Kind::Session), "{}", log.hint());
    assert_eq!(
        registry.target(entries[0]),
        Some(Target::Session(&session[..])),
        "{}",
        log.hint()
    );

    // Removals are visible to the next lookup, and report the target key a
    // retraction names.
    let removed = registry
        .apply(&SourceUpdate::RemoveFile("crates/b/src/lib.rs".into()))
        .expect("remove a file");
    assert_eq!(
        removed.removed_target.as_deref(),
        Some("file:crates/b/src/lib.rs"),
        "{}",
        log.hint()
    );
    assert_eq!(
        target_keys(&registry, "lib.rs"),
        vec!["file:crates/a/src/lib.rs"],
        "{}",
        log.hint()
    );
    let removed = registry
        .apply(&SourceUpdate::RemoveDoc(
            Kind::Milestone,
            DocTarget {
                id: "M1".into(),
                file: "milestones/a.milestones.org".into(),
                line: 3,
            },
        ))
        .expect("remove a milestone definition");
    assert_eq!(
        removed.removed_target.as_deref(),
        Some("milestone:milestones/a.milestones.org#M1"),
        "{}",
        log.hint()
    );
    assert_eq!(
        target_keys(&registry, "M1"),
        vec!["milestone:milestones/b.milestones.org#M1"],
        "{}",
        log.hint()
    );
    registry.apply(&SourceUpdate::RemoveCommit(commit)).expect("remove a commit");
    assert_eq!(
        lookup(&registry, &commit_hex[..7]),
        (None, vec![]),
        "{}",
        log.hint()
    );
    registry.apply(&SourceUpdate::RemoveSession(session)).expect("remove a session");
    assert_eq!(
        lookup(&registry, "host-1:review@mgr"),
        (None, vec![]),
        "{}",
        log.hint()
    );

    // Negative control: a token of identifier shape that was never registered
    // is never returned as a target, before or after the changes above.
    for text in ["crates/c/src/lib.rs", "M2", "CLK-AREQ5", &commit_hex[..8]] {
        assert_eq!(
            lookup(&registry, text),
            (None, vec![]),
            "{text}: {}",
            log.hint()
        );
    }
}
