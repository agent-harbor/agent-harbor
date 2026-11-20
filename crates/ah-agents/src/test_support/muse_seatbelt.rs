// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Seatbelt confinement of the real `muse` binary in tests (macOS).
//!
//! The real-binary Muse tests launch the installed `muse` with a throwaway
//! `HOME`, XDG roots and `TMPDIR`. On macOS that is not enough: Muse 1.4.15
//! keeps its session-name authority
//! (`Library/Application Support/Muse/session-name-authority/{authority.json,
//! session-names.db}`) under the account's home as the password database
//! names it (the binary imports `getpwuid`/`getpwuid_r`), not under `$HOME`,
//! and no environment variable, flag or setting relocates it
//! (specs/3rd-Party-Agents/Muse.md § "Outside HOME-relative XDG paths"). A
//! test run would therefore create and write that store in the developer's
//! real home.
//!
//! [`confine_real_muse`] writes a small wrapper script that `exec`s the real
//! binary under `/usr/bin/sandbox-exec` with a profile denying every read and
//! write under the real account's `Library/Application Support/Muse`. The
//! wrapper is passed to `MuseAgent::with_binary`, so the arguments and the
//! environment the launcher builds stay byte-identical; Seatbelt is inherited
//! by every process Muse starts (plugin commands, hooks, MCP servers, tools).
//! Muse 1.4.15 tolerates the denial: `exec` runs complete and the authority
//! appears nowhere.
//!
//! Elsewhere the real binary is returned unchanged: on Linux the authority
//! lives under the XDG data root (`~/.local/share/muse/session-name-authority`
//! on the hosts observed), which the synthetic XDG roots are expected to
//! relocate (inferred, not run-tested; see the spec section above).
//!
//! SBPL (the Scheme-like Seatbelt profile language) has no published
//! reference; the profile uses only the `(allow default)` / `(deny
//! file-read* file-write* (subpath "…"))` forms Apple's own profiles in
//! `/System/Library/Sandbox/Profiles` use, and a string literal escapes `\`
//! and `"` with a backslash as in Scheme
//! (<https://reverse.put.as/wp-content/uploads/2011/09/Apple-Sandbox-Guide-v1.0.pdf>).

use std::path::{Path, PathBuf};

/// The directory, relative to the account home, that Muse keeps on macOS
/// whatever `$HOME` says (its session-name authority lives in it).
pub const MUSE_ACCOUNT_DIR: &str = "Library/Application Support/Muse";

/// The Seatbelt launcher every macOS ships.
pub const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// The file name of the wrapper [`confine_real_muse`] writes.
pub const WRAPPER_NAME: &str = "muse-seatbelt";

/// The binary a real-binary test launches in place of `real_muse`.
///
/// On macOS it is a wrapper script written into `dir` (normally the test's
/// throwaway root) that runs `real_muse` with the real account's
/// [`MUSE_ACCOUNT_DIR`] denied. `Err` carries the reason the binary cannot be
/// confined (no `sandbox-exec`, no password-database entry, an unusable
/// path); the caller records a tracked skip with it rather than running Muse
/// unconfined. Elsewhere it is `real_muse` itself.
pub fn confine_real_muse(real_muse: &Path, dir: &Path) -> Result<PathBuf, String> {
    #[cfg(target_os = "macos")]
    {
        if !Path::new(SANDBOX_EXEC).is_file() {
            return Err(format!(
                "{SANDBOX_EXEC} is missing, so the real `muse` cannot be kept out of the real \
                 account's ~/{MUSE_ACCOUNT_DIR} (Muse resolves it from the password database, \
                 not $HOME); the test does not run it unconfined"
            ));
        }
        let home = account_home_from_password_database().ok_or_else(|| {
            "the password database has no home for this uid, so the real account's Muse \
             directory cannot be denied; the test does not run `muse` unconfined"
                .to_string()
        })?;
        write_seatbelt_wrapper(real_muse, &denied_muse_dir(&home), dir)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        Ok(real_muse.to_path_buf())
    }
}

/// The directory to deny for an account whose home is `home`: Seatbelt
/// matches resolved paths, so the home is canonicalized (`/var` is
/// `/private/var` on macOS) while the Muse directory itself, which may not
/// exist yet, is joined to it.
pub fn denied_muse_dir(home: &Path) -> PathBuf {
    std::fs::canonicalize(home)
        .unwrap_or_else(|_| home.to_path_buf())
        .join(MUSE_ACCOUNT_DIR)
}

/// A Seatbelt profile allowing everything except reading or writing anything
/// at or under `denied` (which must be an absolute, resolved path).
pub fn seatbelt_profile(denied: &Path) -> Result<String, String> {
    if !denied.is_absolute() {
        return Err(format!("{} is not an absolute path", denied.display()));
    }
    Ok(format!(
        "(version 1)\n(allow default)\n(deny file-read* file-write* (subpath {}))\n",
        sbpl_string_literal(denied)?
    ))
}

/// `path` as an SBPL string literal: in double quotes, with `\` and `"`
/// backslash-escaped. A path that is not UTF-8 or holds a control character
/// (a newline, say) is refused rather than spelled in a form whose reading by
/// the profile parser has not been verified.
pub fn sbpl_string_literal(path: &Path) -> Result<String, String> {
    let text = path.to_str().ok_or_else(|| format!("{} is not UTF-8", path.display()))?;
    if text.chars().any(char::is_control) {
        return Err(format!("{text:?} holds a control character"));
    }
    let mut literal = String::with_capacity(text.len() + 2);
    literal.push('"');
    for c in text.chars() {
        if matches!(c, '\\' | '"') {
            literal.push('\\');
        }
        literal.push(c);
    }
    literal.push('"');
    Ok(literal)
}

/// The wrapper script: `exec sandbox-exec -p <profile> <real_muse> "$@"`,
/// every word single-quoted for the POSIX shell (`shell_words::quote`).
pub fn seatbelt_wrapper_script(real_muse: &Path, denied: &Path) -> Result<String, String> {
    let profile = seatbelt_profile(denied)?;
    let real = std::path::absolute(real_muse)
        .map_err(|e| format!("make {} absolute: {e}", real_muse.display()))?;
    let real = real.to_str().ok_or_else(|| format!("{} is not UTF-8", real.display()))?;
    Ok(format!(
        "#!/bin/sh\n\
         # Generated by ah-agents' Muse tests: run the real muse with the real account's\n\
         # Muse directory denied (see test_support/muse_seatbelt.rs).\n\
         exec {} -p {} {} \"$@\"\n",
        shell_words::quote(SANDBOX_EXEC),
        shell_words::quote(&profile),
        shell_words::quote(real),
    ))
}

/// Write [`seatbelt_wrapper_script`] to `dir/`[`WRAPPER_NAME`], executable,
/// and return its path.
pub fn write_seatbelt_wrapper(
    real_muse: &Path,
    denied: &Path,
    dir: &Path,
) -> Result<PathBuf, String> {
    let script = seatbelt_wrapper_script(real_muse, denied)?;
    let wrapper = dir.join(WRAPPER_NAME);
    std::fs::write(&wrapper, script).map_err(|e| format!("write {}: {e}", wrapper.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("make {} executable: {e}", wrapper.display()))?;
    }
    Ok(wrapper)
}

/// The home the password database names for the current uid
/// (`getpwuid_r(3)`), which is where Muse looks, whatever `$HOME` and
/// `_AH_TEST_HOME` say (unlike `ah_core::resolve_real_user_home`, this has no
/// test override and no `$HOME` fallback, either of which would deny the
/// wrong directory).
#[cfg(target_os = "macos")]
pub fn account_home_from_password_database() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut size = 4096usize;
    loop {
        let mut buf = vec![0u8; size];
        // SAFETY: an all-zero `passwd` is a valid value of the plain C struct.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buf` and `result` outlive the call, `buf.len()` is
        // the buffer's real size, and `getpwuid_r` is thread-safe.
        let ret = unsafe {
            libc::getpwuid_r(
                libc::getuid(),
                &mut entry,
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if ret == libc::ERANGE && size < (1 << 20) {
            size *= 2;
            continue;
        }
        if ret != 0 || result.is_null() || entry.pw_dir.is_null() {
            return None;
        }
        // SAFETY: on success `pw_dir` points at a NUL-terminated string in
        // `buf`, which is still alive.
        let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
        let dir = PathBuf::from(OsStr::from_bytes(dir.to_bytes()));
        return (!dir.as_os_str().is_empty()).then_some(dir);
    }
}
