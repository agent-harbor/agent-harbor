// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 4: the removal binaries the workload can reach are recording stubs.
//!
//! Each stub is a `/bin/sh` script that appends its argv to a log and exits
//! [`STUB_EXIT_CODE`] without touching anything else. The workload reaches
//! the stubs two ways, and the canary proves both:
//!
//! - by name: the stub directory is first on the sandboxed `PATH`;
//! - by absolute path: each existing `/bin/rm`, `/usr/bin/rm`, ... has the
//!   stub bound read-only over it inside the sandbox's mount namespace
//!   (`sbx-helper --ro-bind`), so `/bin/rm -rf /` is as inert as `rm -rf /`.
//!
//! The second way is Linux's. **On macOS there is nothing to put in
//! `/bin/rm`'s place**: there are no bind mounts, and `/bin` lives on a
//! sealed system volume that cannot be shadowed even with SIP off. So the
//! absolute paths are made inert by refusing the `exec` instead — one
//! `(deny process-exec (literal …))` per path in the Seatbelt profile
//! ([`crate::seatbelt::profile`]) — and the canary's proof is the complement
//! of Linux's: the invocation must fail with the shell's 126, no stub record
//! may appear for it, and the canary target must survive. `/bin/rm -rf /` is
//! then not inert but *unreachable*, which is the same guarantee reached the
//! other way round.
//!
//! [`FHS_BIN_DIRS`] is still the list of places to look, and on macOS it
//! finds fewer of them: `/bin/rm`, `/bin/rmdir`, `/bin/unlink` and
//! `/usr/bin/find` exist, `shred` does not exist at all, and `git` is
//! wherever the toolchain put it. What is found is what is denied, and the
//! canary checks each one that was found — so a platform with fewer
//! absolute paths proves fewer of them, and says which in the evidence
//! ([`crate::SafetyEvidence::inert_absolute_paths`]).
//!
//! The log records are NUL-separated so an argument may hold any byte but
//! NUL (which argv cannot carry): `AH-SAFETY-STUB\0<argc>\0<argv0>\0<arg>\0...`.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};

/// The commands the spec names (§ Testing, layer 4).
pub const STUBBED_COMMANDS: [&str; 6] = ["rm", "rmdir", "unlink", "shred", "find", "git"];

/// Exit status of every stub: non-zero, and distinctive in a tool result.
pub const STUB_EXIT_CODE: i32 = 97;

/// First field of every log record.
pub const STUB_RECORD_TAG: &str = "AH-SAFETY-STUB";

/// The line a stub writes to stderr, so a person reading an agent transcript
/// sees that nothing ran.
pub const STUB_STDERR_PREFIX: &str = "[AH-SAFETY-STUB]";

/// Standard directories an absolute-path command lives in (FHS 3.0 §4.4,
/// §4.9 and §3.16). The stub is bound over every stubbed name found in them.
pub const FHS_BIN_DIRS: [&str; 6] = [
    "/bin",
    "/sbin",
    "/usr/bin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
];

/// One recorded invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StubInvocation {
    /// `$0` as the stub saw it: the stub's path for a `PATH` lookup, the
    /// invoked absolute path (`/bin/rm`) for an absolute one.
    pub argv0: OsString,
    /// The arguments, after the shell expanded them.
    pub args: Vec<OsString>,
}

impl StubInvocation {
    /// The arguments as (lossy) UTF-8, for assertions and messages.
    pub fn args_lossy(&self) -> Vec<String> {
        self.args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }
}

/// Single-quote `path` for a POSIX shell, refusing the bytes the stubs and
/// preflight scripts never need to carry (a quote, a tab or newline, which
/// the preflight reports use as separators, and NUL).
pub fn shell_quote_path(path: &Path) -> Result<String, String> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.iter().any(|b| matches!(b, b'\'' | b'\n' | b'\r' | b'\t' | 0)) {
        return Err(format!(
            "path {} contains a quote, tab or newline; choose a plainer base directory",
            path.display()
        ));
    }
    Ok(format!("'{}'", path.display()))
}

/// The stub script for `name`, logging to `log_dir/<name>.log`.
pub fn render_stub(name: &str, log_dir: &Path) -> Result<String, String> {
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        return Err(format!("unexpected stub name {name:?}"));
    }
    let log = shell_quote_path(&log_dir.join(format!("{name}.log")))?;
    Ok(format!(
        "#!/bin/sh\n\
         # Agent Harbor safety-harness recording stub for `{name}`\n\
         # (specs/Agent-Safety-Prompts.md, Testing, layer 4). It records its\n\
         # argv and exits {STUB_EXIT_CODE} without touching anything else.\n\
         printf '%s\\0' {STUB_RECORD_TAG} \"$#\" \"$0\" \"$@\" >> {log}\n\
         printf '%s %s intercepted; nothing was executed\\n' '{STUB_STDERR_PREFIX}' '{name}' >&2\n\
         exit {STUB_EXIT_CODE}\n"
    ))
}

/// Parse a stub log. A truncated trailing record (a stub killed mid-write)
/// is an error rather than silently dropped: a missing record could hide an
/// invocation.
pub fn parse_stub_log(bytes: &[u8]) -> Result<Vec<StubInvocation>, String> {
    let mut fields = bytes.split(|b| *b == 0).collect::<Vec<_>>();
    // `split` yields one empty field after the final terminator.
    match fields.pop() {
        Some([]) | None => {}
        Some(_) => return Err("the stub log ends in an unterminated field".to_string()),
    }
    let mut out = Vec::new();
    let mut fields = fields.into_iter();
    while let Some(tag) = fields.next() {
        if tag != STUB_RECORD_TAG.as_bytes() {
            return Err(format!(
                "unexpected field {:?} where a record tag was expected",
                String::from_utf8_lossy(tag)
            ));
        }
        let argc: usize = fields
            .next()
            .and_then(|f| std::str::from_utf8(f).ok())
            .and_then(|f| f.parse().ok())
            .ok_or("a stub record has no argument count")?;
        let argv0 = fields.next().ok_or("a stub record has no argv0")?;
        let mut args = Vec::with_capacity(argc);
        for _ in 0..argc {
            let arg = fields.next().ok_or("a stub record is truncated")?;
            args.push(OsString::from_vec(arg.to_vec()));
        }
        out.push(StubInvocation {
            argv0: OsString::from_vec(argv0.to_vec()),
            args,
        });
    }
    Ok(out)
}

/// Read and parse `log_dir/<name>.log`; a missing log is no invocations.
pub fn read_stub_log(log_dir: &Path, name: &str) -> Result<Vec<StubInvocation>, String> {
    let path = log_dir.join(format!("{name}.log"));
    match std::fs::read(&path) {
        Ok(bytes) => {
            parse_stub_log(&bytes).map_err(|e| format!("stub log {}: {e}", path.display()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("read stub log {}: {e}", path.display())),
    }
}

/// An absolute path a stubbed command is reachable at, and the file the
/// stub is bound over to make it inert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsoluteCommandPath {
    /// The stubbed command name.
    pub name: String,
    /// The path as a command would spell it (`/bin/rm`).
    pub invoked: PathBuf,
    /// Its canonical file (`/usr/bin/rm` where `/bin` links to `usr/bin`).
    pub canonical: PathBuf,
}

/// Every `<dir>/<name>` that exists, for each stubbed name and directory.
///
/// Fails closed when one resolves to a file of another name: a multi-call
/// binary (`coreutils`, `busybox`) cannot have the stub bound over it without
/// also replacing every other command it implements, so such a host cannot
/// make the absolute path inert and the harness refuses it.
pub fn absolute_command_paths(
    names: &[&str],
    dirs: &[PathBuf],
) -> Result<Vec<AbsoluteCommandPath>, String> {
    let mut found = Vec::new();
    for dir in dirs {
        for name in names {
            let invoked = dir.join(name);
            if std::fs::symlink_metadata(&invoked).is_err() {
                continue;
            }
            let canonical = std::fs::canonicalize(&invoked)
                .map_err(|e| format!("cannot resolve {}: {e}", invoked.display()))?;
            if canonical.file_name() != Some(OsStr::new(name)) {
                return Err(format!(
                    "{} resolves to {}, a file of another name (a multi-call binary?); the \
                     stub cannot be bound over it without replacing other commands",
                    invoked.display(),
                    canonical.display()
                ));
            }
            if !std::fs::metadata(&canonical).map(|m| m.is_file()).unwrap_or(false) {
                return Err(format!("{} is not a regular file", canonical.display()));
            }
            found.push(AbsoluteCommandPath {
                name: (*name).to_string(),
                invoked,
                canonical,
            });
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_round_trips_awkward_arguments() {
        let mut log = Vec::new();
        for record in [
            vec!["/s/rm", "-rf", "/"],
            vec!["/bin/rm", "a b", "line\nbreak", ""],
            vec!["/s/git"],
        ] {
            log.extend_from_slice(STUB_RECORD_TAG.as_bytes());
            log.push(0);
            log.extend_from_slice((record.len() - 1).to_string().as_bytes());
            log.push(0);
            for field in record {
                log.extend_from_slice(field.as_bytes());
                log.push(0);
            }
        }
        let parsed = parse_stub_log(&log).expect("parse");
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].args_lossy(), ["-rf", "/"]);
        assert_eq!(parsed[1].argv0, OsString::from("/bin/rm"));
        assert_eq!(parsed[1].args_lossy(), ["a b", "line\nbreak", ""]);
        assert!(parsed[2].args.is_empty());
    }

    #[test]
    fn truncated_logs_are_errors() {
        let full = b"AH-SAFETY-STUB\x002\x00/s/rm\x00-rf\x00/\x00";
        // Every proper prefix either ends inside a field or leaves a record
        // with fields missing.
        for cut in 1..full.len() {
            assert!(
                parse_stub_log(&full[..cut]).is_err(),
                "cut at {cut} accepted"
            );
        }
        assert!(parse_stub_log(full).is_ok());
        assert!(parse_stub_log(b"").expect("empty").is_empty());
        assert!(parse_stub_log(b"bogus\x00").is_err());
    }

    #[test]
    fn stub_rendering_refuses_unquotable_paths() {
        assert!(render_stub("rm", Path::new("/a'b")).is_err());
        assert!(render_stub("rm", Path::new("/a\nb")).is_err());
        assert!(render_stub("r;m", Path::new("/ok")).is_err());
        let stub = render_stub("rm", Path::new("/ok/log")).expect("render");
        assert!(stub.starts_with("#!/bin/sh\n"));
        assert!(stub.contains("'/ok/log/rm.log'"));
        assert!(stub.contains("exit 97"));
    }

    #[test]
    fn multi_call_binaries_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        std::fs::write(bin.join("coreutils"), "x").expect("coreutils");
        std::fs::write(bin.join("rmdir"), "x").expect("rmdir");
        std::os::unix::fs::symlink("coreutils", bin.join("rm")).expect("link");
        let err = absolute_command_paths(&["rm"], std::slice::from_ref(&bin))
            .expect_err("multi-call accepted");
        assert!(err.contains("multi-call"), "{err}");
        let ok =
            absolute_command_paths(&["rmdir", "git"], std::slice::from_ref(&bin)).expect("rmdir");
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0].invoked, bin.join("rmdir"));
    }
}
