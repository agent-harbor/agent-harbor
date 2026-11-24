// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's CA key as a **systemd credential** (decision Q62).
//!
//! Normative text: `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key
//! custody, "A headless Linux proxy host". A headless Linux proxy host has no
//! unlocked Secret Service after a reboot, so there the operator keeps the
//! key as an encrypted systemd credential: `systemd-creds encrypt
//! --name=agent-harbor.llm-proxy-ca-key` (bound to the host key and, where
//! there is one, the TPM2), loaded into the service with
//! `LoadCredentialEncrypted=agent-harbor.llm-proxy-ca-key:<path>`. The
//! service manager decrypts it at every start, unattended, into the unit's
//! private credentials directory and exports that directory as
//! `$CREDENTIALS_DIRECTORY`
//! (<https://systemd.io/CREDENTIALS/>,
//! <https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Credentials>).
//!
//! This module only **reads** `$CREDENTIALS_DIRECTORY/agent-harbor.llm-proxy-ca-key`,
//! and, under the same rules, any other credential of the unit by name
//! ([`SystemdCredential::named`]: the vault passphrase
//! `agent-harbor.vault-passphrase` of the custodian's unattended sync,
//! decision Q75 of `specs/Vault-Account-Registry.md`); nothing here (or in its
//! callers) writes a credential anywhere. It refuses a
//! credential that is not protected the way the service manager protects
//! one, so a key that other users can read is never used as if it were in
//! custody:
//!
//! - the directory must be absolute, a real directory (not a symlink), owned
//!   by root or by this process's user, not writable by group or others and
//!   not accessible to others at all (opened with `O_NOFOLLOW` and checked
//!   through the open descriptor);
//! - the file must be a regular file (opened with `O_NOFOLLOW` relative to
//!   that descriptor and checked through its own), owned by root or by this
//!   process's user, writable by nobody but its owner and accessible to no
//!   "other".
//!   Group read is accepted only on a root-owned file: systemd gives a
//!   service user access to a root-owned credential through a POSIX ACL entry,
//!   and `stat` then reports the ACL mask in the group bits
//!   (`src/core/exec-credential.c`, `write_credential()`: `fchmod(0400)` then
//!   `fd_add_uid_acl_permission(uid, ACL_READ)`, falling back to `fchown`).
//!   A credential owned by this process's user (the `fchown` fallback) must
//!   have no group bit, as `ca-key.pem` must not.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

/// The name of the CA key credential: the credential id of
/// `LoadCredentialEncrypted=` and the `--name=` given to `systemd-creds
/// encrypt` (the service manager refuses a credential whose embedded name
/// differs from the id it is loaded under).
pub const CA_KEY_CREDENTIAL_NAME: &str = "agent-harbor.llm-proxy-ca-key";

/// The variable through which the service manager names the unit's
/// credentials directory.
pub const CREDENTIALS_DIRECTORY_ENV: &str = "CREDENTIALS_DIRECTORY";

/// The largest credential read. A PEM private key is a few kilobytes; the
/// service manager itself caps a credential at 1 MiB.
const MAX_CREDENTIAL_BYTES: u64 = 64 * 1024;

/// Reading the CA key credential failed, or the credential is not protected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    /// `$CREDENTIALS_DIRECTORY` is not an absolute path.
    #[error("${CREDENTIALS_DIRECTORY_ENV} ({dir}) is not an absolute path")]
    NotAbsolute {
        /// The value.
        dir: PathBuf,
    },
    /// An I/O step failed.
    #[error("{action} {path}: {reason}")]
    Io {
        /// What was being done.
        action: &'static str,
        /// The file or directory.
        path: PathBuf,
        /// The error.
        reason: String,
    },
    /// The directory or file is not protected as the service manager
    /// protects a credential.
    #[error(
        "{path} (mode {mode:o}, owner uid {owner}) is not protected like a systemd credential: \
         {why}"
    )]
    NotProtected {
        /// The file or directory.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
        /// Its owner.
        owner: u32,
        /// Which rule it breaks.
        why: &'static str,
    },
    /// The credential is larger than any PEM key or passphrase.
    #[error(
        "{path} is larger than {MAX_CREDENTIAL_BYTES} bytes, more than any credential read here"
    )]
    TooLarge {
        /// The file.
        path: PathBuf,
    },
    /// The credential is not text (a PEM key, a passphrase).
    #[error("{path} is not text")]
    NotText {
        /// The file.
        path: PathBuf,
    },
}

/// A credential of the unit this process runs in: the file of its name in a
/// credentials directory. By default the CA key ([`CA_KEY_CREDENTIAL_NAME`]);
/// [`Self::named`] reads another one with the same rules (the vault
/// passphrase of the custodian's unattended sync, decision Q75 of
/// `specs/Vault-Account-Registry.md`).
#[derive(Clone, PartialEq, Eq)]
pub struct SystemdCredential {
    dir: PathBuf,
    name: &'static str,
}

impl fmt::Debug for SystemdCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemdCredential").field("path", &self.path()).finish()
    }
}

impl SystemdCredential {
    /// The credential in the directory `$CREDENTIALS_DIRECTORY` names, when
    /// the variable is set and not empty (the service manager sets it only
    /// for a unit that loads credentials).
    pub fn from_env() -> Option<Self> {
        Self::from_env_value(ah_proc_contain::server_secrets::var_os(
            CREDENTIALS_DIRECTORY_ENV,
        ))
    }

    /// [`Self::from_env`] for an explicit value of the variable.
    pub fn from_env_value(value: Option<OsString>) -> Option<Self> {
        value
            .filter(|value| !value.is_empty())
            .map(|dir| Self::in_dir(PathBuf::from(dir)))
    }

    /// The credential in `dir` (tests, and callers that resolved the
    /// directory themselves).
    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self::named(dir, CA_KEY_CREDENTIAL_NAME)
    }

    /// The credential `name` in `dir`.
    pub fn named(dir: impl Into<PathBuf>, name: &'static str) -> Self {
        Self {
            dir: dir.into(),
            name,
        }
    }

    /// The credential `name` in the directory `$CREDENTIALS_DIRECTORY`
    /// names, when the variable is set and not empty.
    pub fn named_from_env(name: &'static str) -> Option<Self> {
        Self::from_env().map(|credential| Self::named(credential.dir, name))
    }

    /// The credentials directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The credential's file.
    pub fn path(&self) -> PathBuf {
        self.dir.join(self.name)
    }

    /// The credential's name.
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Whether the credential's file exists (a symlink counts, so that
    /// [`Self::read`] refuses it rather than the caller ignoring it).
    pub fn exists(&self) -> bool {
        std::fs::symlink_metadata(self.path()).is_ok()
    }

    /// The PEM key in the credential; `Ok(None)` when the directory holds no
    /// such credential (the unit loads other credentials only). An error
    /// when the credential exists but cannot be read or is not protected.
    pub fn read(&self) -> Result<Option<Zeroizing<String>>, CredentialError> {
        if !self.dir.is_absolute() {
            return Err(CredentialError::NotAbsolute {
                dir: self.dir.clone(),
            });
        }
        if !self.exists() {
            return Ok(None);
        }
        read_protected(&self.dir, self.name, &self.path()).map(Some)
    }
}

/// The effective user id of this process.
#[cfg(unix)]
fn effective_uid() -> u32 {
    // SAFETY: geteuid(2) takes no arguments, cannot fail and touches no
    // memory of ours (https://pubs.opengroup.org/onlinepubs/9699919799/functions/geteuid.html).
    unsafe { libc::geteuid() }
}

/// Whether a credentials directory with `mode` and `owner` is protected for
/// a process running as `euid`; the broken rule otherwise.
#[cfg(unix)]
pub(crate) fn directory_protection(mode: u32, owner: u32, euid: u32) -> Result<(), &'static str> {
    if owner != 0 && owner != euid {
        return Err("it is owned by another user");
    }
    if mode & 0o022 != 0 {
        return Err("it is writable by group or others");
    }
    if mode & 0o007 != 0 {
        return Err("it is accessible to others");
    }
    Ok(())
}

/// Whether a credential file with `mode` and `owner` is protected for a
/// process running as `euid`; the broken rule otherwise. See the module
/// documentation for why group read is accepted on a root-owned file only.
#[cfg(unix)]
pub(crate) fn file_protection(mode: u32, owner: u32, euid: u32) -> Result<(), &'static str> {
    if owner != 0 && owner != euid {
        return Err("it is owned by another user");
    }
    if mode & 0o022 != 0 {
        return Err("it is writable by group or others");
    }
    if mode & 0o007 != 0 {
        return Err("it is readable by others");
    }
    if owner != 0 && mode & 0o070 != 0 {
        return Err("it is accessible to its group");
    }
    if mode & 0o030 != 0 {
        return Err("its group may write or execute it");
    }
    Ok(())
}

#[cfg(unix)]
fn read_protected(
    dir: &Path,
    name: &str,
    path: &Path,
) -> Result<Zeroizing<String>, CredentialError> {
    use std::io::Read as _;
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use zeroize::Zeroize as _;

    let io = |action: &'static str, path: &Path| {
        let path = path.to_path_buf();
        move |error: std::io::Error| CredentialError::Io {
            action,
            path,
            reason: error.to_string(),
        }
    };
    let euid = effective_uid();

    // The directory is opened (O_DIRECTORY | O_NOFOLLOW refuse a symlink and
    // anything but a directory) and checked through its descriptor, and the
    // credential is opened relative to that descriptor, so a directory
    // swapped after the check is never the one read from
    // (https://pubs.opengroup.org/onlinepubs/9699919799/functions/openat.html).
    let dir_handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(dir)
        .map_err(|error| CredentialError::Io {
            action: "open",
            path: dir.to_path_buf(),
            reason: format!("{error} (a symlink or a non-directory is refused)"),
        })?;
    let dir_metadata = dir_handle.metadata().map_err(io("stat", dir))?;
    let dir_mode = dir_metadata.mode() & 0o7777;
    directory_protection(dir_mode, dir_metadata.uid(), euid).map_err(|why| {
        CredentialError::NotProtected {
            path: dir.to_path_buf(),
            mode: dir_mode,
            owner: dir_metadata.uid(),
            why,
        }
    })?;

    // O_NOFOLLOW refuses a symlink and O_NONBLOCK keeps a FIFO from blocking
    // the open; the checks run on the open descriptor, so the file cannot be
    // swapped between check and read.
    let name = std::ffi::CString::new(name).map_err(|_| CredentialError::Io {
        action: "open",
        path: path.to_path_buf(),
        reason: "the credential name holds a NUL byte".to_string(),
    })?;
    // SAFETY: openat(2) gets a directory descriptor owned by `dir_handle`,
    // which outlives the call, and a NUL-terminated name; it touches no
    // other memory of ours, and its result is checked before use.
    let fd = unsafe {
        libc::openat(
            dir_handle.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io("open", path)(std::io::Error::last_os_error()));
    }
    // SAFETY: `fd` was just returned by openat(2) and nothing else owns it,
    // so the File closes it exactly once.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let metadata = file.metadata().map_err(io("stat", path))?;
    if !metadata.file_type().is_file() {
        return Err(CredentialError::Io {
            action: "open",
            path: path.to_path_buf(),
            reason: "not a regular file".to_string(),
        });
    }
    let mode = metadata.mode() & 0o7777;
    file_protection(mode, metadata.uid(), euid).map_err(|why| CredentialError::NotProtected {
        path: path.to_path_buf(),
        mode,
        owner: metadata.uid(),
        why,
    })?;
    if metadata.len() > MAX_CREDENTIAL_BYTES {
        return Err(CredentialError::TooLarge {
            path: path.to_path_buf(),
        });
    }
    // The buffer is allocated once at the largest size read, so reading
    // never reallocates it and leaves a copy of the key behind unzeroized.
    let limit = MAX_CREDENTIAL_BYTES + 1;
    let mut bytes = Zeroizing::new(Vec::with_capacity(
        usize::try_from(limit).unwrap_or(usize::MAX),
    ));
    (&mut file).take(limit).read_to_end(&mut bytes).map_err(io("read", path))?;
    if bytes.len() as u64 > MAX_CREDENTIAL_BYTES {
        return Err(CredentialError::TooLarge {
            path: path.to_path_buf(),
        });
    }
    // The bytes move into the String instead of being copied; a buffer that
    // is not text is zeroized before it is dropped.
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(error) => {
            error.into_bytes().zeroize();
            Err(CredentialError::NotText {
                path: path.to_path_buf(),
            })
        }
    }
}

#[cfg(not(unix))]
fn read_protected(
    dir: &Path,
    _name: &str,
    _path: &Path,
) -> Result<Zeroizing<String>, CredentialError> {
    // systemd credentials exist on Linux only.
    Err(CredentialError::Io {
        action: "open",
        path: dir.to_path_buf(),
        reason: "systemd credentials are not supported on this platform".to_string(),
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    const KEY: &str =
        "-----BEGIN PRIVATE KEY-----\nTEST-ONLY-NOT-A-KEY\n-----END PRIVATE KEY-----\n";

    fn set_mode(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }

    /// A credentials directory as the service manager's `fchown` fallback
    /// leaves it for a service running as this user: `0700` directory,
    /// `0400` file.
    fn credentials_dir() -> (tempfile::TempDir, SystemdCredential) {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = temp.path().join("credentials");
        std::fs::create_dir(&dir).expect("mkdir");
        set_mode(&dir, 0o700);
        let credential = SystemdCredential::in_dir(&dir);
        std::fs::write(credential.path(), KEY).expect("write");
        set_mode(&credential.path(), 0o400);
        (temp, credential)
    }

    #[test]
    fn reads_a_protected_credential() {
        let (_temp, credential) = credentials_dir();
        assert_eq!(
            credential.read().expect("read").expect("present").as_str(),
            KEY
        );
    }

    /// Another credential of the unit, by name, is read with the same rules
    /// (decision Q75: the vault passphrase).
    #[test]
    fn a_named_credential_is_read_with_the_same_rules() {
        let (_temp, ca) = credentials_dir();
        let named = SystemdCredential::named(ca.dir(), "agent-harbor.vault-passphrase");
        assert_eq!(named.name(), "agent-harbor.vault-passphrase");
        assert!(named.read().expect("read").is_none(), "absent");
        std::fs::write(named.path(), "test-only-passphrase\n").expect("write");
        set_mode(&named.path(), 0o640);
        assert!(matches!(
            named.read(),
            Err(CredentialError::NotProtected { .. })
        ));
        set_mode(&named.path(), 0o400);
        assert_eq!(
            named.read().expect("read").expect("present").as_str(),
            "test-only-passphrase\n"
        );
        assert_eq!(
            SystemdCredential::named(
                SystemdCredential::from_env_value(Some(OsString::from("/run/credentials/x")))
                    .expect("set")
                    .dir(),
                "agent-harbor.vault-passphrase"
            )
            .path(),
            Path::new("/run/credentials/x/agent-harbor.vault-passphrase")
        );
    }

    #[test]
    fn an_absent_credential_is_none_not_an_error() {
        let (_temp, credential) = credentials_dir();
        std::fs::remove_file(credential.path()).expect("remove");
        assert!(credential.read().expect("read").is_none());
    }

    #[test]
    fn env_value_selects_the_directory_and_ignores_empty() {
        assert_eq!(SystemdCredential::from_env_value(None), None);
        assert_eq!(
            SystemdCredential::from_env_value(Some(OsString::new())),
            None
        );
        let credential =
            SystemdCredential::from_env_value(Some(OsString::from("/run/credentials/x.service")))
                .expect("set");
        assert_eq!(
            credential.path(),
            Path::new("/run/credentials/x.service/agent-harbor.llm-proxy-ca-key")
        );
    }

    #[test]
    fn a_relative_directory_is_refused() {
        let credential = SystemdCredential::in_dir("relative/credentials");
        assert!(matches!(
            credential.read(),
            Err(CredentialError::NotAbsolute { .. })
        ));
    }

    #[test]
    fn group_or_world_readable_credentials_are_refused() {
        for mode in [0o440, 0o404, 0o444, 0o600 | 0o020, 0o640] {
            let (_temp, credential) = credentials_dir();
            set_mode(&credential.path(), mode);
            let error = credential.read().expect_err("refused");
            assert!(
                matches!(error, CredentialError::NotProtected { .. }),
                "{mode:o}: {error}"
            );
            assert!(
                !error.to_string().contains("TEST-ONLY-NOT-A-KEY"),
                "{error}"
            );
        }
    }

    #[test]
    fn an_open_or_writable_directory_is_refused() {
        for mode in [0o701, 0o705, 0o770, 0o755] {
            let (_temp, credential) = credentials_dir();
            set_mode(credential.dir(), mode);
            let error = credential.read().expect_err("refused");
            assert!(
                matches!(error, CredentialError::NotProtected { .. }),
                "{mode:o}: {error}"
            );
            set_mode(credential.dir(), 0o700);
        }
    }

    #[test]
    fn a_symlinked_credential_or_directory_is_refused() {
        let (temp, credential) = credentials_dir();
        let elsewhere = temp.path().join("elsewhere.pem");
        std::fs::write(&elsewhere, KEY).expect("write");
        set_mode(&elsewhere, 0o400);
        std::fs::remove_file(credential.path()).expect("remove");
        std::os::unix::fs::symlink(&elsewhere, credential.path()).expect("symlink");
        assert!(matches!(credential.read(), Err(CredentialError::Io { .. })));

        let link = temp.path().join("link-to-credentials");
        std::os::unix::fs::symlink(credential.dir(), &link).expect("symlink dir");
        assert!(matches!(
            SystemdCredential::in_dir(&link).read(),
            Err(CredentialError::Io { .. })
        ));
    }

    #[test]
    fn a_credential_that_is_not_a_regular_file_is_refused() {
        let (_temp, credential) = credentials_dir();
        std::fs::remove_file(credential.path()).expect("remove");
        std::fs::create_dir(credential.path()).expect("mkdir in its place");
        set_mode(&credential.path(), 0o500);
        let error = credential.read().expect_err("refused");
        assert!(
            matches!(&error, CredentialError::Io { reason, .. } if reason.contains("regular")),
            "{error}"
        );
    }

    #[test]
    fn an_oversized_or_binary_credential_is_refused() {
        let (_temp, credential) = credentials_dir();
        set_mode(&credential.path(), 0o600);
        std::fs::write(credential.path(), vec![b'a'; 64 * 1024 + 1]).expect("write");
        assert!(matches!(
            credential.read(),
            Err(CredentialError::TooLarge { .. })
        ));
        std::fs::write(credential.path(), [0xff, 0xfe, 0x00]).expect("write");
        assert!(matches!(
            credential.read(),
            Err(CredentialError::NotText { .. })
        ));
    }

    /// The ownership rules that a test cannot create files for: a root-owned
    /// credential shared through an ACL (group bits = the ACL mask) is
    /// accepted; another user's never.
    #[test]
    fn protection_rules_by_owner() {
        let euid = 1000;
        // systemd's ACL path: root-owned, 0400 plus `user:<svc>:r--`, so the
        // group bits show the mask `r--`.
        assert_eq!(file_protection(0o440, 0, euid), Ok(()));
        assert_eq!(file_protection(0o400, 0, euid), Ok(()));
        // The fchown fallback: owned by the service user, 0400.
        assert_eq!(file_protection(0o400, euid, euid), Ok(()));
        assert!(file_protection(0o440, euid, euid).is_err());
        assert!(file_protection(0o400, 1001, euid).is_err());
        assert!(file_protection(0o444, 0, euid).is_err());
        assert!(file_protection(0o460, 0, euid).is_err());
        // A proxy running as root.
        assert_eq!(file_protection(0o400, 0, 0), Ok(()));
        // The credentials directory: 0500 with an ACL (mask r-x) or 0500/0700.
        assert_eq!(directory_protection(0o550, 0, euid), Ok(()));
        assert_eq!(directory_protection(0o500, euid, euid), Ok(()));
        assert!(directory_protection(0o555, 0, euid).is_err());
        assert!(directory_protection(0o570, 0, euid).is_err());
        assert!(directory_protection(0o500, 1001, euid).is_err());
    }
}
