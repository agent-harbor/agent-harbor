// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `FsConfig::case_sensitivity` behaviour, pinned in **both** directions.
//!
//! `specs/Public/AgentHarborFS/AgentHarborFS-Core.md` declares
//! `CaseSensitivity { Sensitive, InsensitivePreserving }`, and
//! `specs/Public/Sandboxing/Local-Sandboxing-on-Windows.md` §5.6 requires the
//! shim and the AgentHarborFS server to canonicalize Windows path forms
//! consistently, listing *"case-preserving but case-insensitive lookup"*
//! alongside 8.3 short names and alternate data streams.
//!
//! Until this module existed, `InsensitivePreserving` was a **dead config
//! knob**: `agentharborfs-winfsp-host` set it on every Windows mount, `agentharborfs-ffi`
//! and `agentharborfs-fskit-host` set it on macOS, and no code path in
//! `agentharborfs-core` ever read `config.case_sensitivity` at all.  The observable
//! consequence on a Windows AgentHarborFS sandbox was a `.git` directory that listed
//! both `config` and `CoNfIg`, and a `stat LOWER.TXT` that failed for a file
//! created as `lower.txt`.
//!
//! Every test below is written as a *pair* — the same operation under each
//! mode, asserting opposite outcomes — so the knob cannot be "fixed" by
//! flipping a shared default (which would be wrong: Linux filesystems
//! genuinely are case-sensitive), and cannot silently rot back into a no-op.

use super::*;
use crate::config::{BackstoreMode, InterposeConfig, OverlayConfig};

/// An in-memory core with an explicit case policy and nothing else unusual.
fn core_with_case(case_sensitivity: CaseSensitivity) -> FsCore {
    let config = FsConfig {
        case_sensitivity,
        memory: MemoryPolicy {
            max_bytes_in_memory: Some(1024 * 1024),
            spill_directory: None,
        },
        limits: FsLimits {
            max_open_handles: 1000,
            max_branches: 100,
            max_snapshots: 1000,
        },
        cache: CachePolicy::default(),
        enable_xattrs: true,
        enable_ads: false,
        track_events: false,
        security: crate::config::SecurityPolicy::default(),
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };
    FsCore::new(config).unwrap()
}

fn names_in(core: &FsCore, pid: &PID, dir: &str) -> Vec<String> {
    core.readdir_plus(pid, dir.as_ref())
        .unwrap()
        .into_iter()
        .map(|(e, _)| e.name)
        .collect()
}

fn touch(core: &FsCore, pid: &PID, path: &str) {
    let h = core.create(pid, path.as_ref(), &rw_create()).unwrap();
    core.close(pid, h).unwrap();
}

// ── Lookup ──────────────────────────────────────────────────────────────

/// The `stat LOWER.TXT` half of the reported symptom.
#[test]
fn insensitive_lookup_finds_a_differently_cased_file() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    touch(&core, &pid, "/lower.txt");

    for spelling in ["/lower.txt", "/LOWER.TXT", "/Lower.Txt", "/lOwEr.TxT"] {
        let attrs = core.getattr(&pid, spelling.as_ref()).unwrap_or_else(|e| {
            panic!("getattr({spelling}) failed with {e:?}; a case-insensitive mount must find a file created as /lower.txt under any spelling")
        });
        assert!(!attrs.is_dir);
    }
}

#[test]
fn sensitive_lookup_does_not_find_a_differently_cased_file() {
    let core = core_with_case(CaseSensitivity::Sensitive);
    let pid = core.register_process(1000, 1000, 0, 0);
    touch(&core, &pid, "/lower.txt");

    core.getattr(&pid, "/lower.txt".as_ref()).expect("exact spelling must resolve");
    assert!(
        matches!(
            core.getattr(&pid, "/LOWER.TXT".as_ref()),
            Err(FsError::NotFound)
        ),
        "a case-SENSITIVE mount must not resolve /LOWER.TXT to /lower.txt — \
         Linux filesystems genuinely distinguish the two"
    );
}

/// Case-insensitive matching has to apply to *interior* path components too,
/// not just the leaf: `\.GIT\config` is as valid a spelling as `\.git\config`.
#[test]
fn insensitive_lookup_folds_interior_components() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/.git".as_ref(), 0o755).unwrap();
    touch(&core, &pid, "/.git/config");
    core.getattr(&pid, "/.GIT/CONFIG".as_ref())
        .expect("interior components must fold too");

    // Same tree, sensitive mount: only the leaf differing would be enough to
    // fail, so build the whole thing and prove the interior component is the
    // one being rejected.
    let strict = core_with_case(CaseSensitivity::Sensitive);
    let spid = strict.register_process(1000, 1000, 0, 0);
    strict.mkdir(&spid, "/.git".as_ref(), 0o755).unwrap();
    touch(&strict, &spid, "/.git/config");
    strict.getattr(&spid, "/.git/config".as_ref()).expect("exact spelling resolves");
    assert!(matches!(
        strict.getattr(&spid, "/.GIT/config".as_ref()),
        Err(FsError::NotFound)
    ));
}

// ── Case preservation ───────────────────────────────────────────────────

/// The *preserving* half: an insensitive lookup must never rewrite the name
/// on disk.  A mount that lower-cased names would "pass" the lookup tests
/// above while corrupting every listing.
#[test]
fn insensitive_readdir_reports_the_original_spelling() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    touch(&core, &pid, "/dir/MixedCase.TXT");

    // Touch it through several other spellings; none may change the listing.
    core.getattr(&pid, "/dir/mixedcase.txt".as_ref()).unwrap();
    core.getattr(&pid, "/dir/MIXEDCASE.TXT".as_ref()).unwrap();
    let h = core.open(&pid, "/dir/mixedCASE.txt".as_ref(), &ro()).unwrap();
    core.close(&pid, h).unwrap();

    assert_eq!(
        names_in(&core, &pid, "/dir"),
        vec!["MixedCase.TXT".to_string()],
        "case-PRESERVING means readdir keeps the spelling the file was created \
         with, no matter which spelling was used to look it up"
    );
}

// ── Creation: the `config` + `CoNfIg` duplicate ─────────────────────────

/// The `git init` half of the reported symptom: creating `CoNfIg` in a
/// directory that already holds `config` must address the *existing* entry,
/// never add a second one.
///
/// Both creation shapes are covered, because they take different code paths
/// and both were broken:
///   - `FsCore::create` is an **exclusive** create (POSIX `O_CREAT|O_EXCL`,
///     Win32 `CREATE_NEW`), so it must report `AlreadyExists`;
///   - `FsCore::open` with `create` is the non-exclusive shape git actually
///     uses to rewrite `.git/config`, so it must open the existing node.
#[test]
fn insensitive_create_does_not_produce_a_duplicate_entry() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/.git".as_ref(), 0o755).unwrap();
    let h = core.create(&pid, "/.git/config".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"original").unwrap();
    core.close(&pid, h).unwrap();

    assert!(
        matches!(
            core.create(&pid, "/.git/CoNfIg".as_ref(), &rw_create()),
            Err(FsError::AlreadyExists)
        ),
        "an exclusive create of /.git/CoNfIg must collide with the existing \
         /.git/config on a case-insensitive mount"
    );

    // Non-exclusive create-or-open must land on the *existing* node.
    let opts = OpenOptions {
        create: true,
        ..rw_create()
    };
    let h = core.open(&pid, "/.git/CoNfIg".as_ref(), &opts).unwrap();
    let mut buf = [0u8; 8];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    core.close(&pid, h).unwrap();
    assert_eq!(
        &buf[..n],
        b"original",
        "opening /.git/CoNfIg must reach the bytes written through /.git/config"
    );

    let names = names_in(&core, &pid, "/.git");
    assert_eq!(
        names,
        vec!["config".to_string()],
        "a case-insensitive directory must hold exactly one spelling of the \
         name, and it must be the one the file was created with; got {names:?}"
    );
}

#[test]
fn sensitive_create_keeps_both_spellings() {
    let core = core_with_case(CaseSensitivity::Sensitive);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/.git".as_ref(), 0o755).unwrap();
    touch(&core, &pid, "/.git/config");
    touch(&core, &pid, "/.git/CoNfIg");

    let mut names = names_in(&core, &pid, "/.git");
    names.sort();
    assert_eq!(
        names,
        vec!["CoNfIg".to_string(), "config".to_string()],
        "on a case-SENSITIVE mount these are two distinct files"
    );
}

/// `mkdir` is an exclusive create, so the differently-cased name must be
/// reported as already existing rather than quietly creating a sibling.
#[test]
fn insensitive_mkdir_of_an_existing_name_is_already_exists() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/objects".as_ref(), 0o755).unwrap();
    assert!(matches!(
        core.mkdir(&pid, "/OBJECTS".as_ref(), 0o755),
        Err(FsError::AlreadyExists)
    ));
    assert_eq!(names_in(&core, &pid, "/"), vec!["objects".to_string()]);
}

#[test]
fn sensitive_mkdir_of_a_differently_cased_name_succeeds() {
    let core = core_with_case(CaseSensitivity::Sensitive);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/objects".as_ref(), 0o755).unwrap();
    core.mkdir(&pid, "/OBJECTS".as_ref(), 0o755).unwrap();
    let mut names = names_in(&core, &pid, "/");
    names.sort();
    assert_eq!(names, vec!["OBJECTS".to_string(), "objects".to_string()]);
}

// ── Removal ─────────────────────────────────────────────────────────────

#[test]
fn insensitive_unlink_matches_any_spelling() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    touch(&core, &pid, "/lower.txt");
    core.unlink(&pid, "/LOWER.TXT".as_ref())
        .expect("unlink must address the same entry a lookup finds");
    assert!(names_in(&core, &pid, "/").is_empty());
}

#[test]
fn sensitive_unlink_of_a_differently_cased_name_is_not_found() {
    let core = core_with_case(CaseSensitivity::Sensitive);
    let pid = core.register_process(1000, 1000, 0, 0);
    touch(&core, &pid, "/lower.txt");
    assert!(matches!(
        core.unlink(&pid, "/LOWER.TXT".as_ref()),
        Err(FsError::NotFound)
    ));
    assert_eq!(names_in(&core, &pid, "/"), vec!["lower.txt".to_string()]);
}

#[test]
fn insensitive_rmdir_matches_any_spelling() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/Objects".as_ref(), 0o755).unwrap();
    core.rmdir(&pid, "/objects".as_ref()).expect("rmdir must fold like lookup");
    assert!(names_in(&core, &pid, "/").is_empty());
}

// ── Rename ──────────────────────────────────────────────────────────────

/// `git mv README.md Readme.md` — the classic case-insensitive-filesystem
/// trap.  A *case-preserving* filesystem must honour it: the entry keeps its
/// identity but changes its stored spelling.  Getting this wrong either
/// silently no-ops (destination "already exists" and resolves to the source)
/// or destroys the file (insert the new name, then case-insensitively remove
/// the old one and hit the entry just inserted).
#[test]
fn insensitive_case_only_rename_rewrites_the_stored_name() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    let h = core.create(&pid, "/dir/README.md".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"payload").unwrap();
    core.close(&pid, h).unwrap();

    core.rename(&pid, "/dir/README.md".as_ref(), "/dir/Readme.md".as_ref())
        .expect("a case-only rename must be honoured on a case-preserving mount");

    assert_eq!(
        names_in(&core, &pid, "/dir"),
        vec!["Readme.md".to_string()],
        "the stored spelling must have changed, and there must be exactly one entry"
    );

    // The contents survived — i.e. this was a re-key, not a delete.
    let h = core.open(&pid, "/dir/Readme.md".as_ref(), &ro()).unwrap();
    let mut buf = [0u8; 7];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    core.close(&pid, h).unwrap();
    assert_eq!(&buf[..n], b"payload");
}

/// Renaming onto a differently-cased existing name replaces it, exactly as
/// renaming onto the identical name would.
#[test]
fn insensitive_rename_over_a_differently_cased_destination_replaces_it() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    touch(&core, &pid, "/dir/target.txt");
    let h = core.create(&pid, "/dir/source.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"src").unwrap();
    core.close(&pid, h).unwrap();

    core.rename(&pid, "/dir/source.txt".as_ref(), "/dir/TARGET.TXT".as_ref())
        .unwrap();

    let names = names_in(&core, &pid, "/dir");
    assert_eq!(
        names.len(),
        1,
        "the destination must have been replaced, not joined; got {names:?}"
    );
    let h = core.open(&pid, "/dir/target.txt".as_ref(), &ro()).unwrap();
    let mut buf = [0u8; 3];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    core.close(&pid, h).unwrap();
    assert_eq!(
        &buf[..n],
        b"src",
        "the surviving entry must be the renamed source"
    );
}

#[test]
fn sensitive_rename_over_a_differently_cased_destination_is_a_plain_rename() {
    let core = core_with_case(CaseSensitivity::Sensitive);
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    touch(&core, &pid, "/dir/target.txt");
    touch(&core, &pid, "/dir/source.txt");

    core.rename(&pid, "/dir/source.txt".as_ref(), "/dir/TARGET.TXT".as_ref())
        .unwrap();

    let mut names = names_in(&core, &pid, "/dir");
    names.sort();
    assert_eq!(
        names,
        vec!["TARGET.TXT".to_string(), "target.txt".to_string()],
        "on a case-SENSITIVE mount TARGET.TXT and target.txt are unrelated names"
    );
}

// ── Non-ASCII ───────────────────────────────────────────────────────────

/// Folding is Unicode simple-lowercase, not ASCII-only — a Windows mount is
/// not restricted to ASCII filenames.
#[test]
fn insensitive_lookup_folds_non_ascii_names() {
    let core = core_with_case(CaseSensitivity::InsensitivePreserving);
    let pid = core.register_process(1000, 1000, 0, 0);
    touch(&core, &pid, "/\u{00C4}rger.txt");
    core.getattr(&pid, "/\u{00E4}rger.txt".as_ref())
        .expect("U+00C4 and U+00E4 are a case pair");
    assert_eq!(
        names_in(&core, &pid, "/"),
        vec!["\u{00C4}rger.txt".to_string()]
    );
}

// ── The knob is actually read ───────────────────────────────────────────

/// A guard against the exact failure mode this module was written for: a
/// `case_sensitivity` field that every entry point sets and nothing consults.
/// If the two modes ever produce identical behaviour again, this fails with a
/// message that says why.
#[test]
fn the_two_modes_are_observably_different() {
    let insensitive = {
        let core = core_with_case(CaseSensitivity::InsensitivePreserving);
        let pid = core.register_process(1000, 1000, 0, 0);
        touch(&core, &pid, "/a");
        let _ = core.create(&pid, "/A".as_ref(), &rw_create());
        names_in(&core, &pid, "/").len()
    };
    let sensitive = {
        let core = core_with_case(CaseSensitivity::Sensitive);
        let pid = core.register_process(1000, 1000, 0, 0);
        touch(&core, &pid, "/a");
        let _ = core.create(&pid, "/A".as_ref(), &rw_create());
        names_in(&core, &pid, "/").len()
    };
    assert_eq!(
        (insensitive, sensitive),
        (1, 2),
        "FsConfig::case_sensitivity is not being consulted: InsensitivePreserving \
         produced {insensitive} entries and Sensitive produced {sensitive}. This is \
         how the knob rotted the first time — every host set it, no code read it."
    );
}
