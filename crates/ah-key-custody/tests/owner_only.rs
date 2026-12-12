// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Owner-only key files and directories (`ah_key_custody::owner_only`;
//! `specs/Interactive-Login-Requests.md` APR-AREQ14, "owner-only key files on
//! every platform", SEC-761): created owner-only, and checked on every open,
//! a looser one refused.
//!
//! The verdicts are pure and tested on every platform. The filesystem tests
//! run on the platform they are for: a Unix mode is broadened with `chmod`,
//! a Windows DACL with the system's own `icacls`.
//!
//! Run: `cargo nextest run -p ah-key-custody --test owner_only`

use std::path::Path;

use ah_key_custody::owner_only::{self, Kind, dacl, unix_mode};

/// A Unix mode is owner-only when it has no group or other bit and the file
/// is the store's own uid's; anything else is refused, naming why.
///
/// @tag ah-key-custody approvals security
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn unix_modes_wider_than_owner_only_are_refused() {
    let me = 990;
    for (mode, kind) in [
        (0o600, Kind::File),
        (0o400, Kind::File),
        (0o700, Kind::Directory),
        (0o500, Kind::Directory),
    ] {
        assert_eq!(unix_mode::verdict(mode, me, me, kind), Ok(()), "{mode:o}");
    }
    for (mode, kind) in [
        (0o644, Kind::File),
        (0o640, Kind::File),
        (0o604, Kind::File),
        (0o660, Kind::File),
        (0o750, Kind::Directory),
        (0o705, Kind::Directory),
        (0o777, Kind::Directory),
    ] {
        let why = unix_mode::verdict(mode, me, me, kind).expect_err("looser");
        assert!(why.contains(&format!("{:04o}", mode)), "{mode:o}: {why}");
    }
    let why = unix_mode::verdict(0o600, 1000, me, Kind::File).expect_err("not ours");
    assert!(why.contains("1000"), "{why}");
}

fn ace(kind: dacl::AceKind, trustee: dacl::Trustee) -> dacl::Ace {
    dacl::Ace {
        kind,
        inherited: false,
        trustee,
    }
}

fn owner_only_dacl() -> dacl::Dacl {
    dacl::Dacl {
        present: true,
        protected: true,
        owner: dacl::Trustee::User,
        aces: vec![ace(dacl::AceKind::Allow, dacl::Trustee::User)],
    }
}

/// A Windows DACL is owner-only when it is protected, its owner is the
/// user, and its only allow entries are the user's (and LocalSystem's).
/// Each way of being looser is refused, naming it.
///
/// @tag ah-key-custody approvals security windows
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn dacls_other_than_owner_only_are_refused() {
    use dacl::{AceKind, Trustee};
    assert_eq!(dacl::verdict(&owner_only_dacl()), Ok(()));

    let mut with_system = owner_only_dacl();
    with_system.aces.push(ace(AceKind::Allow, Trustee::System));
    assert_eq!(
        dacl::verdict(&with_system),
        Ok(()),
        "LocalSystem is not looser"
    );

    let mut with_deny = owner_only_dacl();
    with_deny.aces.push(ace(AceKind::Deny, Trustee::Other("S-1-1-0".to_string())));
    assert_eq!(
        dacl::verdict(&with_deny),
        Ok(()),
        "a deny entry is not looser"
    );

    let refused = |dacl: dacl::Dacl, names: &str| {
        let why = dacl::verdict(&dacl).expect_err(names);
        assert!(why.contains(names), "{names}: {why}");
    };
    let mut everyone = owner_only_dacl();
    everyone.aces.push(ace(AceKind::Allow, Trustee::Other("S-1-1-0".to_string())));
    refused(everyone, "S-1-1-0");

    let mut inherits = owner_only_dacl();
    inherits.protected = false;
    refused(inherits, "inherit");

    let mut inherited_entry = owner_only_dacl();
    inherited_entry.aces[0].inherited = true;
    refused(inherited_entry, "inherit");

    let mut null = owner_only_dacl();
    null.present = false;
    refused(null, "no DACL");

    let mut owner = owner_only_dacl();
    owner.owner = Trustee::Other("S-1-5-32-544".to_string());
    refused(owner, "S-1-5-32-544");

    let mut other_type = owner_only_dacl();
    other_type.aces.push(ace(
        AceKind::Other(5),
        Trustee::Other("S-1-5-11".to_string()),
    ));
    refused(other_type, "type 5");
}

/// Make `path` readable by everyone: the way a store's file or directory
/// gets looser.
fn broaden(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if path.is_dir() { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
    #[cfg(windows)]
    icacls(path, &["/grant", "*S-1-1-0:(R)"]);
}

#[cfg(windows)]
fn icacls(path: &Path, args: &[&str]) -> String {
    use ah_process_output::ReliableOutput as _;
    let output = std::process::Command::new("icacls")
        .arg(path)
        .args(args)
        .reliable_output()
        .expect("icacls");
    assert!(output.status.success(), "icacls {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// What the system itself reports, independent of the code under test.
fn assert_owner_only_by_the_system(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let meta = std::fs::metadata(path).expect("metadata");
        let want = if meta.is_dir() { 0o700 } else { 0o600 };
        assert_eq!(
            meta.permissions().mode() & 0o777,
            want,
            "{}",
            path.display()
        );
        // SAFETY: geteuid has no preconditions.
        assert_eq!(meta.uid(), unsafe { libc::geteuid() });
    }
    #[cfg(windows)]
    {
        let listing = icacls(path, &[]);
        // One entry, for this user, not inherited ("(I)"), and no group.
        let user = std::env::var("USERNAME").expect("USERNAME");
        assert!(listing.contains(&user), "{listing}");
        for wider in ["Everyone", "BUILTIN\\Users", "Authenticated Users", "(I)"] {
            assert!(!listing.contains(wider), "{wider} in {listing}");
        }
    }
}

/// A file and a directory the store creates are owner-only, as the system
/// itself reports, and open; once broadened, opening the file and checking
/// the directory are refused as looser than owner-only.
///
/// @tag ah-key-custody approvals security
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn a_broadened_file_or_directory_is_refused_on_open() {
    use std::io::Write as _;
    let scratch = tempfile::tempdir().expect("tempdir");
    let dir = scratch.path().join("keys");
    owner_only::create_dir(&dir).expect("create the directory");
    assert_owner_only_by_the_system(&dir);
    let file = dir.join("front-end.key");
    let mut written = owner_only::create_new(&file).expect("create the file");
    written.write_all(b"key").expect("write");
    drop(written);
    assert_owner_only_by_the_system(&file);

    // The vacuity guard: before anything is broadened, both open.
    owner_only::open(&file).expect("an owner-only file opens");
    owner_only::check_dir(&dir).expect("an owner-only directory passes");
    owner_only::create_dir(&dir).expect("creating it again checks it, and it passes");

    broaden(&file);
    let refused = owner_only::open(&file).expect_err("a broadened file");
    assert!(owner_only::is_looser(&refused), "{refused}");
    assert!(refused.to_string().contains("owner-only"), "{refused}");
    assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);

    broaden(&dir);
    let refused = owner_only::check_dir(&dir).expect_err("a broadened directory");
    assert!(owner_only::is_looser(&refused), "{refused}");
    let refused = owner_only::create_dir(&dir).expect_err("an existing broadened directory");
    assert!(owner_only::is_looser(&refused), "{refused}");
}

/// A file created anew in an owner-only directory does not overwrite one
/// that exists.
///
/// @tag ah-key-custody approvals security
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn creating_a_file_that_exists_is_refused() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let dir = scratch.path().join("keys");
    owner_only::create_dir(&dir).expect("dir");
    let file = dir.join("a.key");
    drop(owner_only::create_new(&file).expect("first"));
    let again = owner_only::create_new(&file).expect_err("second");
    assert_eq!(again.kind(), std::io::ErrorKind::AlreadyExists);
}

/// Windows: a key file whose DACL inherits again from its directory's
/// parent is refused, even with no new entry of its own.
///
/// @tag ah-key-custody approvals security windows
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[cfg(windows)]
#[test]
fn a_file_inheriting_again_is_refused() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let dir = scratch.path().join("keys");
    owner_only::create_dir(&dir).expect("dir");
    let file = dir.join("a.key");
    drop(owner_only::create_new(&file).expect("file"));
    owner_only::open(&file).expect("owner-only first");
    icacls(&file, &["/inheritance:e"]);
    let refused = owner_only::open(&file).expect_err("inheriting");
    assert!(owner_only::is_looser(&refused), "{refused}");
}
