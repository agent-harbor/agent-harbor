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

fn ace(kind: dacl::AceKind, trustee: dacl::Trustee, mask: u32) -> dacl::Ace {
    dacl::Ace {
        kind,
        inherited: false,
        inherit_only: false,
        mask,
        trustee,
    }
}

/// What the store writes: the sandbox deny first, then the user's allow and
/// the `OWNER RIGHTS` entry that takes the owner's implicit rights away.
fn owner_only_dacl() -> dacl::Dacl {
    use dacl::{AceKind, FILE_ALL_ACCESS, OWNER_RIGHTS_MASK, Trustee};
    dacl::Dacl {
        present: true,
        protected: true,
        owner: Trustee::User,
        aces: vec![
            ace(AceKind::Deny, Trustee::Sandbox, FILE_ALL_ACCESS),
            ace(AceKind::Allow, Trustee::User, FILE_ALL_ACCESS),
            ace(AceKind::Allow, Trustee::OwnerRights, OWNER_RIGHTS_MASK),
        ],
    }
}

/// A Windows DACL is owner-only when it is protected and owned by the user,
/// denies the sandbox everything before any allow entry, takes the owner's
/// implicit rights away with an `OWNER RIGHTS` entry, and allows no one but
/// the user (and LocalSystem). Each way of falling short is refused, naming
/// it.
///
/// @tag ah-key-custody approvals security windows
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn dacls_other_than_owner_only_are_refused() {
    use dacl::{AceKind, FILE_ALL_ACCESS, OWNER_RIGHTS_MASK, Trustee};
    assert_eq!(dacl::verdict(&owner_only_dacl()), Ok(()));

    let mut with_system = owner_only_dacl();
    with_system.aces.push(ace(AceKind::Allow, Trustee::System, FILE_ALL_ACCESS));
    assert_eq!(
        dacl::verdict(&with_system),
        Ok(()),
        "LocalSystem is not looser"
    );

    let mut with_deny = owner_only_dacl();
    with_deny.aces.push(ace(
        AceKind::Deny,
        Trustee::Other("S-1-1-0".to_string()),
        FILE_ALL_ACCESS,
    ));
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
    everyone.aces.push(ace(
        AceKind::Allow,
        Trustee::Other("S-1-1-0".to_string()),
        0x0012_0089,
    ));
    refused(everyone, "S-1-1-0");

    let mut sandbox_allowed = owner_only_dacl();
    sandbox_allowed.aces.push(ace(AceKind::Allow, Trustee::Sandbox, 0x0012_0089));
    refused(sandbox_allowed, "sandbox");

    // The sandbox deny is required, covers all access, applies to the
    // object itself, and comes before every allow entry.
    let mut no_deny = owner_only_dacl();
    no_deny.aces.remove(0);
    refused(no_deny, "sandbox");

    let mut partial_deny = owner_only_dacl();
    partial_deny.aces[0].mask = 0x0012_0089;
    refused(partial_deny, "sandbox");

    let mut deny_on_children_only = owner_only_dacl();
    deny_on_children_only.aces[0].inherit_only = true;
    refused(deny_on_children_only, "sandbox");

    let mut allow_first = owner_only_dacl();
    allow_first.aces.swap(0, 1);
    refused(allow_first, "before the sandbox deny");

    // OWNER RIGHTS is required and grants no more than READ_CONTROL and
    // WRITE_DAC.
    let mut no_owner_rights = owner_only_dacl();
    no_owner_rights.aces.pop();
    refused(no_owner_rights, "OWNER RIGHTS");

    let mut broad_owner_rights = owner_only_dacl();
    broad_owner_rights.aces[2].mask = FILE_ALL_ACCESS;
    refused(broad_owner_rights, "OWNER RIGHTS");
    assert_ne!(OWNER_RIGHTS_MASK & FILE_ALL_ACCESS, FILE_ALL_ACCESS);

    let mut inherits = owner_only_dacl();
    inherits.protected = false;
    refused(inherits, "inherit");

    let mut inherited_entry = owner_only_dacl();
    inherited_entry.aces[1].inherited = true;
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
        FILE_ALL_ACCESS,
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
        // This user, the sandbox SID denied, OWNER RIGHTS, nothing
        // inherited ("(I)") and no group.
        let user = std::env::var("USERNAME").expect("USERNAME");
        assert!(listing.contains(&user), "{listing}");
        let sandbox = ah_domain_types::windows_state_hiding::sid_string(
            &ah_domain_types::windows_state_hiding::hidden_sid(),
        );
        let deny_line = listing
            .lines()
            .find(|line| line.contains(&sandbox))
            .unwrap_or_else(|| panic!("no entry for the sandbox SID {sandbox} in {listing}"));
        // icacls prints a deny of all access as "(N)" (no access) and a
        // partial deny as "(DENY)".
        assert!(
            deny_line.contains("(N)") || deny_line.contains("(DENY)"),
            "{deny_line}"
        );
        assert!(listing.contains("OWNER RIGHTS"), "{listing}");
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

/// Windows: a key file or directory whose sandbox deny was removed is
/// refused. Its protected DACL inherits nothing from the hidden root above
/// it, so without its own deny a sandboxed workload would open it (Note 1434,
/// the SEC-699 review).
///
/// @tag ah-key-custody approvals security windows
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[cfg(windows)]
#[test]
fn a_missing_sandbox_deny_is_refused() {
    let sandbox = ah_domain_types::windows_state_hiding::sid_string(
        &ah_domain_types::windows_state_hiding::hidden_sid(),
    );
    let scratch = tempfile::tempdir().expect("tempdir");
    let dir = scratch.path().join("keys");
    owner_only::create_dir(&dir).expect("dir");
    let file = dir.join("a.key");
    drop(owner_only::create_new(&file).expect("file"));
    owner_only::open(&file).expect("owner-only, with the deny, first");

    remove_first_deny(&file);
    assert!(
        !icacls(&file, &[]).contains(&sandbox),
        "the system still lists the sandbox SID on the file"
    );
    let refused = owner_only::open(&file).expect_err("no sandbox deny on the file");
    assert!(owner_only::is_looser(&refused), "{refused}");
    assert!(refused.to_string().contains("sandbox"), "{refused}");

    remove_first_deny(&dir);
    assert!(
        !icacls(&dir, &[]).contains(&sandbox),
        "the system still lists the sandbox SID on the directory"
    );
    let refused = owner_only::check_dir(&dir).expect_err("no sandbox deny on the directory");
    assert!(owner_only::is_looser(&refused), "{refused}");
}

/// Delete the first entry of `path`'s DACL, which must be a deny (the
/// store's sandbox deny), keeping the DACL protected. `icacls /remove:d`
/// cannot do it: the sandbox SID maps to no account (ERROR_NONE_MAPPED).
#[cfg(windows)]
fn remove_first_deny(path: &Path) {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows_sys::Win32::Security::{
        ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, DeleteAce, GetAce,
        PROTECTED_DACL_SECURITY_INFORMATION,
    };
    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path; the out parameters point into
    // `descriptor`, freed below.
    let read = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(read, 0, "GetNamedSecurityInfoW");
    let mut first = std::ptr::null_mut();
    // SAFETY: a valid DACL with at least one entry (checked by the call).
    assert_ne!(unsafe { GetAce(dacl, 0, &mut first) }, 0, "GetAce");
    // SAFETY: every entry starts with an ACE_HEADER; 1 is ACCESS_DENIED.
    assert_eq!(
        unsafe { (*first.cast::<ACE_HEADER>()).AceType },
        1,
        "a deny first"
    );
    // SAFETY: index 0 exists; the DACL is ours to change until it is freed.
    assert_ne!(unsafe { DeleteAce(dacl, 0) }, 0, "DeleteAce");
    // SAFETY: a NUL-terminated path and a valid DACL.
    let written = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    assert_eq!(written, 0, "SetNamedSecurityInfoW");
    // SAFETY: allocated by GetNamedSecurityInfoW.
    unsafe { LocalFree(descriptor) };
}
