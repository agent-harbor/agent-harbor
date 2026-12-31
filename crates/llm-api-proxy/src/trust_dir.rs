// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two directories of a local capture launch (`raw-tls-mitm-launch`).
//!
//! - The **out-dir** (`--out-dir`) holds what the wrapper records about the
//!   session: the captures, the request log, the ledgers, the recovery bodies,
//!   the launcher metadata and the child's stdout and stderr. Only this
//!   wrapper writes it, and only readers outside the agent's sandbox read it
//!   (the recorder's fallback, the daemon's ledger reader, the fixtures tool;
//!   `specs/LLM-Request-Capture.md` LRC-REQ8).
//! - The **trust directory** (`--trust-dir`) is the one directory the wrapper
//!   hands to its child: the per-session CA certificate (`ca.pem`), the
//!   augmented bundle the child's trust variables name (`ca-bundle.pem`,
//!   [`crate::trust_env`]) and the connect-redirect debug logs the shims write
//!   below `AH_RAW_TLS_MITM_OUT_DIR`. Nothing in it is secret: the CA's
//!   signing key stays in this process ([`crate::mitm::write_ca_cert_to_dir`]).
//!   Without the flag it is the out-dir.
//!
//! The out-dir may be an **inherited directory descriptor**, given as
//! `/proc/self/fd/<n>`. When this wrapper runs inside the agent's sandbox, its
//! launcher can open the session's directory outside the sandbox and pass the
//! descriptor down: the wrapper writes there through it, and needs no path to
//! the directory inside the sandbox.
//! Every path the wrapper derives from the out-dir then starts with that
//! prefix and resolves through the descriptor, so the writers need no change.
//! Three things keep the descriptor the wrapper's alone
//! ([`withhold_inherited_out_dir`]):
//!
//! - it is made close-on-exec before anything is spawned, so the agent and
//!   every process the agent starts never inherit it;
//! - the launch is refused while this process is dumpable: the
//!   `/proc/<pid>/fd/<n>` entry of a dumpable process opens the directory for
//!   any process of the same account that can see it, the agent included.
//!   This module only reads the flag: a process that takes an inherited
//!   out-dir clears it before it starts any thread, and a process that has
//!   not cleared it is refused;
//! - a trust directory is required, because the child cannot open a path
//!   below the wrapper's `/proc/self/fd`.
//!
//! Any other path below `/proc/self/fd` or `/dev/fd` is refused as an
//! out-dir or a trust directory ([`names_a_descriptor`]).

use std::io;
use std::path::{Component, Path, PathBuf};

/// Where an inherited descriptor is named: an out-dir of the form
/// `/proc/self/fd/<n>` is the wrapper's descriptor `<n>`.
pub const INHERITED_FD_DIR: &str = "/proc/self/fd";

/// The directories whose entries name this process's own descriptors.
const DESCRIPTOR_DIRS: [&str; 2] = [INHERITED_FD_DIR, "/dev/fd"];

/// Whether `path` lies below a directory that names this process's own
/// descriptors (`/proc/self/fd`, `/dev/fd`), in any form.
pub fn names_a_descriptor(path: &Path) -> bool {
    DESCRIPTOR_DIRS.iter().any(|dir| path.starts_with(dir))
}

/// The descriptor number when `path` names an inherited descriptor
/// (`/proc/self/fd/<n>`, nothing below it), else `None`.
pub fn inherited_fd(path: &Path) -> Option<i32> {
    let rest = path.strip_prefix(INHERITED_FD_DIR).ok()?;
    let mut components = rest.components();
    let Some(Component::Normal(name)) = components.next() else {
        return None;
    };
    if components.next().is_some() {
        return None;
    }
    let name = name.to_str()?;
    if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    name.parse().ok()
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Check the form of the two directories and, when the out-dir is an
/// inherited descriptor, keep that descriptor from every process this launch
/// spawns. Called before the launch has any other effect, and before it
/// spawns anything.
///
/// Refuses: a relative trust directory, or one that names a descriptor (the
/// child opens it by name); an out-dir that names a descriptor in any form
/// but `/proc/self/fd/<n>`; an inherited out-dir without a trust directory;
/// an inherited descriptor that is not an open directory; and an inherited
/// out-dir while this process is dumpable (see the module documentation). An
/// inherited out-dir is supported on Linux only.
pub fn withhold_inherited_out_dir(out_dir: &Path, trust_dir: Option<&Path>) -> io::Result<()> {
    if let Some(trust_dir) = trust_dir {
        if !trust_dir.is_absolute() {
            return Err(invalid(format!(
                "--trust-dir {} is not an absolute path",
                trust_dir.display()
            )));
        }
        if names_a_descriptor(trust_dir) {
            return Err(invalid(format!(
                "--trust-dir {} names a descriptor of this process; the child opens the \
                 trust directory by name",
                trust_dir.display()
            )));
        }
    }
    let Some(fd) = inherited_fd(out_dir) else {
        if names_a_descriptor(out_dir) {
            return Err(invalid(format!(
                "--out-dir {} names a descriptor; the form taken is {INHERITED_FD_DIR}/<n>",
                out_dir.display()
            )));
        }
        return Ok(());
    };
    if trust_dir.is_none() {
        return Err(invalid(format!(
            "--out-dir {} is an inherited descriptor, which the child cannot open: \
             --trust-dir is required",
            out_dir.display()
        )));
    }
    withhold_inherited_dir(fd)
}

#[cfg(target_os = "linux")]
fn withhold_inherited_dir(fd: i32) -> io::Result<()> {
    // SAFETY: PR_GET_DUMPABLE reads a flag of this process; the extra
    // arguments are ignored.
    let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE, 0, 0, 0, 0) };
    if dumpable < 0 {
        return Err(io::Error::last_os_error());
    }
    if dumpable != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the out-dir is an inherited descriptor, and this process is dumpable: its \
             /proc entry would open the directory for the agent",
        ));
    }
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` writes a `stat` into the buffer it is given, which is
    // large enough, and reads nothing else.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstat` succeeded, so it initialized the buffer.
    let stat = unsafe { stat.assume_init() };
    if (stat.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return Err(invalid(format!(
            "the out-dir's inherited descriptor {fd} is not a directory"
        )));
    }
    // SAFETY: F_GETFD and F_SETFD read and set the descriptor flags of `fd`,
    // which `fstat` has just shown to be open.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn withhold_inherited_dir(fd: i32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        format!("an inherited out-dir descriptor ({fd}) is supported on Linux only"),
    ))
}

/// The trust directory of a launch, ready for the CA certificate: the
/// `--trust-dir` given, created if missing and held for the launch like the
/// out-dir ([`crate::capture_dir::hold_launch_dir`]), or the out-dir itself
/// when none is given. Its mode is left to the caller: the child may run
/// under another uid ([`crate::mitm::write_ca_cert_to_dir`]).
pub struct TrustDir {
    path: PathBuf,
    _hold: Option<crate::capture_dir::LaunchDirHold>,
}

impl TrustDir {
    /// The directory the child is handed.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Make the trust directory of a launch ([`TrustDir`]). Call
/// [`withhold_inherited_out_dir`] first: it checks the flag's form.
pub fn prepare_trust_dir(out_dir: &Path, trust_dir: Option<&Path>) -> io::Result<TrustDir> {
    let Some(trust_dir) = trust_dir else {
        return Ok(TrustDir {
            path: out_dir.to_path_buf(),
            _hold: None,
        });
    };
    std::fs::create_dir_all(trust_dir)?;
    Ok(TrustDir {
        path: trust_dir.to_path_buf(),
        _hold: crate::capture_dir::hold_launch_dir_or_warn(trust_dir),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inherited_descriptor_is_named_by_proc_self_fd_and_a_number() {
        assert_eq!(inherited_fd(Path::new("/proc/self/fd/7")), Some(7));
        assert_eq!(inherited_fd(Path::new("/proc/self/fd/12/")), Some(12));
        for not_one in [
            "/proc/self/fd",
            "/proc/self/fd/7/ca.pem",
            "/proc/self/fd/x7",
            "/proc/self/fd/-1",
            "/proc/1/fd/7",
            "/dev/fd/7",
            "proc/self/fd/7",
            "/home/u/.cache/agent-harbor/request-capture/claude/s1",
        ] {
            assert_eq!(inherited_fd(Path::new(not_one)), None, "{not_one}");
        }
    }

    #[test]
    fn without_a_trust_directory_the_child_is_handed_the_out_dir() {
        let out = tempfile::tempdir().unwrap();
        withhold_inherited_out_dir(out.path(), None).unwrap();
        let trust = prepare_trust_dir(out.path(), None).unwrap();
        assert_eq!(trust.path(), out.path());
    }

    #[test]
    fn a_trust_directory_is_created_and_handed_to_the_child() {
        let out = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let wanted = base.path().join("launch").join("trust");
        withhold_inherited_out_dir(out.path(), Some(&wanted)).unwrap();
        let trust = prepare_trust_dir(out.path(), Some(&wanted)).unwrap();
        assert_eq!(trust.path(), wanted.as_path());
        assert!(wanted.is_dir());
    }

    #[test]
    fn a_trust_directory_the_child_cannot_open_by_name_is_refused() {
        let out = tempfile::tempdir().unwrap();
        for refused in [
            "relative/trust",
            "/proc/self/fd/9",
            "/proc/self/fd/9/trust",
            "/dev/fd/9",
        ] {
            let error = withhold_inherited_out_dir(out.path(), Some(Path::new(refused)))
                .expect_err(refused);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{refused}");
        }
    }

    #[test]
    fn an_out_dir_naming_a_descriptor_in_another_form_is_refused() {
        let trust = tempfile::tempdir().unwrap();
        for refused in [
            "/dev/fd/9",
            "/proc/self/fd/9/captures",
            "/proc/self/fd/99999999999",
            "/proc/self/fd",
        ] {
            let error = withhold_inherited_out_dir(Path::new(refused), Some(trust.path()))
                .expect_err(refused);
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{refused}");
        }
    }

    #[test]
    fn an_inherited_out_dir_without_a_trust_directory_is_refused() {
        let error = withhold_inherited_out_dir(Path::new("/proc/self/fd/9"), None).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }

    /// The checks of an inherited out-dir change this process (dumpability)
    /// or depend on it, so they run in a re-executed copy of this test binary,
    /// one role per run, and report through the exit status.
    #[cfg(target_os = "linux")]
    mod inherited {
        use super::super::*;
        use std::os::unix::ffi::OsStrExt as _;

        const ROLE_ENV: &str = "LLM_API_PROXY_TRUST_DIR_TEST_ROLE";
        const TEST_NAME: &str = "trust_dir::tests::inherited::roles";

        /// An open directory descriptor without close-on-exec, as a launcher
        /// passes it.
        fn open_inheritable_dir(dir: &Path) -> i32 {
            let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
            // SAFETY: a valid NUL-terminated path; O_CLOEXEC deliberately not set.
            let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY) };
            assert!(fd >= 0, "open {}", dir.display());
            fd
        }

        fn has_cloexec(fd: i32) -> bool {
            // SAFETY: reads the flags of a descriptor this test opened.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
            flags >= 0 && flags & libc::FD_CLOEXEC != 0
        }

        fn drop_dumpable() {
            // SAFETY: changes a flag of this (re-executed, single-purpose) process.
            assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
        }

        fn run_role(role: &str) -> std::process::ExitStatus {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST_NAME, "--nocapture", "--test-threads", "1"])
                .env(ROLE_ENV, role)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
        }

        /// One role per re-executed run; exit status 0 means the role's
        /// expectation held, 3 that it did not.
        #[test]
        fn roles() {
            let Ok(role) = std::env::var(ROLE_ENV) else {
                return;
            };
            let dir = tempfile::tempdir().unwrap();
            let trust = dir.path().join("trust");
            let held = match role.as_str() {
                // Non-dumpable: the descriptor is accepted and made close-on-exec.
                "withheld" => {
                    drop_dumpable();
                    let fd = open_inheritable_dir(dir.path());
                    let out = PathBuf::from(format!("{INHERITED_FD_DIR}/{fd}"));
                    withhold_inherited_out_dir(&out, Some(&trust)).is_ok() && has_cloexec(fd)
                }
                // Dumpable (the default): refused, and the descriptor untouched.
                "dumpable" => {
                    let fd = open_inheritable_dir(dir.path());
                    let out = PathBuf::from(format!("{INHERITED_FD_DIR}/{fd}"));
                    let refused = withhold_inherited_out_dir(&out, Some(&trust))
                        .is_err_and(|e| e.kind() == io::ErrorKind::PermissionDenied);
                    refused && !has_cloexec(fd)
                }
                // A descriptor of a regular file is not an out-dir.
                "file" => {
                    drop_dumpable();
                    let file = dir.path().join("plain");
                    std::fs::write(&file, b"x").unwrap();
                    let path = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
                    // SAFETY: a valid NUL-terminated path.
                    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY) };
                    assert!(fd >= 0);
                    let out = PathBuf::from(format!("{INHERITED_FD_DIR}/{fd}"));
                    withhold_inherited_out_dir(&out, Some(&trust))
                        .is_err_and(|e| e.kind() == io::ErrorKind::InvalidInput)
                }
                other => panic!("unknown role {other}"),
            };
            // `exit` runs no destructors: remove the folder first.
            drop(dir);
            std::process::exit(if held { 0 } else { 3 });
        }

        #[test]
        fn a_non_dumpable_launch_keeps_its_inherited_out_dir_from_the_child() {
            assert!(run_role("withheld").success());
        }

        #[test]
        fn a_dumpable_launch_refuses_an_inherited_out_dir() {
            assert!(run_role("dumpable").success());
        }

        #[test]
        fn an_inherited_descriptor_that_is_not_a_directory_is_refused() {
            assert!(run_role("file").success());
        }
    }
}
