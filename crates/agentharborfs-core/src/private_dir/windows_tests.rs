// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Real-ACL tests of the private-directory decision on Windows (#639): real
//! directories, the Windows security API, and what Windows records, read
//! back as SDDL by name, independently of the code under test.
//!
//! Each test first builds the hazard: a parent directory that hands
//! `Authenticated Users: Modify` to every directory created below it, as a
//! default volume root does. It also checks that a plain `create_dir` there
//! really inherits that entry, so a pass cannot come from a parent that was
//! private anyway.
//!
//! Selected on Windows CI by `ci.yml`'s `test-rust-windows` job
//! (`just test-rust-shard 1 1`, the whole workspace); locally:
//! `just test-rust-package-focused agentharborfs-core private_dir::windows_tests`.
//!
//! Every test writes its log under the system temp directory and prints the
//! path only on failure.

use super::windows::{WindowsAcl, current_user_sid};
use super::*;
use crate::session_backstore::{
    INTERPOSE_SESSION_PREFIX, INTERPOSE_SESSIONS_DIR, SessionBackstore,
};
use std::fs::File;
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt;
use std::process::Command;
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, HLOCAL, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
    GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};

/// A well-formed SID no account of this machine has: the "current user" the
/// refusal test judges as, so that the real owner is someone else.
const NOT_THIS_USER: &str = "S-1-5-21-1000000001-1000000002-1000000003-1001";

/// `icacls`'s `M` (Modify), as a default volume root grants it to
/// `Authenticated Users`.
const MODIFY_HEX: &str = "0x1301bf";

/// Per-test log file; its path is reported by every assertion message.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("agentharborfs-core-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Frees memory the system `LocalAlloc`ed for us.
struct Local(*mut core::ffi::c_void);

impl Drop for Local {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: memory the system allocated with `LocalAlloc`.
            unsafe { LocalFree(self.0 as HLOCAL) };
        }
    }
}

/// A NUL-terminated UTF-16 string as a `String`.
///
/// # Safety
///
/// `text` points to a NUL-terminated UTF-16 string.
unsafe fn from_wide_ptr(text: *const u16) -> String {
    let mut len = 0usize;
    // SAFETY: the caller's contract.
    while unsafe { *text.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units precede the NUL.
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) })
}

/// A SID or SDDL SID alias (`SY`, `BA`, `AU`, `LA`, …) in canonical
/// `S-1-…` form, as Windows itself converts it.
fn canonical_sid(token: &str) -> String {
    let text = wide(std::ffi::OsStr::new(token));
    let mut sid: PSID = std::ptr::null_mut();
    // SAFETY: a NUL-terminated string; the SID is freed by `_sid`.
    let ok = unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) };
    assert_ne!(
        ok,
        0,
        "ConvertStringSidToSidW({token}): {}",
        io::Error::last_os_error()
    );
    let _sid = Local(sid);
    let mut out: *mut u16 = std::ptr::null_mut();
    // SAFETY: the SID above; the string is freed by `_out`.
    let ok = unsafe { ConvertSidToStringSidW(sid, &mut out) };
    assert_ne!(
        ok,
        0,
        "ConvertSidToStringSidW({token}): {}",
        io::Error::last_os_error()
    );
    let _out = Local(out.cast());
    // SAFETY: a NUL-terminated string from `ConvertSidToStringSidW`.
    unsafe { from_wide_ptr(out) }
}

/// The owner and DACL of `path`, as SDDL, read by name.
fn sddl_of(path: &Path) -> String {
    let name = wide(path.as_os_str());
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a NUL-terminated path; the descriptor is freed by `_sd`.
    let rc = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(
        rc,
        ERROR_SUCCESS,
        "GetNamedSecurityInfoW({}): {}",
        path.display(),
        io::Error::from_raw_os_error(rc as i32)
    );
    let _sd = Local(descriptor);
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: the descriptor above; the string is freed by `_text`.
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut text,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(
        ok,
        0,
        "SDDL of {}: {}",
        path.display(),
        io::Error::last_os_error()
    );
    let _text = Local(text.cast());
    // SAFETY: a NUL-terminated string from the conversion above.
    unsafe { from_wide_ptr(text) }
}

/// An SDDL string, taken apart for assertions.
struct Sddl {
    owner: String,
    /// `D:<flags>`, e.g. `D:PAI`.
    dacl_flags: String,
    /// Each ACE as `[type, flags, rights, object, inherit-object, trustee]`,
    /// the trustee canonicalised to `S-1-…`.
    aces: Vec<Vec<String>>,
}

impl Sddl {
    fn parse(sddl: &str) -> Self {
        let owner_start = sddl.find("O:").map(|at| at + 2).expect("owner in SDDL");
        let dacl_at = sddl.find("D:").expect("DACL in SDDL");
        let owner = canonical_sid(&sddl[owner_start..dacl_at]);
        let dacl = &sddl[dacl_at..];
        let flags_end = dacl.find('(').unwrap_or(dacl.len());
        let aces = dacl[flags_end..]
            .split(')')
            .filter_map(|ace| ace.strip_prefix('('))
            .map(|ace| {
                let mut fields: Vec<String> = ace.split(';').map(str::to_string).collect();
                if let Some(trustee) = fields.last_mut() {
                    *trustee = canonical_sid(trustee);
                }
                fields
            })
            .collect();
        Self {
            owner,
            dacl_flags: dacl[..flags_end].to_string(),
            aces,
        }
    }

    fn protected(&self) -> bool {
        self.dacl_flags.contains('P')
    }

    fn grants(&self, sid: &str) -> bool {
        self.aces.iter().any(|ace| {
            ace.first().is_some_and(|t| t == "A") && ace.last().is_some_and(|t| t == sid)
        })
    }
}

/// `path`'s DACL is the private one for `user`: protected, and exactly one
/// `FullControl` allow entry, `OICI` and not inherited, for each of the
/// user, `SYSTEM` and Administrators.
fn assert_private(path: &Path, user: &str, log: &mut TestLog) -> Sddl {
    let text = sddl_of(path);
    log.line(format!("{}: {text}", path.display()));
    let sddl = Sddl::parse(&text);
    assert!(
        sddl.protected(),
        "{} is not protected: {text} ({log})",
        path.display()
    );
    let mut trustees: Vec<&str> = sddl.aces.iter().map(|ace| ace[5].as_str()).collect();
    trustees.sort_unstable();
    let mut expected = vec![user, SYSTEM_SID, ADMINISTRATORS_SID];
    expected.sort_unstable();
    expected.dedup();
    assert_eq!(trustees, expected, "{}: {text} ({log})", path.display());
    for ace in &sddl.aces {
        assert_eq!(
            (ace[0].as_str(), ace[1].as_str(), ace[2].as_str()),
            ("A", "OICI", "FA"),
            "{}: {text} ({log})",
            path.display()
        );
    }
    sddl
}

/// Make `dir` hand `Authenticated Users: Modify` to everything created
/// below it, as a default volume root does, keeping the user's own access.
fn hand_out_modify_to_authenticated_users(dir: &Path, user: &str, log: &mut TestLog) {
    let sddl =
        format!("D:(A;OICI;FA;;;{user})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;{MODIFY_HEX};;;AU)");
    let text = wide(std::ffi::OsStr::new(&sddl));
    let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: NUL-terminated SDDL; the descriptor is freed by `_sd`.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(ok, 0, "{sddl}: {}", io::Error::last_os_error());
    let _sd = Local(descriptor);
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl: *mut ACL = std::ptr::null_mut();
    // SAFETY: the descriptor above; the DACL points into it.
    let ok =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };
    assert!(ok != 0 && present != 0, "DACL of {sddl}");
    let name = wide(dir.as_os_str());
    // SAFETY: a NUL-terminated path and the DACL above.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl,
            std::ptr::null(),
        )
    };
    assert_eq!(
        rc,
        ERROR_SUCCESS,
        "SetNamedSecurityInfoW({}): {rc}",
        dir.display()
    );
    log.line(format!("hazard parent {}: {}", dir.display(), sddl_of(dir)));
}

/// Make `sid` the owner of `path`.
fn set_owner(path: &Path, sid: &str) {
    let text = wide(std::ffi::OsStr::new(sid));
    let mut owner: PSID = std::ptr::null_mut();
    // SAFETY: a NUL-terminated SID string; the SID is freed by `_owner`.
    let ok = unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut owner) };
    assert_ne!(ok, 0, "{sid}: {}", io::Error::last_os_error());
    let _owner = Local(owner);
    let name = wide(path.as_os_str());
    // SAFETY: a NUL-terminated path and the SID above.
    let rc = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            owner,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(
        rc,
        ERROR_SUCCESS,
        "owner of {} := {sid}: {rc}",
        path.display()
    );
}

/// A temp directory standing in for a volume root with the default ACL,
/// and the proof that it hands out `Authenticated Users: Modify`.
fn hazardous_volume(user: &str, log: &mut TestLog) -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("temp dir");
    let volume = temp.path().join("volume");
    std::fs::create_dir(&volume).expect("volume dir");
    hand_out_modify_to_authenticated_users(&volume, user, log);
    let plain = volume.join("plain");
    std::fs::create_dir(&plain).expect("plain dir");
    let text = sddl_of(&plain);
    log.line(format!("plain child {}: {text}", plain.display()));
    let sddl = Sddl::parse(&text);
    assert!(
        sddl.grants(&canonical_sid("AU")) && !sddl.protected(),
        "precondition: a plain directory below the stand-in volume root must inherit \
         Authenticated Users: Modify: {text} ({log})"
    );
    (temp, volume)
}

#[test]
fn windows_a_missing_base_is_created_private_below_a_root_that_hands_out_modify() {
    let mut log = TestLog::new("windows_a_missing_base_is_created_private");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");

    let dir = ensure_private_dir_all(&base).unwrap_or_else(|e| panic!("{e} ({log})"));
    assert_eq!(dir.outcome(), PrivateDirOutcome::Created, "{log}");

    for path in [volume.join("AgentHarbor"), base.clone()] {
        let sddl = assert_private(&path, &user, &mut log);
        assert_eq!(
            sddl.owner,
            user,
            "{}: created owned by the user ({log})",
            path.display()
        );
    }
    // What is created inside inherits the private entries and nothing else.
    let lease = base.join("probe.lease");
    std::fs::write(&lease, b"probe").expect("write a file in the base");
    let text = sddl_of(&lease);
    log.line(format!("child file {}: {text}", lease.display()));
    assert!(
        !Sddl::parse(&text).grants(&canonical_sid("AU")),
        "{text} ({log})"
    );
}

#[test]
fn windows_a_held_base_cannot_be_renamed_away_until_it_is_released() {
    let mut log = TestLog::new("windows_a_held_base_cannot_be_renamed_away");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");
    let elsewhere = volume.join("AgentHarbor").join("renamed");

    // `SessionBackstore::create_in` holds its parent like this while it
    // creates the lease and the backstore in it.
    let held = ensure_private_dir_all(&base).unwrap_or_else(|e| panic!("{e} ({log})"));
    let refused = std::fs::rename(&base, &elsewhere);
    log.line(format!("rename while held: {refused:?}"));
    // `ERROR_SHARING_VIOLATION`: the rename asks for `DELETE`, which the
    // held handle does not share.
    assert_eq!(
        refused.as_ref().err().and_then(io::Error::raw_os_error),
        Some(32),
        "a held base must not be renamable: {refused:?} ({log})"
    );
    assert!(base.is_dir() && !elsewhere.exists(), "{log}");

    // Released, the same rename goes through: it was the handle that held.
    drop(held);
    std::fs::rename(&base, &elsewhere)
        .unwrap_or_else(|e| panic!("rename once released: {e} ({log})"));
    assert!(elsewhere.is_dir() && !base.exists(), "{log}");
}

#[test]
fn windows_an_existing_base_that_inherited_modify_is_tightened() {
    let mut log = TestLog::new("windows_an_existing_base_that_inherited_modify_is_tightened");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");
    // What the code before the fix did.
    std::fs::create_dir_all(&base).expect("plain base");
    let before = sddl_of(&base);
    log.line(format!("before: {before}"));
    assert!(
        Sddl::parse(&before).grants(&canonical_sid("AU")),
        "precondition: {before} ({log})"
    );

    let dir = ensure_private_dir_all(&base).unwrap_or_else(|e| panic!("{e} ({log})"));
    assert_eq!(dir.outcome(), PrivateDirOutcome::Tightened, "{log}");
    drop(dir);
    let sddl = assert_private(&base, &user, &mut log);
    assert!(
        sddl.owner == user || sddl.owner == ADMINISTRATORS_SID,
        "tightening keeps the owner: {} ({log})",
        sddl.owner
    );

    let again = ensure_private_dir_all(&base).unwrap_or_else(|e| panic!("{e} ({log})"));
    assert_eq!(again.outcome(), PrivateDirOutcome::AlreadyPrivate, "{log}");
}

#[test]
fn windows_a_base_owned_by_another_account_is_refused_and_left_alone() {
    let mut log = TestLog::new("windows_a_base_owned_by_another_account_is_refused");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");
    std::fs::create_dir_all(&base).expect("plain base");
    // Owned by this test's account for certain (an elevated token's
    // default owner would be Administrators) — and judged as another
    // account, for which this owner is foreign.
    set_owner(&base, &user);
    let before = sddl_of(&base);
    log.line(format!("before: {before}"));

    let err = ensure_private_dir_with(&WindowsAcl::judging_as(NOT_THIS_USER), &base)
        .expect_err("a base another account owns must be refused");
    log.line(format!("error: {err}"));
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err} ({log})");
    let message = err.to_string();
    assert!(
        message.contains(&base.display().to_string()),
        "names the path: {message} ({log})"
    );
    assert!(
        message.contains(&user),
        "names the owner: {message} ({log})"
    );
    assert_eq!(
        sddl_of(&base),
        before,
        "a refused directory is left alone ({log})"
    );
}

#[test]
fn windows_a_junction_in_place_of_the_base_is_refused() {
    let mut log = TestLog::new("windows_a_junction_in_place_of_the_base_is_refused");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let elsewhere = volume.join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("junction target");
    std::fs::create_dir(volume.join("AgentHarbor")).expect("parent");
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");
    // A junction needs no privilege, unlike a directory symbolic link.
    let status = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&base)
        .arg(&elsewhere)
        .status()
        .expect("run mklink");
    assert!(status.success(), "mklink /J failed: {status} ({log})");
    let target_before = sddl_of(&elsewhere);

    let err = ensure_private_dir_all(&base).expect_err("a junction must be refused");
    log.line(format!("error: {err}"));
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err} ({log})");
    assert!(
        err.to_string().contains(&base.display().to_string()),
        "{err} ({log})"
    );
    assert_eq!(
        sddl_of(&elsewhere),
        target_before,
        "the junction's target is untouched ({log})"
    );
}

#[test]
fn windows_session_backstores_are_created_in_private_directories() {
    let mut log = TestLog::new("windows_session_backstores_are_created_in_private_directories");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");
    // A base left by the code before the fix: the host session must
    // tighten it before creating anything in it.
    std::fs::create_dir_all(&base).expect("plain base");

    let host = SessionBackstore::create_in(&base, "ws-0123456789abcdef.host-")
        .unwrap_or_else(|e| panic!("host session: {e} ({log})"));
    let interpose =
        SessionBackstore::create_in(&base.join(INTERPOSE_SESSIONS_DIR), INTERPOSE_SESSION_PREFIX)
            .unwrap_or_else(|e| panic!("interpose session: {e} ({log})"));

    assert_private(&base, &user, &mut log);
    assert_private(&base.join(INTERPOSE_SESSIONS_DIR), &user, &mut log);
    let authenticated_users = canonical_sid("AU");
    for path in [
        host.root(),
        host.lease_path(),
        interpose.root(),
        interpose.lease_path(),
    ] {
        let text = sddl_of(path);
        log.line(format!("{}: {text}", path.display()));
        assert!(
            !Sddl::parse(&text).grants(&authenticated_users),
            "{} is open to Authenticated Users: {text} ({log})",
            path.display()
        );
    }
}

/// The store root the old code left below a base that inherited
/// `Authenticated Users: Modify` keeps that entry when the base is
/// tightened, so it is refused — not tightened — and left as it is. Deleted,
/// as the refusal says, it comes back private; and a root created inside the
/// private base afterwards is trusted as it is.
#[test]
fn windows_a_store_root_created_before_its_base_was_private_is_refused() {
    let mut log = TestLog::new("windows_a_store_root_created_before_its_base_was_private");
    let user = current_user_sid().expect("user SID");
    let (_temp, volume) = hazardous_volume(&user, &mut log);
    let base = volume.join("AgentHarbor").join("agentharborfs-backstores");
    let root = base.join("proj-0123456789abcdef");
    // What the code before the fix did.
    std::fs::create_dir_all(&root).expect("plain store root");
    let tightened = ensure_private_dir_all(&base).unwrap_or_else(|e| panic!("{e} ({log})"));
    assert_eq!(tightened.outcome(), PrivateDirOutcome::Tightened, "{log}");
    drop(tightened);
    let before = sddl_of(&root);
    log.line(format!("root once the base is tightened: {before}"));
    assert!(
        Sddl::parse(&before).grants(&canonical_sid("AU")),
        "precondition: tightening the base leaves the root's inherited entry: {before} ({log})"
    );

    let err = ensure_trusted_dir(&root).expect_err("a root other accounts could write to");
    log.line(format!("refused: {err}"));
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "{err} ({log})");
    assert!(
        err.to_string().contains(&root.display().to_string()),
        "the refusal names the root: {err} ({log})"
    );
    assert_eq!(
        sddl_of(&root),
        before,
        "a refused root is left as it was ({log})"
    );

    std::fs::remove_dir(&root).expect("delete the refused root");
    let created = ensure_trusted_dir(&root).unwrap_or_else(|e| panic!("{e} ({log})"));
    assert_eq!(created.outcome(), PrivateDirOutcome::Created, "{log}");
    drop(created);
    assert_private(&root, &user, &mut log);

    let sibling = base.join("proj-fedcba9876543210");
    std::fs::create_dir(&sibling).expect("a root created inside the private base");
    let inherited = ensure_trusted_dir(&sibling).unwrap_or_else(|e| panic!("{e} ({log})"));
    assert_eq!(
        inherited.outcome(),
        PrivateDirOutcome::AlreadyPrivate,
        "{log}"
    );
}
