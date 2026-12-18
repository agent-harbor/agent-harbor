// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may arm and redeem an elevation, and what the elevated child inherits
//! (`specs/Sandboxing/Privileged-Daemon.md` § "Elevation is armed only by the
//! daemon's own user or root").
//!
//! `RegisterDecisionToken` arms a single-use elevation and `RunElevated`
//! redeems it. Before this module a peer that is neither root nor the
//! daemon's own user (any member of the socket's group, or a sandboxed agent
//! holding the socket) could register a token for its own uid and redeem it.
//! A root daemon then ran the peer's argv in the host's namespaces, with no
//! sandbox, in the environment and working directory the peer chose: a
//! sandbox escape with no human approval. Now:
//!
//! - both requests are served only to a peer whose kernel-reported uid is 0
//!   or the daemon's effective uid ([`authorize_elevation_peer`]); a peer
//!   whose credentials could not be read is refused;
//! - a token records the uid that registered it, and is redeemed only if
//!   that uid could have registered it ([`registrant_may_arm`]);
//! - the child's environment is fixed by the daemon ([`elevated_child_env`]);
//!   the request's `env` is not used, except a terminal type;
//! - the child's working directory is the requested one only when it is
//!   absolute and reached with no symlink in any component
//!   ([`open_elevated_cwd`]); the child enters it through that descriptor;
//! - an `argv[0]` override is accepted only when it names the program the
//!   token authorises ([`bound_arg0`]), so a multi-call binary cannot be
//!   steered to a different applet than the approved command names.

use std::ffi::{CStr, OsStr};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use crate::server::PeerCred;

/// The `PATH` of an elevated child: system directories only, like sudo's
/// `secure_path`. A bare program name in `argv[0]` resolves through it, never
/// through a path the peer chose.
pub(crate) const ELEVATED_CHILD_PATH: &str =
    "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The one request variable an elevated child may keep, after
/// [`is_plain_term`] checks it: the terminal type, which a PTY session needs
/// and which names no file.
const KEPT_TERM: &str = "TERM";

/// Whether the daemon's own effective uid is `uid`.
fn is_daemon_euid(uid: u32) -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    uid == unsafe { libc::geteuid() }
}

/// Whether a token registered by `registrant_uid` may be redeemed: the
/// registrant must have been root or the daemon's own user. Registration
/// already refuses anyone else; this re-checks it when the token is used.
pub(crate) fn registrant_may_arm(registrant_uid: u32) -> bool {
    registrant_uid == 0 || is_daemon_euid(registrant_uid)
}

/// Authorise a peer to arm (`RegisterDecisionToken`) or redeem
/// (`RunElevated`) an elevation. Only root and the daemon's own user may; any
/// other peer, and a peer whose credentials the kernel did not report, is
/// refused before anything is registered or spawned.
pub(crate) fn authorize_elevation_peer(
    request_name: &str,
    peer_cred: Option<PeerCred>,
) -> Result<(), String> {
    match peer_cred {
        Some(peer) if registrant_may_arm(peer.uid) => Ok(()),
        Some(peer) => Err(format!(
            "{request_name} refused: only root or the daemon's own user may arm or run an \
             elevation (peer uid {})",
            peer.uid
        )),
        None => Err(format!(
            "{request_name} refused: the peer's credentials could not be verified"
        )),
    }
}

/// Open the working directory a `RunElevated` request names, for the child
/// to enter by descriptor. An empty `workdir` means `/`. The path must be
/// absolute, hold no `.` or `..` component, and be reached with no symlink in
/// any component (`containment::open_no_symlinks`), so a path the requester
/// can redirect never decides where an elevated child starts.
pub(crate) fn open_elevated_cwd(workdir: &[u8]) -> Result<OwnedFd, String> {
    let path = if workdir.is_empty() {
        Path::new("/")
    } else {
        Path::new(OsStr::from_bytes(workdir))
    };
    crate::containment::open_no_symlinks(path, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
        .map_err(|error| {
            format!(
                "RunElevated refused: working directory {} must be absolute and reached with \
                 no symlink: {error}",
                path.display()
            )
        })
}

/// The `argv[0]` an elevated child is given. Without an override it is the
/// program itself. An override is accepted only when its file name is the
/// program's (the broker passes what the user typed: `ls` or `./ls` for
/// `/usr/bin/ls`); anything else is refused, because a multi-call binary
/// picks what it does by the file name in `argv[0]`, and the token
/// authorises the program, not a name the request chose. The directory part
/// of an accepted override selects nothing: the program is `argv[0]` of the
/// authorised command, resolved by the daemon.
pub(crate) fn bound_arg0(program: &str, requested: Option<&str>) -> Result<Option<String>, String> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    let file_name = |path: &str| Path::new(path).file_name().map(|name| name.to_owned());
    let program_name = file_name(program);
    if program_name.is_some() && file_name(requested) == program_name {
        Ok(Some(requested.to_string()))
    } else {
        Err(format!(
            "RunElevated refused: argv[0] override {requested:?} does not name the program \
             {program:?}"
        ))
    }
}

/// Whether `value` is a plain terminal type (`xterm-256color`): short, and
/// letters, digits, `.`, `_`, `+` and `-` only.
fn is_plain_term(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-'))
}

/// The fields of the password database an elevated child's environment uses.
struct Passwd {
    name: String,
    home: String,
    shell: String,
}

/// `uid`'s password database entry, or `None` when it is unknown.
fn lookup_passwd(uid: u32) -> Option<Passwd> {
    let mut buf = vec![0u8; 16 * 1024];
    // SAFETY: `passwd` is plain data; getpwuid_r fills it or leaves `result`
    // null, and its strings point into `buf`, which outlives their use here.
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let ret = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };
    if ret != 0 || result.is_null() {
        return None;
    }
    let field = |ptr: *const libc::c_char| {
        if ptr.is_null() {
            None
        } else {
            // SAFETY: a non-null field of a filled entry is a C string in `buf`.
            Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned())
        }
    };
    // SAFETY: `result` points at `passwd`, filled above.
    let entry = unsafe { &*result };
    Some(Passwd {
        name: field(entry.pw_name)?,
        home: field(entry.pw_dir).unwrap_or_else(|| "/".to_string()),
        shell: field(entry.pw_shell).unwrap_or_else(|| "/bin/sh".to_string()),
    })
}

/// The whole environment of an elevated child running as `uid`, chosen by
/// the daemon: [`ELEVATED_CHILD_PATH`]; `HOME`, `USER`, `LOGNAME` and `SHELL`
/// from the password database (only `HOME=/` when `uid` has no entry); and
/// the request's `TERM` when it is a plain terminal type. Nothing else from
/// the request is kept: no `LD_*`, no `PATH`, no `IFS`, no `ENV`.
pub(crate) fn elevated_child_env(
    uid: u32,
    requested: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env = vec![("PATH".to_string(), ELEVATED_CHILD_PATH.to_string())];
    match lookup_passwd(uid) {
        Some(entry) => {
            env.push(("HOME".to_string(), entry.home));
            env.push(("USER".to_string(), entry.name.clone()));
            env.push(("LOGNAME".to_string(), entry.name));
            env.push(("SHELL".to_string(), entry.shell));
        }
        None => env.push(("HOME".to_string(), "/".to_string())),
    }
    if let Some((_, term)) = requested
        .iter()
        .rev()
        .find(|(key, value)| key == KEPT_TERM && is_plain_term(value))
    {
        env.push((KEPT_TERM.to_string(), term.clone()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own_uid() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    #[test]
    fn root_and_the_daemons_own_user_may_arm_an_elevation() {
        assert!(
            authorize_elevation_peer("RegisterDecisionToken", Some(PeerCred::new(0, 0))).is_ok()
        );
        assert!(
            authorize_elevation_peer("RegisterDecisionToken", Some(PeerCred::new(own_uid(), 0)))
                .is_ok()
        );
    }

    #[test]
    fn any_other_peer_and_an_unverified_peer_are_refused() {
        let stranger = own_uid().wrapping_add(1).max(1);
        let refused =
            authorize_elevation_peer("RunElevated", Some(PeerCred::new(stranger, stranger)))
                .expect_err("a stranger peer must be refused");
        assert!(refused.starts_with("RunElevated refused:"), "{refused}");
        assert!(authorize_elevation_peer("RunElevated", None).is_err());
        assert!(!registrant_may_arm(stranger));
    }

    #[test]
    fn an_arg0_override_must_name_the_program() {
        assert_eq!(bound_arg0("/usr/bin/ls", None), Ok(None));
        assert_eq!(
            bound_arg0("/usr/bin/ls", Some("ls")),
            Ok(Some("ls".to_string()))
        );
        assert_eq!(
            bound_arg0("/usr/bin/ls", Some("/usr/bin/ls")),
            Ok(Some("/usr/bin/ls".to_string()))
        );
        assert_eq!(
            bound_arg0("/usr/bin/ls", Some("./ls")),
            Ok(Some("./ls".to_string()))
        );
        assert!(bound_arg0("/bin/busybox", Some("rm")).is_err());
        assert!(bound_arg0("/usr/bin/ls", Some("")).is_err());
    }

    #[test]
    fn the_child_env_keeps_nothing_of_the_request_but_a_plain_term() {
        let requested = vec![
            ("PATH".to_string(), "/home/peer/bin".to_string()),
            ("LD_PRELOAD".to_string(), "/home/peer/evil.so".to_string()),
            ("HOME".to_string(), "/home/peer".to_string()),
            ("TERM".to_string(), "xterm-256color".to_string()),
        ];
        let env = elevated_child_env(own_uid(), &requested);
        let get = |key: &str| env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(get("PATH"), Some(ELEVATED_CHILD_PATH));
        assert_eq!(get("LD_PRELOAD"), None);
        assert_ne!(get("HOME"), Some("/home/peer"));
        assert_eq!(get("TERM"), Some("xterm-256color"));

        let odd_term = vec![("TERM".to_string(), "../../tmp/x".to_string())];
        let env = elevated_child_env(own_uid(), &odd_term);
        assert!(env.iter().all(|(k, _)| k != "TERM"), "{env:?}");
    }
}
