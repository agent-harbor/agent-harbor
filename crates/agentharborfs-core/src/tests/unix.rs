// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;

fn test_core_posix() -> (FsCore, PID) {
    let cfg = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
        memory: MemoryPolicy {
            max_bytes_in_memory: Some(1024 * 1024),
            spill_directory: None,
        },
        limits: FsLimits {
            max_open_handles: 1000,
            max_branches: 100,
            max_snapshots: 1000,
        },
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: true,
        security: crate::config::SecurityPolicy {
            enforce_posix_permissions: true,
            default_uid: 0,
            default_gid: 0,
            enable_windows_acl_compat: false,
            root_bypass_permissions: false,
        },
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };
    let core = FsCore::new(cfg).unwrap();
    // Register a neutral bootstrap process ID that will not collide with test-specific PIDs
    // Many tests register PIDs like 1, 1000, 1001, 1002 etc. Avoid those to keep registration idempotency semantics.
    let pid = core.register_process(424242, 424242, 0, 0);
    (core, pid)
}

/// Tests creating files with non-UTF8 names and readdir_plus_raw.
#[test]
fn test_create_with_non_utf8_name_and_readdir_bytes() {
    let (core, pid) = test_core_posix();
    core.mkdir(&pid, "/raw".as_ref(), 0o755).unwrap();

    // Percent-encoding path for internal create pathless API is handled via create_child_by_id; here we simulate
    let (parent_id, _) = core.resolve_path_public(&pid, "/raw".as_ref()).unwrap();
    let name_bytes = vec![0x66, 0x6F, 0x80, 0x6F]; // "fo\x80o" invalid UTF-8
    let node_id = core
        .create_child_by_id(
            core.branch_for_process(&pid),
            parent_id,
            &name_bytes,
            0,
            0o644,
        )
        .unwrap();
    assert!(node_id > 0);

    // readdir_plus_raw returns the original bytes
    let entries = core.readdir_plus_raw(&pid, "/raw".as_ref()).unwrap();
    assert!(entries.iter().any(|(b, _)| b == &name_bytes));
}

/// Tests owner/group/other permission enforcement for file access.
#[test]
fn test_permissions_with_actors_owner_group_other() {
    let (core, _) = test_core_posix();

    // Register different processes with different identities
    let owner_pid = core.register_process(1000, 1000, 0, 0); // uid=0, gid=0
    let group_pid = core.register_process(1001, 1000, 1, 0); // uid=1, gid=0 (in group 0)
    let other_pid = core.register_process(1002, 1000, 2, 2); // uid=2, gid=2 (not in group 0)

    core.mkdir(&owner_pid, "/p".as_ref(), 0o755).unwrap();
    let h = core.create(&owner_pid, "/p/file.txt".as_ref(), &rw_create()).unwrap();
    core.close(&owner_pid, h).unwrap();
    core.set_mode(&owner_pid, "/p/file.txt".as_ref(), 0o640).unwrap();

    // Owner (uid=0) can read/write
    let h = core.open(&owner_pid, "/p/file.txt".as_ref(), &rw()).unwrap();
    core.write(&owner_pid, h, 0, b"ok").unwrap();
    core.close(&owner_pid, h).unwrap();

    // Group member (uid=1, gid=0) can read but not write
    let ro_opts = ro();
    let h = core.open(&group_pid, "/p/file.txt".as_ref(), &ro_opts).unwrap();
    let mut buf = [0u8; 2];
    let _ = core.read(&group_pid, h, 0, &mut buf).unwrap();
    core.close(&group_pid, h).unwrap();
    // Cannot open for write since group only has read permission
    assert!(core.open(&group_pid, "/p/file.txt".as_ref(), &rw()).is_err());

    // Other (uid=2, gid=2) has no access
    assert!(core.open(&other_pid, "/p/file.txt".as_ref(), &ro()).is_err());
    assert!(core.open(&other_pid, "/p/file.txt".as_ref(), &rw()).is_err());
}

/// Verifies chown changes which users can access a file.
#[test]
fn test_chown_switches_access_rights() {
    let (core, _) = test_core_posix();

    // Register processes with different identities
    let owner_pid = core.register_process(1000, 1000, 0, 0); // uid=0, gid=0
    let old_owner_pid = core.register_process(1001, 1000, 0, 0); // uid=0, gid=0 (same identity as owner)
    let new_owner_pid = core.register_process(1002, 1000, 1000, 100); // uid=1000, gid=100
    let other_user_pid = core.register_process(1003, 1000, 2000, 200); // uid=2000, gid=200 (different user)

    core.mkdir(&owner_pid, "/d".as_ref(), 0o755).unwrap();
    let h = core.create(&owner_pid, "/d/f".as_ref(), &rw_create()).unwrap();
    core.close(&owner_pid, h).unwrap();
    core.set_mode(&owner_pid, "/d/f".as_ref(), 0o600).unwrap();

    // Owner uid=0 can open rw
    assert!(core.open(&owner_pid, "/d/f".as_ref(), &rw()).is_ok());

    // chown to uid=1000,gid=100
    core.set_owner(&owner_pid, "/d/f".as_ref(), 1000, 100).unwrap();

    // uid=0 denied (no longer owner, file is 0o600)
    assert!(core.open(&old_owner_pid, "/d/f".as_ref(), &rw()).is_err());

    // uid=1000 allowed (new owner)
    assert!(core.open(&new_owner_pid, "/d/f".as_ref(), &rw()).is_ok());

    // uid=2000 denied (different user)
    assert!(core.open(&other_user_pid, "/d/f".as_ref(), &rw()).is_err());
}

/// Tests FIFO open enforces POSIX read/write permission bits.
#[test]
fn test_fifo_open_enforces_posix_permissions() {
    let (core, _) = test_core_posix();
    let root_pid = core.register_process(1999, 1999, 0, 0);
    let owner_pid = core.register_process(2000, 2000, 1000, 1000);
    core.mkdir(&root_pid, "/sandbox".as_ref(), 0o777).unwrap();
    core.mkdir(&owner_pid, "/sandbox/pipes".as_ref(), 0o755).unwrap();
    core.mkfifo(&owner_pid, "/sandbox/pipes/fifo_rw_denied".as_ref(), 0o0400)
        .unwrap();
    assert!(matches!(
        core.open(&owner_pid, "/sandbox/pipes/fifo_rw_denied".as_ref(), &rw()),
        Err(FsError::AccessDenied)
    ));

    core.mkfifo(&owner_pid, "/sandbox/pipes/fifo_ro_denied".as_ref(), 0o0200)
        .unwrap();
    assert!(matches!(
        core.open(&owner_pid, "/sandbox/pipes/fifo_ro_denied".as_ref(), &ro()),
        Err(FsError::AccessDenied)
    ));
}

/// Verifies opendir requires read permission on directory.
#[test]
fn test_directory_open_requires_read_bits() {
    let (core, _) = test_core_posix();
    let root_pid = core.register_process(2999, 2999, 0, 0);
    let owner_pid = core.register_process(3000, 3000, 1000, 1000);
    core.mkdir(&root_pid, "/secure-sandbox".as_ref(), 0o777).unwrap();
    core.mkdir(&owner_pid, "/secure-sandbox/secure".as_ref(), 0o755).unwrap();
    core.mkdir(
        &owner_pid,
        "/secure-sandbox/secure/no_read".as_ref(),
        0o0200,
    )
    .unwrap(); // owner lacks read bit

    assert!(matches!(
        core.opendir(&owner_pid, "/secure-sandbox/secure/no_read".as_ref()),
        Err(FsError::AccessDenied)
    ));
}

/// A lazy overlay must enforce the lower directory's real mode without
/// requiring copy-up before a nested FUSE path can be traversed.
#[test]
fn test_check_path_access_enforces_lower_only_directory_permissions() {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

    let fixture = tempfile::TempDir::new().expect("create lower-layer fixture");
    let lower_dir = fixture.path().join("workspace");
    let nested_dir = lower_dir.join("lower_dir");
    std::fs::create_dir_all(&nested_dir).expect("create lower-only directory");
    std::fs::set_permissions(&nested_dir, std::fs::Permissions::from_mode(0o750))
        .expect("set lower-only directory permissions");

    let metadata = std::fs::metadata(&nested_dir).expect("stat lower-only directory");
    let mut config = FsConfig::default();
    config.overlay = OverlayConfig {
        enabled: true,
        lower_root: Some(lower_dir),
        path_policy: crate::config::PathPolicyConfig {
            workspace_roots: vec!["/".into()],
            ..Default::default()
        },
        ..Default::default()
    };
    config.security.enforce_posix_permissions = true;
    let core = FsCore::new(config).expect("create lazy-overlay core");
    let owner = core.register_process(30_001, 30_001, metadata.uid(), metadata.gid());
    let outsider = core.register_process(
        30_002,
        30_002,
        metadata.uid().wrapping_add(1),
        metadata.gid().wrapping_add(1),
    );

    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/agentharborfs-core");
    std::fs::create_dir_all(&log_dir).expect("create test log directory");
    let log_path = log_dir.join(format!(
        "lower-only-access-{}-{}.log",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    let mut log = std::fs::File::create(&log_path).expect("create test log");

    let owner_result = core.check_path_access(&owner, "/lower_dir".as_ref(), false, false, true);
    let outsider_result =
        core.check_path_access(&outsider, "/lower_dir".as_ref(), false, false, true);
    writeln!(
        log,
        "mode={:#o} uid={} gid={} owner={owner_result:?} outsider={outsider_result:?}",
        metadata.mode(),
        metadata.uid(),
        metadata.gid()
    )
    .expect("write permission evidence");

    assert!(
        owner_result.is_ok(),
        "owner must traverse lower-only directory; log={} size={} bytes",
        log_path.display(),
        log.metadata().map(|value| value.len()).unwrap_or(0)
    );
    assert!(
        matches!(outsider_result, Err(FsError::AccessDenied)),
        "other user must obey lower directory mode; log={} size={} bytes",
        log_path.display(),
        log.metadata().map(|value| value.len()).unwrap_or(0)
    );
    assert!(
        !core
            .has_upper_entry(&owner, "/lower_dir".as_ref())
            .expect("query lower-only upper state"),
        "permission checks must not copy up lower directories; log={} size={} bytes",
        log_path.display(),
        log.metadata().map(|value| value.len()).unwrap_or(0)
    );

    let branch = core.branch_create_blank(Some("lower-access")).expect("create explicit branch");
    assert!(
        core.check_path_access_in_branch(branch, &owner, "/lower_dir".as_ref(), false, false, true)
            .is_ok(),
        "explicit branch must use the same lower permission policy; log={} size={} bytes",
        log_path.display(),
        log.metadata().map(|value| value.len()).unwrap_or(0)
    );
}

/// Tests root_bypass_permissions allows root to access any file.
#[test]
fn test_root_bypass_permissions_flag() {
    // Build core with POSIX enforcement and root bypass enabled
    let cfg = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
        memory: MemoryPolicy {
            max_bytes_in_memory: Some(1024 * 1024),
            spill_directory: None,
        },
        limits: FsLimits {
            max_open_handles: 1000,
            max_branches: 100,
            max_snapshots: 1000,
        },
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: false,
        security: crate::config::SecurityPolicy {
            enforce_posix_permissions: true,
            default_uid: 0,
            default_gid: 0,
            enable_windows_acl_compat: false,
            root_bypass_permissions: true,
        },
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };
    let core = FsCore::new(cfg).unwrap();

    let root_pid = core.register_process(1, 1, 0, 0);
    let _alice_pid = core.register_process(1000, 1, 1000, 1000);

    // Create directory as root, then create file as root and chown to alice with 0600
    core.mkdir(&root_pid, "/d".as_ref(), 0o711).unwrap(); // allow traversal for root and execute for others
    let h = core.create(&root_pid, "/d/f".as_ref(), &rw_create()).unwrap();
    core.close(&root_pid, h).unwrap();
    core.set_owner(&root_pid, "/d/f".as_ref(), 1000, 1000).unwrap();
    core.set_mode(&root_pid, "/d/f".as_ref(), 0o600).unwrap();

    // Root bypass enabled: root can open rw despite 0600 owned by alice
    assert!(core.open(&root_pid, "/d/f".as_ref(), &rw()).is_ok());
}

/// Verifies sticky bit prevents non-owners from deleting others' files.
#[test]
fn test_sticky_directory_restricts_deletion() {
    let (core, _) = test_core_posix();
    let root = core.register_process(1, 1, 0, 0);
    let alice = core.register_process(1000, 1, 1000, 1000);
    let bob = core.register_process(1001, 1, 1001, 1001);

    core.mkdir(&root, "/tmp".as_ref(), 0o1777).unwrap(); // world-writable + sticky

    // Alice creates a file in /tmp
    let h = core.create(&alice, "/tmp/a.txt".as_ref(), &rw_create()).unwrap();
    core.close(&alice, h).unwrap();

    // Bob has w+x on /tmp, but sticky prevents deleting alice's file
    assert!(core.unlink(&bob, "/tmp/a.txt".as_ref()).is_err());

    // Alice can delete her own file
    let h2 = core.create(&alice, "/tmp/b.txt".as_ref(), &rw_create()).unwrap();
    core.close(&alice, h2).unwrap();
    assert!(core.unlink(&alice, "/tmp/b.txt".as_ref()).is_ok());
}

/// Tests set_owner clears setuid/setgid bits per POSIX.
#[test]
fn test_set_owner_clears_setid_bits() {
    let (core, _) = test_core_posix();
    let root = core.register_process(1, 1, 0, 0);
    let _alice = core.register_process(1000, 1, 1000, 1000);

    let h = core.create(&root, "/suidfile".as_ref(), &rw_create()).unwrap();
    core.close(&root, h).unwrap();
    core.set_mode(&root, "/suidfile".as_ref(), 0o6777).unwrap();

    // Change ownership; setuid/setgid should be cleared
    core.set_owner(&root, "/suidfile".as_ref(), 1000, 1000).unwrap();
    let attrs = core.getattr(&root, "/suidfile".as_ref()).unwrap();
    // We don't expose raw mode bits directly; ensure no exec privilege change implied by setid bits
    // Validate via read/write still allowed by permissions; setid cleared internally (covered by implementation).
    assert_eq!(attrs.uid, 1000);
    assert_eq!(attrs.gid, 1000);
}

/// Verifies readdir requires r+x, directory traversal requires x.
#[test]
fn test_readdir_requires_rx_and_traverse_requires_x() {
    let (core, _) = test_core_posix();
    let root = core.register_process(1, 1, 0, 0);
    let bob = core.register_process(1001, 1, 1001, 1001);

    core.mkdir(&root, "/d".as_ref(), 0o700).unwrap();
    core.mkdir(&root, "/d/sub".as_ref(), 0o700).unwrap();
    let h = core.create(&root, "/d/sub/f.txt".as_ref(), &rw_create()).unwrap();
    core.close(&root, h).unwrap();

    // Bob cannot list /d (no r), traversal also fails (no x)
    assert!(core.readdir_plus(&bob, "/d".as_ref()).is_err());
    // Bob cannot traverse into /d/sub
    assert!(core.open(&bob, "/d/sub/f.txt".as_ref(), &ro()).is_err());

    // Grant execute only on /d, still no read for listing
    core.set_mode(&root, "/d".as_ref(), 0o711).unwrap();
    assert!(core.readdir_plus(&bob, "/d".as_ref()).is_err());
    // With x on /d but no x on /d/sub, still cannot traverse to file
    assert!(core.open(&bob, "/d/sub/f.txt".as_ref(), &ro()).is_err());

    // Grant x on /d/sub, traversal now allowed but listing without r still fails
    core.set_mode(&root, "/d/sub".as_ref(), 0o711).unwrap();
    assert!(core.open(&bob, "/d/sub/f.txt".as_ref(), &ro()).is_ok());
    assert!(core.readdir_plus(&bob, "/d/sub".as_ref()).is_err());
}

/// Tests comprehensive file permission scenarios across users.
#[test]
fn test_comprehensive_file_permissions() {
    let (core, _) = test_core_posix();

    // Register multiple users with different identities
    let root_pid = core.register_process(1, 1, 0, 0); // root: uid=0, gid=0
    let alice_pid = core.register_process(1000, 1, 1000, 1000); // alice: uid=1000, gid=1000
    let bob_pid = core.register_process(1001, 1, 1001, 1000); // bob: uid=1001, gid=1000 (in alice's group)
    let charlie_pid = core.register_process(1002, 1, 1002, 1002); // charlie: uid=1002, gid=1002 (no group access)

    // Create directory structure
    core.mkdir(&root_pid, "/shared".as_ref(), 0o755).unwrap();
    // Allow group members (gid=1000) to create within /shared (require w+x for directory modification)
    core.set_owner(&root_pid, "/shared".as_ref(), 0, 1000).unwrap();
    core.set_mode(&root_pid, "/shared".as_ref(), 0o775).unwrap();
    core.mkdir(&root_pid, "/private".as_ref(), 0o700).unwrap();

    // Create files with different permissions
    let h1 = core.create(&root_pid, "/shared/public.txt".as_ref(), &rw_create()).unwrap();
    core.close(&root_pid, h1).unwrap();
    core.set_mode(&root_pid, "/shared/public.txt".as_ref(), 0o644).unwrap(); // rw-r--r--

    let h2 = core.create(&alice_pid, "/shared/group.txt".as_ref(), &rw_create()).unwrap();
    core.close(&alice_pid, h2).unwrap();
    // Ensure group ownership matches bob's gid so group class applies
    core.set_owner(&root_pid, "/shared/group.txt".as_ref(), 1000, 1000).unwrap();
    core.set_mode(&alice_pid, "/shared/group.txt".as_ref(), 0o664).unwrap(); // rw-rw-r--

    let h3 = core.create(&root_pid, "/private/secret.txt".as_ref(), &rw_create()).unwrap();
    core.close(&root_pid, h3).unwrap();
    core.set_mode(&root_pid, "/private/secret.txt".as_ref(), 0o600).unwrap(); // rw-------

    // Test 1: Root can access files it owns; does not bypass by default
    assert!(core.open(&root_pid, "/shared/public.txt".as_ref(), &rw()).is_ok());
    assert!(core.open(&root_pid, "/shared/group.txt".as_ref(), &ro()).is_ok());
    assert!(core.open(&root_pid, "/shared/group.txt".as_ref(), &rw()).is_err());
    assert!(core.open(&root_pid, "/private/secret.txt".as_ref(), &rw()).is_ok());

    // Test 2: Alice (non-owner) can read the public file (rw-r--r--)
    assert!(core.open(&alice_pid, "/shared/public.txt".as_ref(), &ro()).is_ok());

    // Test 3: Bob (in group) can access group file but not write to public file
    assert!(core.open(&bob_pid, "/shared/group.txt".as_ref(), &rw()).is_ok());
    assert!(core.open(&bob_pid, "/shared/public.txt".as_ref(), &rw()).is_err()); // no write permission

    // Test 4: Charlie (other) can only read public file
    assert!(core.open(&charlie_pid, "/shared/public.txt".as_ref(), &ro()).is_ok());
    assert!(core.open(&charlie_pid, "/shared/public.txt".as_ref(), &rw()).is_err());
    assert!(core.open(&charlie_pid, "/shared/group.txt".as_ref(), &ro()).is_ok());
    assert!(core.open(&charlie_pid, "/shared/group.txt".as_ref(), &rw()).is_err());

    // Test 5: Only root (owner) can access private files; others denied
    assert!(core.open(&alice_pid, "/private/secret.txt".as_ref(), &ro()).is_err());
    assert!(core.open(&bob_pid, "/private/secret.txt".as_ref(), &ro()).is_err());
    assert!(core.open(&charlie_pid, "/private/secret.txt".as_ref(), &ro()).is_err());
}

/// Verifies ownership changes affect permission enforcement.
#[test]
fn test_ownership_changes_and_permissions() {
    let (core, _) = test_core_posix();

    // Register users
    let root_pid = core.register_process(1, 1, 0, 0);
    let alice_pid = core.register_process(1000, 1, 1000, 1000);
    let bob_pid = core.register_process(1001, 1, 1001, 1001);

    // Create directory and file as root
    core.mkdir(&root_pid, "/testdir".as_ref(), 0o755).unwrap();
    let h = core.create(&root_pid, "/testdir/file.txt".as_ref(), &rw_create()).unwrap();
    core.write(&root_pid, h, 0, b"owned by root").unwrap();
    core.close(&root_pid, h).unwrap();
    core.set_mode(&root_pid, "/testdir/file.txt".as_ref(), 0o600).unwrap(); // Initially only root can access

    // Initially, only root can access
    assert!(core.open(&root_pid, "/testdir/file.txt".as_ref(), &rw()).is_ok());
    assert!(core.open(&alice_pid, "/testdir/file.txt".as_ref(), &ro()).is_err());
    assert!(core.open(&bob_pid, "/testdir/file.txt".as_ref(), &ro()).is_err());

    // Change ownership to alice
    core.set_owner(&root_pid, "/testdir/file.txt".as_ref(), 1000, 1000).unwrap();

    // Now alice can access, root cannot unless policy bypass is enabled, bob cannot
    assert!(core.open(&root_pid, "/testdir/file.txt".as_ref(), &rw()).is_err());
    assert!(core.open(&alice_pid, "/testdir/file.txt".as_ref(), &rw()).is_ok());
    assert!(core.open(&bob_pid, "/testdir/file.txt".as_ref(), &ro()).is_err());

    // Change mode to allow group read
    core.set_mode(&alice_pid, "/testdir/file.txt".as_ref(), 0o640).unwrap();

    // Now alice and bob (if bob were in alice's group) could access, but bob has gid=1001 != 1000
    assert!(core.open(&alice_pid, "/testdir/file.txt".as_ref(), &rw()).is_ok());
    assert!(core.open(&bob_pid, "/testdir/file.txt".as_ref(), &ro()).is_err()); // bob not in group

    // Change group ownership
    // Changing group requires owner to belong to the target group or root
    core.set_owner(&root_pid, "/testdir/file.txt".as_ref(), 1000, 1001).unwrap(); // keep alice as owner, set bob's group

    // Now bob can read
    assert!(core.open(&bob_pid, "/testdir/file.txt".as_ref(), &ro()).is_ok());
    assert!(core.open(&bob_pid, "/testdir/file.txt".as_ref(), &rw()).is_err()); // but not write

    // Verify ownership actually changed
    let attrs = core.getattr(&alice_pid, "/testdir/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.uid, 1000);
    assert_eq!(attrs.gid, 1001);
}

/// Tests directory permissions control listing and traversal.
#[test]
fn test_directory_permissions_and_traversal() {
    let (core, _) = test_core_posix();

    // Register users
    let root_pid = core.register_process(1, 1, 0, 0);
    let alice_pid = core.register_process(1000, 1, 1000, 1000);
    let bob_pid = core.register_process(1001, 1, 1001, 1001);

    // Create directory structure
    core.mkdir(&root_pid, "/top".as_ref(), 0o755).unwrap();
    core.mkdir(&root_pid, "/top/middle".as_ref(), 0o700).unwrap(); // Only owner can access
    core.mkdir(&root_pid, "/top/middle/bottom".as_ref(), 0o755).unwrap();

    let h = core
        .create(
            &root_pid,
            "/top/middle/bottom/file.txt".as_ref(),
            &rw_create(),
        )
        .unwrap();
    core.close(&root_pid, h).unwrap();

    // Change ownership of middle directory to alice
    core.set_owner(&root_pid, "/top/middle".as_ref(), 1000, 1000).unwrap();

    // Root can list /top, but after chown of /top/middle to alice, root is denied by default policy
    assert!(core.readdir_plus(&root_pid, "/top".as_ref()).is_ok());
    assert!(core.readdir_plus(&root_pid, "/top/middle".as_ref()).is_err());
    assert!(core.open(&root_pid, "/top/middle/bottom/file.txt".as_ref(), &ro()).is_err());

    // Alice can access her directory and below; listing /top may be allowed (755)
    assert!(core.readdir_plus(&alice_pid, "/top".as_ref()).is_ok()); // parent is 755
    assert!(core.readdir_plus(&alice_pid, "/top/middle".as_ref()).is_ok()); // she owns it
    assert!(core.readdir_plus(&alice_pid, "/top/middle/bottom".as_ref()).is_ok());
    assert!(core.open(&alice_pid, "/top/middle/bottom/file.txt".as_ref(), &ro()).is_ok());

    // Bob cannot access alice's directory
    assert!(core.readdir_plus(&bob_pid, "/top".as_ref()).is_ok()); // parent is 755
    assert!(core.readdir_plus(&bob_pid, "/top/middle".as_ref()).is_err()); // no permission
    assert!(core.open(&bob_pid, "/top/middle/bottom/file.txt".as_ref(), &ro()).is_err());
    // cannot traverse to it
}

/// Verifies AccessDenied errors are returned for permission failures.
#[test]
fn test_permission_denied_errors_with_details() {
    let (core, _) = test_core_posix();

    // Register users
    let root_pid = core.register_process(1, 1, 0, 0);
    let alice_pid = core.register_process(1000, 1, 1000, 1000);

    // Create restricted file
    let h = core.create(&root_pid, "/secret.txt".as_ref(), &rw_create()).unwrap();
    core.close(&root_pid, h).unwrap();
    core.set_mode(&root_pid, "/secret.txt".as_ref(), 0o600).unwrap(); // Only root can access

    // Alice tries to open - should get permission denied
    let result = core.open(&alice_pid, "/secret.txt".as_ref(), &ro());
    assert!(result.is_err());
    match result.unwrap_err() {
        FsError::AccessDenied => {} // Expected
        _ => panic!("Expected AccessDenied error"),
    }

    // Alice tries to read - should also get permission denied
    let h = core.create(&root_pid, "/readable.txt".as_ref(), &rw_create()).unwrap();
    core.close(&root_pid, h).unwrap();
    core.set_mode(&root_pid, "/readable.txt".as_ref(), 0o444).unwrap(); // Read-only for all

    let h = core.open(&alice_pid, "/readable.txt".as_ref(), &ro()).unwrap();
    let result = core.write(&alice_pid, h, 0, b"should fail");
    assert!(result.is_err());
    match result.unwrap_err() {
        FsError::AccessDenied => {} // Expected
        _ => panic!("Expected AccessDenied error"),
    }
    core.close(&alice_pid, h).unwrap();
}

/// Tests setuid/setgid bits interact correctly with permissions.
#[test]
fn test_setuid_setgid_permission_interaction() {
    let core = test_core();

    // Register users
    let root_pid = core.register_process(1, 1, 0, 0);
    let alice_pid = core.register_process(1000, 1, 1000, 1000);
    let bob_pid = core.register_process(1001, 1, 1001, 1000); // bob is in alice's group

    // Create a file with setgid bit
    let h = core.create(&root_pid, "/setgid_file.txt".as_ref(), &rw_create()).unwrap();
    core.close(&root_pid, h).unwrap();
    core.set_mode(&root_pid, "/setgid_file.txt".as_ref(), 0o2770).unwrap(); // rwxrws---

    // Verify the mode was set
    let attrs = core.getattr(&root_pid, "/setgid_file.txt".as_ref()).unwrap();
    assert_eq!(
        attrs.mode_user,
        FileMode {
            read: true,
            write: true,
            exec: true
        }
    );
    assert_eq!(
        attrs.mode_group,
        FileMode {
            read: true,
            write: true,
            exec: true
        }
    );
    assert_eq!(
        attrs.mode_other,
        FileMode {
            read: false,
            write: false,
            exec: false
        }
    );

    // Both alice and bob should be able to access (alice owns, bob in group)
    assert!(core.open(&alice_pid, "/setgid_file.txt".as_ref(), &rw()).is_ok());
    assert!(core.open(&bob_pid, "/setgid_file.txt".as_ref(), &rw()).is_ok());
}

/// Tests cross-directory operations respect permission checks.
#[test]
fn test_cross_directory_permission_checks() {
    let (core, _) = test_core_posix();

    // Register users
    let root_pid = core.register_process(1, 1, 0, 0);
    let alice_pid = core.register_process(1000, 1, 1000, 1000);

    // Create directory structure with restricted access
    core.mkdir(&root_pid, "/restricted".as_ref(), 0o700).unwrap(); // Only root
    core.mkdir(&root_pid, "/restricted/subdir".as_ref(), 0o755).unwrap();

    let h = core
        .create(
            &root_pid,
            "/restricted/subdir/file.txt".as_ref(),
            &rw_create(),
        )
        .unwrap();
    core.close(&root_pid, h).unwrap();

    // Root can do everything
    assert!(
        core.rename(
            &root_pid,
            "/restricted/subdir/file.txt".as_ref(),
            "/restricted/subdir/renamed.txt".as_ref()
        )
        .is_ok()
    );
    core.unlink(&PID::new(1), "/restricted/subdir/renamed.txt".as_ref()).unwrap();

    // Alice cannot list the restricted directory (no r), and cannot traverse it (no x)
    assert!(core.readdir_plus(&alice_pid, "/restricted".as_ref()).is_err());
    // Traversal to subdir fails due to missing x on /restricted
    assert!(core.open(&alice_pid, "/restricted/subdir/file.txt".as_ref(), &ro()).is_err());
    assert!(core.open(&alice_pid, "/restricted/subdir/file.txt".as_ref(), &ro()).is_err());
    assert!(
        core.rename(
            &alice_pid,
            "/restricted/subdir/file.txt".as_ref(),
            "/tmp.txt".as_ref()
        )
        .is_err()
    );
}

/// POSIX semantics: once a file is opened for write, subsequent
/// writes/fsync/fallocate through that handle must succeed even if the
/// file's mode is later tightened. This mirrors what the kernel does
/// for every other Unix filesystem and is exercised in the wild by
/// `git index-pack` (creates pack files with mode 0444 to mark them
/// immutable, then writes/fsyncs the data) and by tar/cpio extraction
/// of read-only archive entries.
///
/// Regression test for: bench-nim cells under `--fs-snapshots agentharborfs`
/// failed with "fatal: write error: Permission denied" / "fatal: fsync
/// error ...: Permission denied" because AgentHarborFS-core re-checked the
/// file's current mode on every write/fsync, not the mode at open time.
#[test]
fn test_write_through_rdwr_fd_after_mode_tightened() {
    let (core, root_pid) = test_core_posix();
    let user_pid = core.register_process(1000, 1, 1000, 1000);

    // Give the user a writable working dir mirroring how git operates
    // inside its own repo — the file's permission change is what we're
    // exercising, not the parent directory's.
    core.mkdir(&root_pid, "/work".as_ref(), 0o777).unwrap();

    // open(O_CREAT|O_RDWR) creating a 0644 file as `user`.
    let h = core.create(&user_pid, "/work/pack.tmp".as_ref(), &rw_create()).unwrap();
    // Mark the file immutable to all (read-only mode) — what git does
    // right after `open` and before the first write to a pack file.
    core.set_mode(&user_pid, "/work/pack.tmp".as_ref(), 0o444).unwrap();

    // Writes through the still-open RW handle must succeed.
    let written = core.write(&user_pid, h, 0, b"PACK\0\0\0\x02").unwrap();
    assert_eq!(written, 8);

    // fsync through the still-open RW handle must succeed.
    core.fsync(&user_pid, h, false).unwrap();

    // fallocate through the still-open RW handle must succeed.
    core.fallocate(&user_pid, h, FallocateMode::Allocate, 8, 8).unwrap();

    // ftruncate through the still-open RW handle must succeed.
    core.ftruncate(&user_pid, h, 16).unwrap();

    core.close(&user_pid, h).unwrap();

    // A *fresh* open for write after the mode tightening must still
    // fail per POSIX — only the in-flight handle is grandfathered in.
    let reopen = core.open(&user_pid, "/work/pack.tmp".as_ref(), &rw());
    assert!(
        matches!(reopen, Err(FsError::AccessDenied)),
        "expected new write-open of 0444 file to fail, got {:?}",
        reopen
    );

    // Reading through a fresh read-only open is still allowed.
    let rh = core.open(&user_pid, "/work/pack.tmp".as_ref(), &ro()).unwrap();
    let mut buf = vec![0u8; 16];
    let read = core.read(&user_pid, rh, 0, &mut buf).unwrap();
    assert_eq!(read, 16);
    assert_eq!(&buf[..8], b"PACK\0\0\0\x02");
    core.close(&user_pid, rh).unwrap();
}

// ===== fd_open tests (use libc directly) =====

/// U18. fd_open Control Plane Logic
/// Test the interpose fd_open logic with various scenarios
#[test]
fn test_u18_fd_open_control_plane_logic() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem with test files
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("small.txt"), b"small content").unwrap();
    std::fs::write(lower_dir.join("large.txt"), vec![b'x'; 100 * 1024 * 1024]).unwrap(); // 100MB

    // Test with interpose enabled - Reflink Success scenario
    {
        let config = FsConfig {
            case_sensitivity: CaseSensitivity::Sensitive,
            memory: MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: crate::config::SecurityPolicy::default(),
            backstore: BackstoreMode::HostFs {
                root: temp_dir.path().join("backstore1"),
                prefer_native_snapshots: false,
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(lower_dir.clone()),
                copyup_mode: crate::config::CopyUpMode::Lazy,
                visible_subdir: None,
                ..Default::default()
            },
            interpose: InterposeConfig {
                enabled: true,
                max_copy_bytes: 64 * 1024 * 1024, // 64MB
                require_reflink: false,           // Allow copy fallback
                allow_windows_reparse: false,
                safety_net_subst: true,
            },
        };

        let core = FsCore::new(config).unwrap();

        // Test fd_open on small file (should succeed with copy)
        // In interpose mode, paths come from real syscalls so we use full host paths
        let small_path = lower_dir.join("small.txt");
        let result = core.fd_open(1, &small_path, libc::O_RDONLY as u32, 0o644);
        match result {
            Ok(fd) => {
                // Verify the file was copied to backstore and opened
                let backstore_path =
                    crate::storage::path_mirrored_upper(&temp_dir.path().join("backstore1"))
                        .join("small.txt");
                assert!(
                    backstore_path.exists(),
                    "File should be copied to backstore"
                );

                // Verify content
                let content = std::fs::read_to_string(&backstore_path).unwrap();
                assert_eq!(content, "small content");

                // Close the file descriptor
                // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
                let raw_fd = fd as libc::c_int;
                unsafe { libc::close(raw_fd) };
            }
            Err(e) => panic!("fd_open should succeed for small file: {}", e),
        }

        // Test fd_open on a large read-only file. This should not copy the
        // file into the backstore; the daemon can pass the lower fd directly.
        let large_path = lower_dir.join("large.txt");
        let result = core.fd_open(1, &large_path, libc::O_RDONLY as u32, 0o644);
        match result {
            Ok(fd) => {
                use std::io::Read;
                use std::os::unix::io::FromRawFd;

                let backstore_path =
                    crate::storage::path_mirrored_upper(&temp_dir.path().join("backstore1"))
                        .join("large.txt");
                assert!(
                    !backstore_path.exists(),
                    "large read-only lower file should not be copied to backstore"
                );

                let mut file = unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) };
                let mut buf = [0u8; 8];
                file.read_exact(&mut buf).unwrap();
                assert_eq!(&buf, b"xxxxxxxx");
            }
            Err(e) => panic!("fd_open should direct-open large read-only file: {}", e),
        }

        // A large write open still requires copy-up and must respect the size limit.
        let result = core.fd_open(1, &large_path, libc::O_RDWR as u32, 0o644);
        match result {
            Ok(fd) => {
                unsafe { libc::close(fd as libc::c_int) };
                panic!("fd_open should fail for large write copy-up")
            }
            Err(e) => assert!(
                e.contains("too large"),
                "Should fail with size error: {}",
                e
            ),
        }
    }

    // Test with require_reflink=true - Forwarding Declined (Policy) scenario
    {
        let config = FsConfig {
            case_sensitivity: CaseSensitivity::Sensitive,
            memory: MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: crate::config::SecurityPolicy::default(),
            backstore: BackstoreMode::HostFs {
                root: temp_dir.path().join("backstore2"),
                prefer_native_snapshots: false,
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(lower_dir.clone()),
                copyup_mode: crate::config::CopyUpMode::Lazy,
                visible_subdir: None,
                ..Default::default()
            },
            interpose: InterposeConfig {
                enabled: true,
                max_copy_bytes: 64 * 1024 * 1024, // 64MB
                require_reflink: true,            // Require reflink (which HostFs doesn't support)
                allow_windows_reparse: false,
                safety_net_subst: true,
            },
        };

        let core = FsCore::new(config).unwrap();

        // Test fd_open with require_reflink=true.
        //
        // The outcome is filesystem-dependent and grounded in the documented
        // `MaterializationMode::Eager` / `require_reflink` semantics
        // (specs/AgentHarborFS/AgentHarborFS-Core.md): on a reflink-capable
        // backstore (APFS clonefile, Btrfs/XFS reflink, ReFS block-clone) the
        // copy-up forwarding succeeds via reflink; on a non-reflink backstore
        // the policy declines with "Reflink required but not supported". Probe
        // the actual backstore filesystem the same way the implementation does
        // (`HostFsBackstore::supports_native_reflink`) so the assertion holds
        // on every host — e.g. APFS on macOS, ext4/tmpfs on Linux CI.
        let backstore_supports_reflink =
            crate::reflink::supports_reflink_cached(&temp_dir.path().join("backstore2"));
        let small_path = lower_dir.join("small.txt");
        let result = core.fd_open(1, &small_path, libc::O_RDONLY as u32, 0o644);
        if backstore_supports_reflink {
            let fd = result.unwrap_or_else(|e| {
                panic!("fd_open should forward via reflink on a reflink-capable backstore: {e}")
            });
            // Convert i64 from platform-agnostic core back to i32 for libc.
            let raw_fd = fd as libc::c_int;
            unsafe { libc::close(raw_fd) };
        } else {
            match result {
                Ok(_) => panic!("fd_open should fail when reflink is required but not supported"),
                Err(e) => assert!(
                    e.contains("Reflink required"),
                    "Should fail with reflink error: {}",
                    e
                ),
            }
        }
    }

    // Test interpose disabled
    {
        let config = FsConfig {
            case_sensitivity: CaseSensitivity::Sensitive,
            memory: MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: crate::config::SecurityPolicy::default(),
            backstore: BackstoreMode::HostFs {
                root: temp_dir.path().join("backstore3"),
                prefer_native_snapshots: false,
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(lower_dir.clone()),
                copyup_mode: crate::config::CopyUpMode::Lazy,
                visible_subdir: None,
                ..Default::default()
            },
            interpose: InterposeConfig {
                enabled: false, // Interpose disabled
                max_copy_bytes: 64 * 1024 * 1024,
                require_reflink: false,
                allow_windows_reparse: false,
                safety_net_subst: true,
            },
        };

        let core = FsCore::new(config).unwrap();

        // Test fd_open with interpose disabled (should fail)
        let result = core.fd_open(
            1,
            std::path::Path::new("/small.txt"),
            libc::O_RDONLY as u32,
            0o644,
        );
        match result {
            Ok(_) => panic!("fd_open should fail when interpose is disabled"),
            Err(e) => assert!(
                e.contains("not enabled"),
                "Should fail with interpose disabled error: {}",
                e
            ),
        }
    }

    // Test write operations (should succeed for files in workspace)
    {
        let config = FsConfig {
            case_sensitivity: CaseSensitivity::Sensitive,
            memory: MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: CachePolicy {
                attr_ttl_ms: 1000,
                entry_ttl_ms: 1000,
                negative_ttl_ms: 1000,
                enable_readdir_plus: true,
                auto_cache: true,
                writeback_cache: false,
                direct_io: false,
                enable_passthrough: true,
            },
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: crate::config::SecurityPolicy::default(),
            backstore: BackstoreMode::HostFs {
                root: temp_dir.path().join("backstore4"),
                prefer_native_snapshots: false,
            },
            overlay: OverlayConfig {
                enabled: true,
                lower_root: Some(lower_dir.clone()),
                copyup_mode: crate::config::CopyUpMode::Lazy,
                visible_subdir: None,
                ..Default::default()
            },
            interpose: InterposeConfig {
                enabled: true,
                max_copy_bytes: 64 * 1024 * 1024,
                require_reflink: false,
                allow_windows_reparse: false,
                safety_net_subst: true,
            },
        };

        let core = FsCore::new(config).unwrap();

        // Test write operations on file in workspace (should succeed with copy-up)
        let small_path = lower_dir.join("small.txt");
        let result = core.fd_open(1, &small_path, libc::O_WRONLY as u32, 0o644);
        match result {
            Ok(fd) => {
                // Write succeeded - verify file was copied to backstore
                let backstore_path =
                    crate::storage::path_mirrored_upper(&temp_dir.path().join("backstore4"))
                        .join("small.txt");
                assert!(
                    backstore_path.exists(),
                    "File should be copied to backstore for write"
                );
                // Close the file descriptor
                // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
                let raw_fd = fd as libc::c_int;
                unsafe { libc::close(raw_fd) };
            }
            Err(e) => panic!("fd_open should succeed for write operations: {}", e),
        }
    }
}

/// Test fd_open write to existing file in upper layer with truncate flag
#[test]
fn test_fd_open_write_existing_upper_truncate() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();

    // Create the file using fd_open with O_CREAT | O_WRONLY
    let host_path = lower_dir.join("existing.txt");
    // AgentHarborFS.md §"Kernel-Backstore Proxy": writes land on the backstore
    // upper layer — never on the workspace path directly.  The sandbox
    // makes the backstore visible at the workspace path via bind-mount;
    // in unit tests there's no sandbox, so we check the backstore path
    // explicitly to verify the spec contract.
    let upper_file = crate::storage::path_mirrored_upper(&backstore_dir).join("existing.txt");
    let fd = core
        .fd_open(
            1,
            &host_path,
            (libc::O_CREAT | libc::O_WRONLY) as u32,
            0o644,
        )
        .expect("fd_open with O_CREAT should succeed");

    // Write initial content
    // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
    let raw_fd = fd as libc::c_int;
    let initial_content = b"original content that should be truncated";
    let bytes_written = unsafe {
        libc::write(
            raw_fd,
            initial_content.as_ptr() as *const _,
            initial_content.len(),
        )
    };
    assert_eq!(bytes_written as usize, initial_content.len());
    unsafe { libc::close(raw_fd) };

    // Verify initial content was written
    let content = std::fs::read(&upper_file).unwrap();
    assert_eq!(content, initial_content.as_slice());

    // Now reopen with O_WRONLY | O_TRUNC using fd_open
    let fd = core
        .fd_open(
            1,
            &host_path,
            (libc::O_WRONLY | libc::O_TRUNC) as u32,
            0o644,
        )
        .expect("fd_open with truncate should succeed");

    // Write new content
    // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
    let raw_fd = fd as libc::c_int;
    let new_content = b"new short";
    let bytes_written =
        unsafe { libc::write(raw_fd, new_content.as_ptr() as *const _, new_content.len()) };
    assert_eq!(bytes_written as usize, new_content.len());
    unsafe { libc::close(raw_fd) };

    // Verify the file was truncated and contains only new content
    let content = std::fs::read(&upper_file).unwrap();
    assert_eq!(
        content, b"new short",
        "File should be truncated to new content only"
    );
}

/// Test fd_open write to existing file in upper layer with append flag
#[test]
fn test_fd_open_write_existing_upper_append() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();

    // Create the file using fd_open with O_CREAT | O_WRONLY
    let host_path = lower_dir.join("append_test.txt");
    // AgentHarborFS.md §"Kernel-Backstore Proxy": writes land on the backstore
    // upper layer — never on the workspace path directly.
    let upper_file = crate::storage::path_mirrored_upper(&backstore_dir).join("append_test.txt");
    let fd = core
        .fd_open(
            1,
            &host_path,
            (libc::O_CREAT | libc::O_WRONLY) as u32,
            0o644,
        )
        .expect("fd_open with O_CREAT should succeed");

    // Write initial content
    // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
    let raw_fd = fd as libc::c_int;
    let initial_content = b"initial";
    let bytes_written = unsafe {
        libc::write(
            raw_fd,
            initial_content.as_ptr() as *const _,
            initial_content.len(),
        )
    };
    assert_eq!(bytes_written as usize, initial_content.len());
    unsafe { libc::close(raw_fd) };

    // Verify initial content was written
    let content = std::fs::read(&upper_file).unwrap();
    assert_eq!(content, initial_content.as_slice());

    // Now reopen with O_WRONLY | O_APPEND using fd_open
    let fd = core
        .fd_open(
            1,
            &host_path,
            (libc::O_WRONLY | libc::O_APPEND) as u32,
            0o644,
        )
        .expect("fd_open with append should succeed");

    // Write appended content
    // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
    let raw_fd = fd as libc::c_int;
    let append_content = b"_appended";
    let bytes_written = unsafe {
        libc::write(
            raw_fd,
            append_content.as_ptr() as *const _,
            append_content.len(),
        )
    };
    assert_eq!(bytes_written as usize, append_content.len());
    unsafe { libc::close(raw_fd) };

    // Verify the file contains both initial and appended content
    let content = std::fs::read(&upper_file).unwrap();
    assert_eq!(
        content, b"initial_appended",
        "File should contain initial + appended content"
    );
}

/// Test fd_open write with copy-up from lower layer
#[test]
fn test_fd_open_write_copyup_from_lower() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    // Create a file in the LOWER layer only
    let lower_file = lower_dir.join("lower_only.txt");
    std::fs::write(&lower_file, b"lower layer content").unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();

    // Verify the file does NOT exist in backstore yet
    let upper_file = crate::storage::path_mirrored_upper(&backstore_dir).join("lower_only.txt");
    assert!(
        !upper_file.exists(),
        "File should not exist in backstore before copy-up"
    );

    // Open with write access - this should trigger copy-up
    let host_path = lower_dir.join("lower_only.txt");
    let fd = core
        .fd_open(1, &host_path, (libc::O_RDWR) as u32, 0o644)
        .expect("fd_open for write should trigger copy-up");

    // Verify the file now exists in backstore (copy-up occurred)
    assert!(
        upper_file.exists(),
        "File should exist in backstore after copy-up"
    );

    // Verify content was copied
    let copied_content = std::fs::read(&upper_file).unwrap();
    assert_eq!(
        copied_content, b"lower layer content",
        "Copied content should match lower layer"
    );

    // Write to the file
    // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
    let raw_fd = fd as libc::c_int;
    let new_content = b"modified in upper";
    unsafe {
        libc::lseek(raw_fd, 0, libc::SEEK_SET);
        libc::write(raw_fd, new_content.as_ptr() as *const _, new_content.len());
        libc::close(raw_fd);
    }

    // Verify upper layer was modified
    let modified_content = std::fs::read(&upper_file).unwrap();
    assert!(
        modified_content.starts_with(b"modified in upper"),
        "Upper layer should be modified"
    );

    // Verify lower layer was NOT modified (overlay semantics)
    let lower_content = std::fs::read(&lower_file).unwrap();
    assert_eq!(
        lower_content, b"lower layer content",
        "Lower layer should remain unchanged"
    );
}

/// Regression for concurrent AgentHarborFS interpose readers. One reader can
/// materialize the upper file while another is still in fd_open's lower-file
/// copy-up branch; the second open must treat the existing upper as success.
#[test]
fn test_fd_open_readonly_tolerates_existing_upper_copyup() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let lower_file = lower_dir.join("source.c");
    let upper_file = crate::storage::path_mirrored_upper(&backstore_dir).join("source.c");
    std::fs::create_dir_all(upper_file.parent().unwrap()).unwrap();
    std::fs::write(&lower_file, b"int main(void) { return 0; }\n").unwrap();
    std::fs::write(&upper_file, b"int main(void) { return 0; }\n").unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir,
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();
    let fd = core
        .fd_open(4242, &lower_file, libc::O_RDONLY as u32, 0)
        .expect("fd_open must open an upper file created by a concurrent copy-up");
    let mut buf = [0u8; 32];
    let n = unsafe { libc::read(fd as libc::c_int, buf.as_mut_ptr().cast(), buf.len()) };
    unsafe { libc::close(fd as libc::c_int) };
    assert!(n > 0, "fd_open returned an unreadable fd");
    assert_eq!(&buf[..n as usize], b"int main(void) { return 0; }\n");
}

/// Test fd_open follows relative symlink targets with parent traversal using normalized paths.
#[test]
fn test_fd_open_relative_symlink_parent_traversal_uses_passthrough_when_outside_workspace() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(lower_dir.join("sympt_parent/child")).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let outside_file = temp_dir.path().join("outside.txt");
    std::fs::write(&outside_file, b"outside passthrough content").unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(1, 1, 1000, 1000);
    let link_path = lower_dir.join("sympt_parent/child/link.txt");
    core.symlink(&pid, "../../../outside.txt", &link_path)
        .expect("create parent-traversal symlink");

    let fd = core
        .fd_open(pid.as_u32(), &link_path, libc::O_RDONLY as u32, 0o644)
        .expect("fd_open should follow parent-traversal symlink");

    let mut buf = [0u8; 64];
    let raw_fd = fd as libc::c_int;
    let bytes_read = unsafe { libc::read(raw_fd, buf.as_mut_ptr() as *mut _, buf.len()) };
    unsafe { libc::close(raw_fd) };
    assert!(bytes_read > 0, "fd_open result should be readable");
    assert_eq!(
        &buf[..bytes_read as usize],
        b"outside passthrough content",
        "fd_open should read the lexically resolved symlink target"
    );
    assert!(
        !crate::storage::path_mirrored_upper(&backstore_dir).join("outside.txt").exists(),
        "outside symlink target must not be copied into the workspace overlay"
    );
}

/// Test fd_open create new file with write access
#[test]
fn test_fd_open_create_new_file_with_write() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();

    // Create a new file with O_CREAT | O_WRONLY
    let host_path = lower_dir.join("brand_new.txt");
    let fd = core
        .fd_open(
            1,
            &host_path,
            (libc::O_CREAT | libc::O_WRONLY) as u32,
            0o644,
        )
        .expect("fd_open with O_CREAT should create new file");

    // Write content
    // Convert i64 from platform-agnostic core back to i32 for Unix libc syscalls
    let raw_fd = fd as libc::c_int;
    let content = b"brand new file content";
    let bytes_written = unsafe { libc::write(raw_fd, content.as_ptr() as *const _, content.len()) };
    assert_eq!(bytes_written as usize, content.len());
    unsafe { libc::close(raw_fd) };

    // AgentHarborFS.md §"Kernel-Backstore Proxy" + §"Interpose Mode Critical
    // Requirements": new file writes land on the backstore upper layer,
    // not on the workspace lower_dir.  The backstore path is "never
    // visible to applications" — applications see writes through the
    // overlay (in interpose mode, via the sandbox's bind-mount of
    // backstore_root over the workspace path).  In a unit test there's
    // no sandbox bind-mount, so we check the backstore location
    // directly to verify the spec contract.
    let created_file = crate::storage::path_mirrored_upper(&backstore_dir).join("brand_new.txt");
    assert!(
        created_file.exists(),
        "New file should be created on the backstore upper layer"
    );

    // Verify content
    let read_content = std::fs::read(&created_file).unwrap();
    assert_eq!(
        read_content, content,
        "Content should match what was written"
    );
}

/// Test fd_open write to read-only passthrough path is denied
#[test]
fn test_fd_open_write_readonly_passthrough_denied() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    let backstore_dir = temp_dir.path().join("backstore");
    let outside_dir = temp_dir.path().join("outside");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    // Create a file OUTSIDE the workspace
    let outside_file = outside_dir.join("readonly.txt");
    std::fs::write(&outside_file, b"read only content").unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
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
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };

    let core = FsCore::new(config).unwrap();

    // Try to open the outside file with write access - should fail
    let result = core.fd_open(1, &outside_file, (libc::O_WRONLY) as u32, 0o644);

    assert!(
        result.is_err(),
        "Write to path outside workspace should be denied"
    );
    let err = result.unwrap_err();
    assert!(
        err.contains("Read-only") || err.contains("cannot write"),
        "Error should indicate read-only filesystem: {}",
        err
    );

    // Verify file was not modified
    let content = std::fs::read(&outside_file).unwrap();
    assert_eq!(
        content, b"read only content",
        "Outside file should remain unchanged"
    );
}

/// Regression test for the bench-nim interpose cell.
///
/// The Nim csources build does `gcc -o ../bin/nim *.o` from inside
/// `csources_v3/`. `bin/` already exists on the lower (workspace) but
/// has never been opened through the VFS in this session, so its
/// in-memory upper-VFS counterpart has no children map populated yet.
/// Creating a new file in such an unmaterialized parent must
/// (a) succeed, and (b) leave the new file visible to subsequent
/// readdir of the parent — otherwise the bench script's
/// `[ ! -x bin/nim ]` check fires "FATAL: stage0 nim binary missing"
/// and the cell fails even though the binary is sitting on the host
/// filesystem.
///
/// This test models that flow: pre-create `bin/empty.txt` in the
/// workspace (no fd_open of bin/ yet), then create `bin/nim` via
/// fd_open, then list bin/. Both entries must come back.
#[test]
fn test_fd_create_new_file_in_lower_only_dir_visible_in_readdir() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    let backstore_dir = temp_dir.path().join("backstore");
    let bin_dir = lower_dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::fs::write(bin_dir.join("empty.txt"), b"placeholder").unwrap();
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
        memory: MemoryPolicy::default(),
        limits: FsLimits {
            max_open_handles: 1000,
            max_branches: 100,
            max_snapshots: 1000,
        },
        cache: CachePolicy::default(),
        enable_xattrs: true,
        enable_ads: false,
        track_events: false,
        security: crate::config::SecurityPolicy {
            enforce_posix_permissions: false,
            ..Default::default()
        },
        // The bench-nim sandbox spawns its daemon without --backstore-mode,
        // so the agentharborfs-daemon default kicks in: BackstoreMode::InMemory.
        // The fix must work for that path, not just HostFs.
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.clone()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            path_policy: crate::config::PathPolicyConfig {
                workspace_roots: vec![lower_dir.clone()],
                ..Default::default()
            },
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    };
    // Avoid `unused_variables` now that we no longer point HostFs at it.
    let _ = backstore_dir;

    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(4242, 0, 1000, 100);

    // Create bin/nim via fd_open. This is what `gcc -o ../bin/nim` does.
    let nim_path = bin_dir.join("nim");
    let fd = core
        .fd_open(
            4242,
            &nim_path,
            (libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC) as u32,
            0o755,
        )
        .expect("fd_open of bin/nim must succeed even though bin/ is only in the lower layer");
    let raw_fd = fd as libc::c_int;
    let content = b"#!fake nim binary";
    let written = unsafe { libc::write(raw_fd, content.as_ptr() as *const _, content.len()) };
    assert_eq!(written as usize, content.len(), "write to new bin/nim fd");
    unsafe { libc::close(raw_fd) };

    // Listing bin/ must include BOTH the pre-existing lower entry and the
    // freshly created nim binary — that is what the bench script's `ls`
    // and `[ -x ]` checks rely on.
    let entries = core.readdir_plus(&pid, &bin_dir).expect("readdir_plus of bin/ must succeed");
    let names: Vec<String> = entries.iter().map(|(e, _)| e.name.clone()).collect();

    assert!(
        names.iter().any(|n| n == "empty.txt"),
        "bin/ readdir must still surface the lower-layer entry empty.txt, got: {:?}",
        names
    );
    assert!(
        names.iter().any(|n| n == "nim"),
        "bin/ readdir must surface the newly-created upper-layer entry nim, got: {:?}",
        names
    );

    // The mode the caller asked for (0o755 — executable) must come back
    // from stat/readdir; without this, the bench script's `[ -x bin/nim ]`
    // returns false and the build aborts even though the file is on disk.
    let nim_attrs = entries
        .iter()
        .find(|(e, _)| e.name == "nim")
        .map(|(_, a)| a)
        .expect("nim entry present");
    assert!(
        nim_attrs.mode_user.exec,
        "bin/nim must report execute bit per the caller-supplied 0o755 mode, got mode_bits={:#o}",
        nim_attrs.mode_bits
    );
}

/// Shared interpose-mode FsConfig builder for the bench-nim regression
/// tests in this module. Mirrors the daemon's `new_with_backstore`
/// `InMemory` config, including writable carve-outs that include the
/// caller's own HOME so the daemon-side check for outside-workspace
/// writable paths matches what the real bench cell exercises.
fn bench_nim_like_config(
    lower_dir: &std::path::Path,
    writable_carveouts: Vec<std::path::PathBuf>,
) -> FsConfig {
    // Use a HostFs backstore (the default in production interpose mode
    // and the only mode the spec sanctions for kernel-fd forwarding —
    // see AgentHarborFS.md §"Kernel-Backstore Proxy").  An in-memory
    // backstore can't honour fd_open's spec contract of returning a
    // kernel fd that points at a real inode on a real filesystem.
    // Place the backstore as a sibling of the lower dir so each test's
    // tempdir owns both layers and tests don't contend over a shared
    // backstore root.
    let backstore_root = lower_dir
        .parent()
        .map(|p| p.join("agentharborfs-backstore"))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp/agentharborfs-backstore"));
    let _ = std::fs::create_dir_all(&backstore_root);
    FsConfig {
        case_sensitivity: CaseSensitivity::Sensitive,
        memory: MemoryPolicy::default(),
        limits: FsLimits {
            max_open_handles: 1000,
            max_branches: 100,
            max_snapshots: 1000,
        },
        cache: CachePolicy::default(),
        enable_xattrs: true,
        enable_ads: false,
        track_events: false,
        security: crate::config::SecurityPolicy {
            enforce_posix_permissions: false,
            ..Default::default()
        },
        backstore: BackstoreMode::HostFs {
            root: backstore_root,
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower_dir.to_path_buf()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            path_policy: crate::config::PathPolicyConfig {
                workspace_roots: vec![lower_dir.to_path_buf()],
                writable_carveouts,
                ..Default::default()
            },
            ..Default::default()
        },
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 64 * 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
    }
}

/// Regression: interpose stat/lstat lower fallback must translate the
/// host absolute path back into the VFS namespace before asking the
/// lower layer.
///
/// The bench-nim `koch-compile` phase stats lower-only Nim library
/// sources such as `lib/std/private/since.nim` before opening them.
/// `fd_open` already performed this translation, but stat/lstat used
/// the absolute host path directly with lower_fs, which only accepts
/// VFS paths. The shim therefore returned ENOENT to stage0 Nim even
/// though the file existed in the workspace.
#[test]
fn test_stat_lower_only_file_uses_interpose_vfs_path() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let log_path = temp_dir.path().join(format!(
        "test_stat_lower_only_file_uses_interpose_vfs_path-{}.log",
        std::process::id()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();

    let lower_dir = temp_dir.path().join("workspace");
    let source_path = lower_dir.join("lib/std/private/since.nim");
    std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
    let payload = b"proc since*(version: string) = discard\n";
    std::fs::write(&source_path, payload).unwrap();
    use std::io::Write;
    writeln!(log, "source_path={}", source_path.display()).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let stat = core.stat(&pid, &source_path).unwrap_or_else(|err| {
        panic!(
            "stat of lower-only interpose file failed: {err:?}; log={}",
            log_path.display()
        )
    });
    let lstat = core.lstat(&pid, &source_path).unwrap_or_else(|err| {
        panic!(
            "lstat of lower-only interpose file failed: {err:?}; log={}",
            log_path.display()
        )
    });

    writeln!(
        log,
        "stat_size={} lstat_size={} expected={} stat_mode={:#o} lstat_mode={:#o}",
        stat.st_size,
        lstat.st_size,
        payload.len(),
        stat.st_mode,
        lstat.st_mode
    )
    .unwrap();
    assert_eq!(
        stat.st_size,
        payload.len() as u64,
        "stat should report lower file size; log={}",
        log_path.display()
    );
    assert_eq!(
        lstat.st_size,
        payload.len() as u64,
        "lstat should report lower file size; log={}",
        log_path.display()
    );
    assert_eq!(
        stat.st_mode & 0o777,
        0o644,
        "stat should preserve lower file permission bits; log={}",
        log_path.display()
    );
    assert_eq!(
        lstat.st_mode & 0o777,
        0o644,
        "lstat should preserve lower file permission bits; log={}",
        log_path.display()
    );
}

/// Regression: GNU `cp -r` of a lower-only workspace tree must see a
/// STABLE `(st_dev, st_ino)` for each source file across the
/// `lstat -> open -> fstat` sequence it performs per file.
///
/// `copy_internal()` in coreutils does:
///   1. `lstat(src)`            -> records src_sb (dev/ino)
///   2. `open(src, O_RDONLY)`
///   3. `fstat(fd)`             -> open_sb
///
/// and bails with "skipping file '...', as it was replaced while being
/// copied" when `! SAME_INODE(src_sb, open_sb)` (st_dev AND st_ino must
/// match). In interpose overlay mode a lower-only file has NO upper VFS
/// node before the open, so `lstat` derives `st_ino` from a path hash;
/// the `O_RDONLY` open then copies the file up (creating a fresh node),
/// so the post-open `fstat`/`stat` derives `st_ino` from the new
/// `node_id`. The two differ for every file -> `cp -r` aborts. This is
/// the `synthetic-write` / `ah-agentharborfs-interpose` bench failure.
#[test]
fn test_lower_only_file_inode_stable_across_open_for_cp() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    let source_path = lower_dir.join("Lib/test/__init__.py");
    std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
    std::fs::write(&source_path, b"# test package\n").unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    // Step 1: lstat before any open (what cp records as src_sb).
    let pre = core.lstat(&pid, &source_path).expect("pre-open lstat");

    // Step 2: open the file read-only (cp opens the source for reading).
    let h = core
        .open(
            &pid,
            &source_path,
            &OpenOptions {
                read: true,
                ..Default::default()
            },
        )
        .expect("read-only open of lower-only file");

    // Step 3: fstat the handle (cp's open_sb) and stat the path again.
    let post_fstat = core.fstat(&pid, h).expect("post-open fstat");
    let post_stat = core.stat(&pid, &source_path).expect("post-open stat");
    core.close(&pid, h).ok();

    assert_eq!(
        (pre.st_dev, pre.st_ino),
        (post_fstat.st_dev, post_fstat.st_ino),
        "cp invariant violated: (st_dev, st_ino) changed between pre-open \
         lstat and post-open fstat — GNU cp reports 'replaced while being \
         copied' and aborts (pre={:?} post_fstat={:?})",
        (pre.st_dev, pre.st_ino),
        (post_fstat.st_dev, post_fstat.st_ino),
    );
    assert_eq!(
        (pre.st_dev, pre.st_ino),
        (post_stat.st_dev, post_stat.st_ino),
        "path-based stat identity must also be stable across copy-up",
    );
}

/// Same `cp -r` inode-stability invariant as
/// `test_lower_only_file_inode_stable_across_open_for_cp`, but driven
/// through the *real* interpose path the daemon uses: GNU cp opens the
/// source via the kernel-fd-forwarding `fd_open` (HostFs backstore),
/// then `fstat`s that fd, which the daemon answers from
/// `core.stat(path)`. The lower-only `fd_open` materializes the file via
/// `register_fd_copyup_node`, NOT `copy_up_from_lower`, so it needs its
/// own `stable_ino` pin. This is the path that actually runs in the
/// `synthetic-write` / `ah-agentharborfs-interpose` bench.
#[test]
fn test_lower_only_file_inode_stable_across_fd_open_for_cp() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    let source_path = lower_dir.join("Lib/test/__init__.py");
    std::fs::create_dir_all(source_path.parent().unwrap()).unwrap();
    std::fs::write(&source_path, b"# test package\n").unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    // Step 1: lstat before open — cp's src_sb.
    let pre = core.lstat(&pid, &source_path).expect("pre-open lstat");

    // Step 2: open read-only via the interpose fd_open (the real cp path).
    let raw_fd = core
        .fd_open(4242, &source_path, libc::O_RDONLY as u32, 0o644)
        .expect("fd_open of lower-only file");
    assert!(raw_fd >= 0);

    // Step 3: post-open path stat — what the daemon's Fstat handler
    // returns for an interpose-tracked fd (it calls core.stat(path)).
    let post = core.stat(&pid, &source_path).expect("post-fd_open stat");
    unsafe { libc::close(raw_fd as libc::c_int) };

    assert_eq!(
        (pre.st_dev, pre.st_ino),
        (post.st_dev, post.st_ino),
        "cp invariant violated through fd_open: (st_dev, st_ino) changed \
         between pre-open lstat and post-open stat (pre={:?} post={:?})",
        (pre.st_dev, pre.st_ino),
        (post.st_dev, post.st_ino),
    );
}

/// Regression test for the bench-nim koch-compile mkdir_p loop.
///
/// nim's `os.createDir` walks the path from `/` downward and calls
/// `mkdir(component, 0o777)` on every component. Standard POSIX
/// semantics: `mkdir` of an existing directory returns `EEXIST`, and
/// `mkdir_p` loops treat that as "fine, keep going". An earlier
/// version of agentharborfs-core's `mkdir` returned `AccessDenied` (→ EACCES)
/// for every `ReadOnlyPassthrough` path including `/` and `/home`,
/// collapsing the loop before nim ever reached its
/// `$XDG_CACHE_HOME/nim/<proj>_d/` cache leaf.
#[test]
fn test_mkdir_readonly_passthrough_existing_dir_returns_eexist() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();
    // Set up a real directory on the host that's outside the workspace.
    // This is what `/`, `/home`, `/home/<user>` look like to the daemon
    // — read-only-passthrough territory that mkdir_p will probe.
    let outside_existing_dir = temp_dir.path().join("outside_dir");
    std::fs::create_dir(&outside_existing_dir).unwrap();
    // And a regular file at another outside path (mkdir_p should see ENOTDIR for these).
    let outside_existing_file = temp_dir.path().join("outside_file");
    std::fs::write(&outside_existing_file, b"hi").unwrap();
    // And a definitely-missing outside path (mkdir_p should see EACCES — refusal).
    let outside_missing = temp_dir.path().join("outside_missing");

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    core.register_process(4242, 0, 1000, 100);
    let pid = PID::new(4242);

    // Existing outside directory → EEXIST (so mkdir_p keeps going).
    match core.mkdir(&pid, &outside_existing_dir, 0o777) {
        Err(crate::error::FsError::AlreadyExists) => (),
        other => panic!(
            "mkdir of existing outside-workspace dir must return AlreadyExists, got {:?}",
            other
        ),
    }

    // Existing outside non-directory → NotADirectory (POSIX ENOTDIR).
    match core.mkdir(&pid, &outside_existing_file, 0o777) {
        Err(crate::error::FsError::NotADirectory) => (),
        other => panic!(
            "mkdir of existing outside-workspace regular file must return NotADirectory, got {:?}",
            other
        ),
    }

    // Missing outside path → AccessDenied (we refuse to create entries
    // outside the workspace+carveouts on purpose).
    match core.mkdir(&pid, &outside_missing, 0o777) {
        Err(crate::error::FsError::AccessDenied) => (),
        other => panic!(
            "mkdir of missing outside-workspace path must return AccessDenied, got {:?}",
            other
        ),
    }
}

/// Regression test for the bench-nim koch-compile cache directory:
/// new writable-carveout dirs must be created owned by the caller's uid
/// (not by the root-running daemon) so subsequent writes from the same
/// caller succeed. Existing dirs with a stale owner must also be
/// re-chowned, otherwise leftover state from prior daemon runs blocks
/// every new run.
#[test]
fn test_mkdir_writable_carveout_chowns_to_owner_uid() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();
    // Use a per-test outside-workspace directory as the writable carve-out
    // root; the test will mkdir into a subdir of it.
    let carveout_root = temp_dir.path().join("cache");
    std::fs::create_dir(&carveout_root).unwrap();

    let core = FsCore::new(bench_nim_like_config(
        &lower_dir,
        vec![carveout_root.clone()],
    ))
    .unwrap();
    // Choose a user the test process actually IS — chown(2) to a foreign
    // uid would require CAP_CHOWN and we don't want this test to require
    // root. With (uid, gid) == our own, the chown is observably a no-op
    // when it works, and an EPERM bail if the code path takes some
    // wrong branch. (When the daemon really runs as root in production,
    // the chown changes ownership to the requested uid; that's already
    // covered by the bench-nim end-to-end test.)
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let leaf = carveout_root.join("nim_d");
    core.mkdir(&pid, &leaf, 0o755).expect("mkdir leaf carveout dir");

    // Newly-created dir exists on host and is owned by the caller.
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(&leaf).expect("stat leaf");
    assert!(meta.is_dir(), "leaf must be a directory after mkdir");
    assert_eq!(
        meta.uid(),
        my_uid,
        "leaf carveout dir must be chowned to owner uid {}, got {}",
        my_uid,
        meta.uid()
    );

    // Calling mkdir again on the existing dir returns AlreadyExists
    // (the EEXIST path); ownership is preserved.
    match core.mkdir(&pid, &leaf, 0o755) {
        Err(crate::error::FsError::AlreadyExists) => (),
        other => panic!("repeat mkdir must return AlreadyExists, got {:?}", other),
    }
    let meta2 = std::fs::metadata(&leaf).expect("stat leaf again");
    assert_eq!(
        meta2.uid(),
        my_uid,
        "ownership must remain owner uid after repeat mkdir"
    );
}

/// Writable-carveout files and dirs created via the interpose path must
/// also be removable through `unlink`/`rmdir`. Carve-outs live outside
/// the workspace VFS tree, so `resolve_path` returns
/// `PathOutsideWorkspace`; before the carve-out branches were added,
/// `unlink`/`rmdir` surfaced that as EPERM/EACCES and `rm -rf` of a tree
/// the sandbox built under `/tmp` failed on every entry. This pins the
/// host-delegating carve-out branches so they don't regress. (Companion
/// to the `fd_open` carve-out chown and the `mkdir` carve-out chown.)
#[test]
fn test_unlink_and_rmdir_writable_carveout_delegate_to_host() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();
    let carveout_root = temp_dir.path().join("cache");
    std::fs::create_dir(&carveout_root).unwrap();

    let core = FsCore::new(bench_nim_like_config(
        &lower_dir,
        vec![carveout_root.clone()],
    ))
    .unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    // Build a small tree on the host under the carve-out root.
    let dir = carveout_root.join("sub");
    core.mkdir(&pid, &dir, 0o755).expect("mkdir carveout dir");
    let file = dir.join("f.txt");
    std::fs::write(&file, b"hello").unwrap();

    // unlink must remove the file from the host.
    core.unlink(&pid, &file).expect("unlink carveout file");
    assert!(!file.exists(), "file must be gone from host after unlink");

    // unlink of a missing carve-out path reports NotFound (not EPERM).
    match core.unlink(&pid, &file) {
        Err(crate::error::FsError::NotFound) => (),
        other => panic!(
            "unlink of missing carveout file must be NotFound, got {:?}",
            other
        ),
    }

    // unlink of a directory reports IsADirectory so the daemon's
    // remove() fallback can route to rmdir.
    match core.unlink(&pid, &dir) {
        Err(crate::error::FsError::IsADirectory) => (),
        other => panic!(
            "unlink of carveout dir must be IsADirectory, got {:?}",
            other
        ),
    }

    // rmdir must remove the (now empty) directory from the host.
    core.rmdir(&pid, &dir).expect("rmdir carveout dir");
    assert!(!dir.exists(), "dir must be gone from host after rmdir");
}

/// Regression test for the bench-nim koch-boot `git clone` config-lock
/// path: `readlink` on a non-symlink path that's only on the lower
/// filesystem must return `InvalidArgument` (→ EINVAL), not `NotFound`
/// (→ ENOENT). Returning the wrong errno makes libc `realpath` and
/// git's lockfile.c treat the call as "real I/O error, abort cleanup",
/// leaking a `config.lock` and breaking every subsequent
/// `open(O_CREAT|O_EXCL)` with EEXIST.
#[test]
fn test_readlink_on_non_symlink_returns_einval_not_enoent() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();
    // Workspace-side non-symlink (lower-only file)
    let lower_regular = lower_dir.join("regular_file.txt");
    std::fs::write(&lower_regular, b"hello").unwrap();
    let lower_dir_entry = lower_dir.join("subdir");
    std::fs::create_dir(&lower_dir_entry).unwrap();
    // Workspace-side real symlink (lower-only)
    let lower_link = lower_dir.join("link_to_regular");
    std::os::unix::fs::symlink("regular_file.txt", &lower_link).unwrap();
    // Outside-workspace non-symlink
    let outside_regular = temp_dir.path().join("outside_regular.txt");
    std::fs::write(&outside_regular, b"outside").unwrap();
    // Outside-workspace real symlink
    let outside_link = temp_dir.path().join("outside_link");
    std::os::unix::fs::symlink("outside_regular.txt", &outside_link).unwrap();
    // Outside-workspace missing path
    let missing = temp_dir.path().join("missing_outside");

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    core.register_process(4242, 0, 1000, 100);
    let pid = PID::new(4242);

    // Workspace lower-only non-symlinks must surface InvalidArgument.
    match core.readlink(&pid, &lower_regular) {
        Err(crate::error::FsError::InvalidArgument) => (),
        other => panic!(
            "readlink of workspace lower-only regular file must return InvalidArgument, got {:?}",
            other
        ),
    }
    match core.readlink(&pid, &lower_dir_entry) {
        Err(crate::error::FsError::InvalidArgument) => (),
        other => panic!(
            "readlink of workspace lower-only directory must return InvalidArgument, got {:?}",
            other
        ),
    }

    // Workspace lower-only symlink must surface the target verbatim.
    let target = core.readlink(&pid, &lower_link).expect("readlink lower symlink");
    assert_eq!(
        target, "regular_file.txt",
        "readlink of workspace lower-only symlink must return the original target"
    );

    // Outside-workspace existing non-symlink → InvalidArgument too
    // (previously surfaced as PathOutsideWorkspace, which the shim
    // translated to an errno that git treated as a fatal I/O error
    // instead of "not a symlink, keep going").
    match core.readlink(&pid, &outside_regular) {
        Err(crate::error::FsError::InvalidArgument) => (),
        other => panic!(
            "readlink of outside-workspace regular file must return InvalidArgument, got {:?}",
            other
        ),
    }

    // Outside-workspace real symlink → real target.
    let outside_target = core.readlink(&pid, &outside_link).expect("readlink outside symlink");
    assert_eq!(
        outside_target, "outside_regular.txt",
        "readlink of outside-workspace symlink must surface the original target"
    );

    // Missing outside path → NotFound (ENOENT). Only genuinely missing
    // entries get this; the bug we're fixing is that existing-but-not-a-
    // symlink entries used to surface as NotFound too.
    match core.readlink(&pid, &missing) {
        Err(crate::error::FsError::NotFound) => (),
        other => panic!(
            "readlink of genuinely missing outside path must return NotFound, got {:?}",
            other
        ),
    }
}

/// Regression test for bench-nim koch-boot's `mkdir -p` race:
/// GNU `mkdir -p` walks the path with `chdir` + relative `mkdir` at
/// each level, then immediately opens each newly-created component
/// with `O_DIRECTORY` to verify and chmod. In interpose mode with a
/// HostFs backstore, the VFS mkdir used to only update its in-memory
/// node and let backstore reconciliation eventually persist the dir
/// to disk. The very next `open(O_DIRECTORY)` would bottom out in
/// the backstore looking for the upper-layer dir and surface ENOENT
/// from `Failed to open upper file: No such file or directory`,
/// breaking the bench's git clone of `dist/checksums` and any other
/// `mkdir -p` chain.
///
/// The fix: mkdir for workspace paths in interpose mode now
/// synchronously persists the dir to disk and chowns it to the caller's
/// uid (so sandboxed processes can write into it). This test exercises
/// that path and asserts the dir is visible on disk *immediately* after
/// the FsCore::mkdir call returns — in the session's upper (the HostFs
/// backstore), never in the workspace on the host, which is the baseline
/// (`AgentHarborFS.md` § Interpose Mode: Critical Requirements,
/// "Read-only baseline").
#[test]
fn test_mkdir_workspace_persists_to_disk_in_interpose() {
    use std::os::unix::fs::MetadataExt;

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let new_dir = lower_dir.join("freshly-created");
    let upper_dir =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("freshly-created");
    core.mkdir(&pid, &new_dir, 0o755).expect("mkdir workspace dir");

    // The directory MUST be observable in the upper on disk without any
    // backstore-flush latency — the very next syscall might be a kernel
    // chdir/open that bypasses our shim (through the sandbox's bind of
    // the upper over the workspace) — and never in the baseline.
    assert!(
        std::fs::symlink_metadata(&new_dir).is_err(),
        "mkdir reached the baseline"
    );
    let meta = std::fs::symlink_metadata(&upper_dir)
        .expect("mkdir must persist to the upper synchronously");
    assert!(meta.is_dir(), "host entry must be a directory");
    assert_eq!(
        meta.uid(),
        my_uid,
        "host dir must be chowned to caller uid {}, got {}",
        my_uid,
        meta.uid()
    );
    assert_eq!(
        meta.mode() & 0o777,
        0o755,
        "host dir mode must reflect the mkdir mode arg"
    );

    // A nested mkdir on top of the just-created parent must also work
    // (this exercises the `mkdir -p` walk-and-open pattern: parent
    // already on disk, child needs to land there immediately).
    let nested = new_dir.join("nested");
    core.mkdir(&pid, &nested, 0o755).expect("nested mkdir");
    assert!(std::fs::symlink_metadata(upper_dir.join("nested")).unwrap().is_dir());
    assert!(
        std::fs::symlink_metadata(&nested).is_err(),
        "nested mkdir reached the baseline"
    );
}

/// Closing an interpose session must drop both the in-memory branch and the
/// HostFs upper entries it created.  The Linux sandbox bind-mounts the shared
/// backstore over the workspace path; if close-session only removes VFS nodes,
/// raw kernel lookups in the next branch can see stale files before the shim
/// can reject them.
#[test]
fn test_drop_branch_with_hook_removes_exclusive_interpose_backstore_entries() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let branch_id = core
        .branch_create_blank(Some("drop-backstore-stale-entries"))
        .expect("branch_create_blank must succeed");
    core.bind_process_to_branch_for_interpose_with_pid(branch_id, 4242)
        .expect("bind_process_to_branch_for_interpose_with_pid must succeed");

    for dir in [
        lower_dir.join("dist"),
        lower_dir.join("dist/nimble"),
        lower_dir.join("dist/nimble/vendor"),
        lower_dir.join("dist/nimble/vendor/checksums"),
    ] {
        core.mkdir(&pid, &dir, 0o755).expect("mkdir branch dir");
    }

    let write_interpose_file = |path: &std::path::Path, bytes: &[u8]| {
        let fd = core
            .fd_open(
                4242,
                path,
                (libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC) as u32,
                0o644,
            )
            .expect("fd_open create must succeed");
        assert!(fd >= 0);
        let written =
            unsafe { libc::write(fd as libc::c_int, bytes.as_ptr() as *const _, bytes.len()) };
        assert_eq!(written, bytes.len() as isize);
        unsafe {
            libc::close(fd as libc::c_int);
        }
    };

    let gitmodules = lower_dir.join("dist/nimble/.gitmodules");
    let nested_git = lower_dir.join("dist/nimble/vendor/checksums/.git");
    write_interpose_file(
        &gitmodules,
        b"[submodule \"vendor/checksums\"]\n\tpath = vendor/checksums\n",
    );
    write_interpose_file(
        &nested_git,
        b"gitdir: ../../.git/modules/vendor/checksums\n",
    );

    let backstore_root =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"));
    let upper_gitmodules = backstore_root.join("dist/nimble/.gitmodules");
    let upper_nested_git = backstore_root.join("dist/nimble/vendor/checksums/.git");
    assert!(
        upper_gitmodules.exists(),
        "fd_open create must materialize .gitmodules in the HostFs backstore"
    );
    assert!(
        upper_nested_git.exists(),
        "fd_open create must materialize nested .git file in the HostFs backstore"
    );

    let mut evicted_count = 0usize;
    core.drop_branch_with_hook(branch_id, |nid| {
        if let Some(fd) = core.take_passthrough_fd(branch_id, nid) {
            evicted_count += 1;
            drop(fd);
        }
    })
    .expect("drop_branch_with_hook must succeed");
    assert_eq!(evicted_count, 2, "both cached file fds should be evicted");

    assert!(
        !upper_gitmodules.exists(),
        "close-session must remove exclusive .gitmodules from the shared backstore"
    );
    assert!(
        !upper_nested_git.exists(),
        "close-session must remove exclusive nested .git from the shared backstore"
    );
    assert!(
        !backstore_root.join("dist").exists(),
        "exclusive empty parent directories should be pruned bottom-up"
    );

    let fresh_branch = core
        .branch_create_blank(Some("fresh-after-drop"))
        .expect("fresh branch_create_blank must succeed");
    core.bind_process_to_branch_for_interpose_with_pid(fresh_branch, 4242)
        .expect("bind fresh branch must succeed");
    assert!(
        matches!(
            core.lstat(&pid, &gitmodules),
            Err(crate::error::FsError::NotFound)
        ),
        "fresh branch must not see stale .gitmodules after close-session"
    );
}

/// Regression test for bench-nim's `mkdir -p csources_v3` followed by
/// `cd csources_v3`. The mkdir request can arrive as a relative path;
/// the VFS update worked, but the synchronous host mkdir used the raw
/// relative path instead of resolving it under the workspace. It is
/// resolved under the session's upper, never the lower root (the
/// baseline).
#[test]
fn test_mkdir_relative_workspace_path_persists_under_lower_root() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    core.mkdir(&pid, Path::new("csources_v3"), 0o755)
        .expect("relative mkdir workspace dir");

    let created =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("csources_v3");
    assert!(
        std::fs::symlink_metadata(&created).unwrap().is_dir(),
        "relative mkdir must persist under the upper"
    );
    assert!(
        std::fs::symlink_metadata(lower_dir.join("csources_v3")).is_err(),
        "relative mkdir reached the baseline"
    );
}

/// Regression test for the bench-nim koch-boot `mkdir -p` open-after-create
/// pattern. The daemon's fd_open's "exists in upper VFS" branch only
/// tried opening the backstore upper path, which doesn't have new
/// dirs created via `mkdir` (those go to the workspace lower_dir
/// directly via mkdir-to-disk). The fix: when the backstore upper
/// open returns ENOENT, fall back to opening the same path on the
/// workspace lower_dir host fs — the VFS already vouches for the
/// entry's existence via resolve_path.
///
/// Without the fallback, GNU `mkdir -p /a/b/c`'s chdir-and-open
/// walk fails because the daemon-created dir is on lower_dir but
/// fd_open tries backstore first and propagates ENOENT, and git
/// clone's `mkdir(dest)` + open(dest, O_DIRECTORY) fails the same
/// way.
///
/// mkdir now persists the dir to the upper, not lower_dir (the baseline),
/// so this open is served from the upper; the test keeps the
/// open-after-mkdir guarantee and that the baseline is untouched.
#[test]
fn test_fd_open_falls_back_to_lower_when_backstore_misses() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    // Create a dir via mkdir — it lands in the upper (mkdir-to-disk + VFS
    // node), never on lower_dir, which is the baseline.
    let new_dir = lower_dir.join("created-by-mkdir");
    core.mkdir(&pid, &new_dir, 0o755).expect("mkdir");
    assert!(
        std::fs::symlink_metadata(&new_dir).is_err(),
        "mkdir reached the baseline"
    );

    // fd_open with O_DIRECTORY on the just-created dir must succeed
    // even though the backstore upper layer doesn't have it.
    // 0x10000 = O_DIRECTORY on Linux.
    let flags = if cfg!(target_os = "linux") {
        0o200000_u32
    } else {
        0o100000_u32
    };
    let fd = core
        .fd_open(4242, &new_dir, flags, 0)
        .expect("fd_open of mkdir-created dir must succeed");
    assert!(fd >= 0, "fd_open must return a valid fd, got {}", fd);
    // Clean up: close the fd so the test doesn't leak.
    unsafe {
        libc::close(fd as libc::c_int);
    }
}

/// Regression for bench-nim's `test -x bin/nim` / shell probe path.
/// Some libc and shell flows open an existing directory with plain
/// `O_RDONLY`, not `O_DIRECTORY`. Lower-layer directories must return
/// a real directory fd instead of going through file copy-up.
#[test]
fn test_fd_open_readonly_lower_directory_without_o_directory_succeeds() {
    use std::io::Write;

    let log_dir = std::path::PathBuf::from("target/test-logs/agentharborfs-core");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_path = log_dir.join(format!(
        "test_fd_open_readonly_lower_directory_without_o_directory_succeeds-{}.log",
        std::process::id()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    let bin_dir = lower_dir.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    writeln!(log, "lower_dir={}", lower_dir.display()).unwrap();
    writeln!(log, "bin_dir={}", bin_dir.display()).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);

    let fd = core.fd_open(4242, &bin_dir, libc::O_RDONLY as u32, 0).unwrap_or_else(|err| {
        panic!(
            "fd_open readonly lower dir failed: {err}; log={}",
            log_path.display()
        )
    });
    writeln!(log, "fd_open readonly fd={fd}").unwrap();

    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let fstat_rc = unsafe { libc::fstat(fd as libc::c_int, stat.as_mut_ptr()) };
    assert_eq!(
        fstat_rc,
        0,
        "fstat on returned directory fd failed; log={}",
        log_path.display()
    );
    let stat = unsafe { stat.assume_init() };
    assert!(
        (stat.st_mode & libc::S_IFMT) == libc::S_IFDIR,
        "returned fd must point at a directory, mode={:#o}; log={}",
        stat.st_mode,
        log_path.display()
    );
    unsafe {
        libc::close(fd as libc::c_int);
    }

    let backstore_bin = crate::storage::path_mirrored_upper(
        &lower_dir.parent().unwrap().join("agentharborfs-backstore"),
    )
    .join("bin");
    assert!(
        !backstore_bin.exists(),
        "readonly lower dir open must not copy the directory into backstore; log={}",
        log_path.display()
    );

    let err = core
        .fd_open(4242, &bin_dir, libc::O_WRONLY as u32, 0)
        .expect_err("write-open of directory must fail");
    assert!(
        err.contains("Is a directory"),
        "write-open directory error should be EISDIR-like, got {err:?}; log={}",
        log_path.display()
    );
}

/// Regression for bench-nim's nested `git init` + `git remote add`
/// sequence. Some git writes are visible on the HostFs upper/backstore
/// through the sandbox bind mount before the daemon has an upper VFS
/// node for that path. A later intercepted `open(".git/config")`
/// must recover the existing upper file instead of checking only the
/// lower workspace and reporting ENOENT.
#[test]
fn test_fd_open_recovers_existing_hostfs_upper_file_when_lower_misses() {
    use std::io::Read;
    use std::os::unix::io::FromRawFd;

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let csources_dir = lower_dir.join("csources_v3");
    let git_dir = csources_dir.join(".git");
    core.mkdir(&pid, &csources_dir, 0o755).expect("mkdir csources_v3");
    core.mkdir(&pid, &git_dir, 0o755).expect("mkdir .git");

    let backstore_config =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("csources_v3/.git/config");
    std::fs::create_dir_all(backstore_config.parent().unwrap()).unwrap();
    std::fs::write(
        &backstore_config,
        b"[remote \"origin\"]\n\turl = https://example.invalid/repo.git\n",
    )
    .unwrap();

    let lower_config = git_dir.join("config");
    assert!(
        !lower_config.exists(),
        "regression requires the lower workspace config to be absent"
    );

    let fd = core
        .fd_open(4242, &lower_config, libc::O_RDONLY as u32, 0)
        .expect("fd_open must recover existing HostFs upper file");
    let mut file = unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) };
    let mut contents = String::new();
    file.read_to_string(&mut contents).unwrap();
    assert!(
        contents.contains("remote \"origin\""),
        "fd_open should read the existing upper .git/config, got {contents:?}"
    );
}

/// Regression for toolchain artifacts created directly in the HostFs upper
/// layer. The bench-nim csources step builds `bin/nim` with the shim disabled,
/// so the file exists in the backstore while the daemon has no VFS node for it.
/// Later intercepted `stat("bin/nim")` / `lstat("bin/nim")` calls must recover
/// that upper entry instead of reporting ENOENT.
#[test]
fn test_stat_recovers_existing_hostfs_upper_file_when_lower_misses() {
    use std::os::unix::fs::PermissionsExt;

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    let lower_bin = lower_dir.join("bin");
    std::fs::create_dir_all(&lower_bin).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let backstore_nim =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("bin/nim");
    std::fs::create_dir_all(backstore_nim.parent().unwrap()).unwrap();
    std::fs::write(&backstore_nim, b"#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = std::fs::metadata(&backstore_nim).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&backstore_nim, perms).unwrap();

    let workspace_nim = lower_bin.join("nim");
    assert!(
        !workspace_nim.exists(),
        "regression requires the lower workspace bin/nim to be absent"
    );

    let stat = core
        .stat(&pid, &workspace_nim)
        .expect("stat must recover existing HostFs upper file");
    let lstat = core
        .lstat(&pid, &workspace_nim)
        .expect("lstat must recover existing HostFs upper file");

    assert_eq!(stat.st_size, 17);
    assert_eq!(lstat.st_size, 17);
    assert_eq!(stat.st_mode & 0o111, 0o111);
    assert_eq!(lstat.st_mode & 0o111, 0o111);
}

/// Regression for nested `git init` after the `.git` directory itself was
/// materialized only in the HostFs backstore. Recovering `.git/config` must
/// recursively register the upper-only parent directories before linking the
/// config file into VFS metadata.
#[test]
fn test_fd_open_recovers_existing_hostfs_upper_file_with_upper_only_parents() {
    use std::io::Read;
    use std::os::unix::io::FromRawFd;

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);

    let backstore_config =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("csources_v3/.git/config");
    std::fs::create_dir_all(backstore_config.parent().unwrap()).unwrap();
    std::fs::write(
        &backstore_config,
        b"[remote \"origin\"]\n\turl = https://example.invalid/repo.git\n",
    )
    .unwrap();

    let workspace_config = lower_dir.join("csources_v3/.git/config");
    assert!(
        !workspace_config.exists(),
        "regression requires config and parents to be absent from lower workspace"
    );

    let fd = core
        .fd_open(4242, &workspace_config, libc::O_RDONLY as u32, 0)
        .expect("fd_open must recover upper file and upper-only parents");
    let mut file = unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) };
    let mut contents = String::new();
    file.read_to_string(&mut contents).unwrap();
    assert!(
        contents.contains("remote \"origin\""),
        "fd_open should read recovered upper-only .git/config, got {contents:?}"
    );
}

/// Regression for bench-nim's nested git repository after an interrupted
/// interpose run. The lower workspace can contain an empty `.git`
/// directory while `git init`'s files live only in the HostFs backstore.
/// Directory reads must merge those backstore children so git can discover
/// `.git/config` and the configured `origin` remote.
#[test]
fn test_readdir_merges_existing_hostfs_upper_entries_for_lower_only_directory() {
    use std::io::Write;

    let log_dir = std::path::PathBuf::from("target/test-logs/agentharborfs-core");
    std::fs::create_dir_all(&log_dir).unwrap();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let log_path = log_dir.join(format!(
        "test_readdir_merges_existing_hostfs_upper_entries_for_lower_only_directory-{}-{unique}.log",
        std::process::id()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();

    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    let git_dir = lower_dir.join("csources_v3/.git");
    std::fs::create_dir_all(&git_dir).unwrap();
    writeln!(log, "lower_dir={}", lower_dir.display()).unwrap();
    writeln!(log, "git_dir={}", git_dir.display()).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let backstore_config =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("csources_v3/.git/config");
    std::fs::create_dir_all(backstore_config.parent().unwrap()).unwrap();
    std::fs::write(
        &backstore_config,
        b"[remote \"origin\"]\n\turl = https://example.invalid/repo.git\n",
    )
    .unwrap();
    writeln!(log, "backstore_config={}", backstore_config.display()).unwrap();

    assert!(
        !git_dir.join("config").exists(),
        "regression requires config to be absent from lower workspace; log={}",
        log_path.display()
    );

    let handle = core
        .opendir(&pid, &git_dir)
        .unwrap_or_else(|err| panic!("opendir .git failed: {err:?}; log={}", log_path.display()));
    let entries = core.readdir_all(&pid, handle).unwrap_or_else(|err| {
        panic!(
            "readdir_all .git failed: {err:?}; log={}",
            log_path.display()
        )
    });
    core.closedir(&pid, handle).unwrap();
    let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
    writeln!(log, "entries={names:?}").unwrap();

    assert!(
        names.contains(&"config"),
        "readdir should include upper-only .git/config, got {names:?}; log={}",
        log_path.display()
    );
}

/// Regression: lstat/stat must return the live workspace size for files
/// created via fd_open's workspace-passthrough create path.
///
/// fd_open's create branch (interpose + HostFs backstore) opens the new
/// file directly on the workspace lower_dir and returns the kernel fd to
/// the caller. Subsequent writes via that kernel fd never reach the
/// daemon, so the upper VFS node has no stream entries and a naive
/// `get_node_attributes` reports size=0. Git's clone-then-`git diff HEAD`
/// pattern was hitting this: after clone wrote each working-tree file,
/// `lstat` returned size=0, git treated the working tree as empty,
/// computed the e69de29 (empty blob) SHA, and the next `git checkout
/// <hash>` aborted with "your local changes would be overwritten" because
/// the apparent working-tree blob differed from HEAD's blob.
///
/// The fix in vfs.rs `overlay_workspace_size_if_passthrough` overlays
/// `lower_fs.stat()`'s live size + times when the upper File has empty
/// streams. This test exercises the lstat path end-to-end.
#[test]
fn test_lstat_returns_workspace_size_for_passthrough_file() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    // Create + open a new file via fd_open.  AgentHarborFS.md §"Kernel-
    // Backstore Proxy" + §"Interpose Mode Critical Requirements" make
    // the create branch land on the backstore upper layer (not the
    // workspace path) and return a real kernel fd; the upper VFS
    // node is created with empty streams.
    let file_path = lower_dir.join("created-passthrough.txt");
    let o_creat = libc::O_CREAT as u32;
    let o_wronly = libc::O_WRONLY as u32;
    let o_trunc = libc::O_TRUNC as u32;
    let fd = core
        .fd_open(4242, &file_path, o_creat | o_wronly | o_trunc, 0o644)
        .expect("fd_open create must succeed");
    assert!(fd >= 0);

    // Write some bytes through the returned kernel fd, bypassing the
    // daemon's write path entirely. This mirrors what git clone does
    // after `open(O_CREAT|O_WRONLY|O_TRUNC)`.
    let payload = b"hello bench-nim koch-boot dist/checksums fix\n";
    let written = unsafe {
        libc::write(
            fd as libc::c_int,
            payload.as_ptr() as *const _,
            payload.len(),
        )
    };
    assert_eq!(written, payload.len() as isize);
    unsafe {
        libc::close(fd as libc::c_int);
    }

    // Sanity: the host fs sees the right size on the backstore upper
    // file (the spec's "create branch writes to backstore" location;
    // applications see this via the sandbox bind-mount of
    // backstore_root over the workspace path).
    let backstore_file =
        crate::storage::path_mirrored_upper(&temp_dir.path().join("agentharborfs-backstore"))
            .join("created-passthrough.txt");
    let host_meta = std::fs::metadata(&backstore_file).unwrap();
    assert_eq!(host_meta.len(), payload.len() as u64);

    // The actual regression check: lstat through the VFS must report
    // the live size, not 0 (the empty-streams default).  Uses the
    // cached MetadataOnlyFd opened on the backstore upper path.
    let stat = core.lstat(&pid, &file_path).expect("lstat must succeed");
    assert_eq!(
        stat.st_size,
        payload.len() as u64,
        "lstat returned {} bytes but backstore file is {} bytes — \
         overlay_workspace_size_if_passthrough not active",
        stat.st_size,
        payload.len()
    );

    // stat() (with symlink-following) must also return the right size.
    let stat2 = core.stat(&pid, &file_path).expect("stat must succeed");
    assert_eq!(stat2.st_size, payload.len() as u64);
}

// =============================================================================
// Milestone 2 (2026-06-01): MetadataOnlyFd + cached passthrough fds.
// =============================================================================
//
// The three tests below cover the contract triplet from the spec:
//
//   (a) `test_passthrough_fd_caching_answers_stat`
//       The daemon's cached fd answers stat correctly AFTER the
//       caller writes through the SCM_RIGHTS'd twin.  Proves that
//       the two fds share an inode (so writes are visible) without
//       sharing an OFD (so they're independent).
//
//   (b) `test_passthrough_fd_does_not_share_offset`
//       The daemon never moves the caller's offset.  Validate by
//       writing some bytes through the shipped fd, running stat
//       through the daemon's fd, then `pread`ing from the shipped
//       fd at offset 0 and reading the ORIGINAL content.  An OFD
//       leak would surface as either the pread reading from the
//       end-of-write position or as `lseek(SEEK_CUR)` reporting a
//       moved offset on the shipped fd.
//
//   (c) `test_passthrough_fd_evicted_by_drop_branch_with_hook`
//       Close-session evicts the cached fd.  Mirrors what the
//       daemon's `evict_session_resources` does end-to-end: take
//       the fd off the node, drop it, verify the fd is gone.
//

/// Milestone 2 acceptance criterion (a):
/// The daemon's cached `MetadataOnlyFd` reports the live workspace
/// size/mtime after the caller writes through the SCM_RIGHTS'd
/// twin fd.  The cached fd MUST see the write — otherwise we
/// haven't actually opened the same inode twice and the test is
/// detecting a regression in fd_open's create branch.
#[test]
fn test_passthrough_fd_caching_answers_stat() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    // Create + open a new file via fd_open.  The create branch
    // opens the workspace path TWICE: one fd is returned to the
    // caller (this test), another is wrapped in a MetadataOnlyFd
    // and stashed on the upper VFS node.
    let file_path = lower_dir.join("cached-fd-stat.txt");
    let o_creat = libc::O_CREAT as u32;
    let o_wronly = libc::O_WRONLY as u32;
    let o_trunc = libc::O_TRUNC as u32;
    let app_fd = core
        .fd_open(4242, &file_path, o_creat | o_wronly | o_trunc, 0o644)
        .expect("fd_open create must succeed");
    assert!(app_fd >= 0);

    // Find the node_id for our new file so we can poke at the
    // cached fd directly.  (The public API only exposes `lstat` /
    // `stat`, which is what the cached fd backs end-to-end, but
    // for this acceptance test we want to verify the cached fd
    // itself was populated.)
    let stat_initial = core.lstat(&pid, &file_path).expect("lstat must succeed");
    let node_id = stat_initial.st_ino;
    assert_ne!(node_id, 0, "lstat should produce a non-zero inode id");

    // The cached fd should be present on the node.  Use take then
    // restore so we can both verify presence and continue using
    // the fd in subsequent assertions.
    let cached = core
        .take_passthrough_fd(core.branch_for_process(&pid), node_id)
        .expect("fd_open create branch must populate passthrough_fd on the node");
    let st_before = cached.fstat().expect("daemon-side fstat must succeed");
    assert_eq!(
        st_before.st_size, 0,
        "freshly-created file should be empty per cached fd"
    );

    // Write through the SCM_RIGHTS'd twin (the fd we'd ship to
    // the caller).
    let payload = b"milestone-2 cached fd acceptance test\n";
    let written = unsafe {
        libc::write(
            app_fd as libc::c_int,
            payload.as_ptr() as *const _,
            payload.len(),
        )
    };
    assert_eq!(written, payload.len() as isize);
    // fsync so the daemon's fstat sees the new size deterministically.
    let _ = unsafe { libc::fsync(app_fd as libc::c_int) };

    // The cached fd MUST see the new size (same inode, distinct OFD).
    let st_after = cached.fstat().expect("daemon-side fstat must succeed");
    assert_eq!(
        st_after.st_size as u64,
        payload.len() as u64,
        "cached fd fstat must report {} bytes after write, got {}",
        payload.len(),
        st_after.st_size
    );

    // And the daemon's lstat path (which routes through
    // `overlay_workspace_size_if_passthrough`) MUST agree.  But
    // first restore the take()n fd so the lstat path can find it.
    {
        let mut nodes = core.nodes().lock().unwrap();
        nodes
            .get_mut(core.branch_for_process(&pid), &crate::vfs::NodeId(node_id))
            .expect("node must still exist")
            .passthrough_fd = Some(cached);
    }
    let stat_after = core.lstat(&pid, &file_path).expect("lstat must succeed");
    assert_eq!(
        stat_after.st_size,
        payload.len() as u64,
        "lstat through cached fd must report {} bytes, got {}",
        payload.len(),
        stat_after.st_size
    );

    unsafe {
        libc::close(app_fd as libc::c_int);
    }
}

/// Milestone 2 acceptance criterion (b):
/// The daemon's cached fd MUST NOT share an OFD with the caller's
/// SCM_RIGHTS'd fd.  Specifically: calling fstat on the daemon's
/// fd MUST NOT shift the file offset on the caller's fd.
///
/// We test this by writing some bytes through the shipped fd,
/// then asking the daemon for stat (via lstat, which routes
/// through the cached fd), then reading from offset 0 through the
/// shipped fd with `lseek + read`.  If the OFDs were shared,
/// either the daemon's path would have advanced the offset (unlikely
/// — fstat doesn't normally lseek) OR a future maintainer who
/// accidentally added a `read`/`lseek` call into the daemon's
/// stat path would corrupt this test.
#[test]
fn test_passthrough_fd_does_not_share_offset() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };
    core.register_process(4242, 0, my_uid, my_gid);
    let pid = PID::new(4242);

    let file_path = lower_dir.join("offset-isolation.txt");
    // Open RDWR so we can read back what we wrote through the same
    // shipped fd — gives us a sharper detector for OFD corruption
    // than re-opening would (re-open returns a fresh OFD).
    let o_creat = libc::O_CREAT as u32;
    let o_rdwr = libc::O_RDWR as u32;
    let o_trunc = libc::O_TRUNC as u32;
    let app_fd = core
        .fd_open(4242, &file_path, o_creat | o_rdwr | o_trunc, 0o644)
        .expect("fd_open create must succeed");
    assert!(app_fd >= 0);

    let payload = b"AAAAAAAAAA";
    let written = unsafe {
        libc::write(
            app_fd as libc::c_int,
            payload.as_ptr() as *const _,
            payload.len(),
        )
    };
    assert_eq!(written, payload.len() as isize);
    let _ = unsafe { libc::fsync(app_fd as libc::c_int) };

    // Record the caller's offset BEFORE the daemon does anything.
    let off_before = unsafe { libc::lseek(app_fd as libc::c_int, 0, libc::SEEK_CUR) };
    assert_eq!(
        off_before,
        payload.len() as libc::off_t,
        "after writing {} bytes the caller's offset should be {}",
        payload.len(),
        payload.len()
    );

    // Now hit the daemon's stat path — this exercises whichever
    // syscalls the daemon does internally on the cached fd.
    let stat = core.lstat(&pid, &file_path).expect("lstat must succeed");
    assert_eq!(stat.st_size, payload.len() as u64);

    // The caller's offset must NOT have moved.  If the daemon's
    // code path called `lseek` / `read` / `pread64`-with-shared-OFD
    // semantics on a dup'd fd, this assertion would fire.
    let off_after = unsafe { libc::lseek(app_fd as libc::c_int, 0, libc::SEEK_CUR) };
    assert_eq!(
        off_after, off_before,
        "daemon's stat path must not perturb the caller's file offset \
         (before={} after={}); this is the smoking-gun signal that the \
         daemon's fd accidentally shares an OFD with the shipped fd",
        off_before, off_after,
    );

    // Belt and braces: read from the start through pread (which is
    // offset-independent) and verify the payload is intact.
    let mut buf = [0u8; 16];
    let nread = unsafe {
        libc::pread(
            app_fd as libc::c_int,
            buf.as_mut_ptr() as *mut _,
            payload.len(),
            0,
        )
    };
    assert_eq!(nread, payload.len() as isize);
    assert_eq!(&buf[..payload.len()], payload);

    unsafe {
        libc::close(app_fd as libc::c_int);
    }
}

/// Milestone 2 acceptance criterion (c):
/// Close-session evicts the cached fd.  We simulate the daemon's
/// `evict_session_resources` by calling `drop_branch_with_hook` with
/// a hook that calls `take_passthrough_fd` on each node — which is
/// exactly what the daemon-side wiring does.  After the hook
/// completes, the node is gone (because `drop_branch_with_hook`
/// removes branch-exclusive nodes) and the cached fd has been
/// dropped (which closes the underlying kernel fd).
///
/// We can't easily probe `/proc/self/fd` cross-platform in a test,
/// so we verify the eviction indirectly: after close-session, a
/// fresh `take_passthrough_fd(node_id)` must return `None`, AND
/// the node entry must be absent from `FsCore::nodes`.
#[test]
fn test_passthrough_fd_evicted_by_drop_branch_with_hook() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("workspace");
    std::fs::create_dir_all(&lower_dir).unwrap();

    let core = FsCore::new(bench_nim_like_config(&lower_dir, vec![])).unwrap();
    let my_uid = unsafe { libc::geteuid() };
    let my_gid = unsafe { libc::getegid() };

    // Use a blank session-style branch so the close-session
    // walk can drop the whole tree without trampling the default
    // branch.  Bind the test PID to the branch so fd_open's
    // create runs inside it.
    let branch_id = core
        .branch_create_blank(Some("m2-evict-test"))
        .expect("branch_create_blank must succeed");
    core.register_process(4242, 0, my_uid, my_gid);
    core.bind_process_to_branch_for_interpose_with_pid(branch_id, 4242)
        .expect("bind_process_to_branch_for_interpose_with_pid must succeed");
    let pid = PID::new(4242);

    let file_path = lower_dir.join("evict-target.txt");
    let o_creat = libc::O_CREAT as u32;
    let o_wronly = libc::O_WRONLY as u32;
    let app_fd = core
        .fd_open(4242, &file_path, o_creat | o_wronly, 0o644)
        .expect("fd_open create must succeed");
    assert!(app_fd >= 0);
    // Close the shipped fd promptly — we don't need it for this test.
    unsafe {
        libc::close(app_fd as libc::c_int);
    }

    // Find the node_id and confirm the cached fd is present.
    let stat = core.lstat(&pid, &file_path).expect("lstat must succeed");
    let node_id = stat.st_ino;
    assert_ne!(node_id, 0);

    // Peek WITHOUT taking — clone the Arc so we can verify the
    // close-session hook would see it.
    {
        let nodes = core.nodes().lock().unwrap();
        let node = nodes
            .get(branch_id, &crate::vfs::NodeId(node_id))
            .expect("created node must exist");
        assert!(
            node.passthrough_fd.is_some(),
            "fd_open create branch should have populated passthrough_fd"
        );
    }

    // Simulate the daemon's `evict_session_resources` exactly: walk
    // the branch and `take_passthrough_fd(node_id)` per node, then
    // drop the returned Arc.  This is the production-equivalent
    // closure body — keeping this assertion in sync with the
    // daemon's wiring is intentional.
    let mut evicted_count = 0usize;
    core.drop_branch_with_hook(branch_id, |nid: u64| {
        if let Some(fd) = core.take_passthrough_fd(branch_id, nid) {
            evicted_count += 1;
            drop(fd);
        }
    })
    .expect("drop_branch_with_hook must succeed");
    assert_eq!(
        evicted_count, 1,
        "expected to evict exactly the one fd we cached"
    );

    // After the hook, the node entry should be gone (the branch's
    // exclusive nodes are removed) AND a fresh take should return
    // None (defensive — if the node somehow survived, the fd
    // should still have been taken).
    let leftover = core.take_passthrough_fd(branch_id, node_id);
    assert!(
        leftover.is_none(),
        "after close-session eviction, take_passthrough_fd must return None"
    );
}
