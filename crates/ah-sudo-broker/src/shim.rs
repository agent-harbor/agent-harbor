// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The PATH shim: a private runtime directory containing a `sudo` stand-in that
//! forwards to `ah-sudo-broker client`, plus the env vars the agent needs.
//!
//! Faithful port of the prototype's `make_ai_runtime_dir` / `start_sudo_session`
//! shim setup. The runtime dir is `0700` and the socket is `0600`, so only the
//! launching user can reach the broker.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Env var naming the broker's Unix socket (read by the client subcommand).
pub const SOCKET_ENV: &str = "AH_SUDO_SOCKET";
/// Env var naming the real `sudo` binary the broker should exec (test seam +
/// nonstandard installs). Mirrors the prototype's `AI_REAL_SUDO`.
pub const REAL_SUDO_ENV: &str = "AH_SUDO_REAL_SUDO";
/// Env var set in the agent's environment to mark the broker as armed/active.
pub const SESSION_ACTIVE_ENV: &str = "AH_SUDO_SESSION_ACTIVE";

/// A materialized per-session shim: a private runtime dir holding the socket
/// path, the shim `bin/` dir (to prepend to `PATH`), and the `sudo` stand-in.
#[derive(Debug, Clone)]
pub struct Shim {
    /// Root runtime dir (mode 0700), e.g. `$XDG_RUNTIME_DIR/ah-sudo.XXXXXX`.
    pub dir: PathBuf,
    /// The directory holding the `sudo` stand-in; prepend this to `PATH`.
    pub bin_dir: PathBuf,
    /// The Unix socket path the broker listens on / the client connects to.
    pub socket_path: PathBuf,
}

impl Shim {
    /// Create a fresh private runtime dir and write the `sudo` stand-in that
    /// execs `ah-sudo-broker client "$@"`. `broker_bin` is the absolute path of
    /// the `ah-sudo-broker` executable the shim forwards to.
    pub fn create(broker_bin: &Path) -> std::io::Result<Self> {
        let dir = make_runtime_dir()?;
        set_mode(&dir, 0o700)?;

        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir)?;
        set_mode(&bin_dir, 0o700)?;

        let socket_path = dir.join("socket");

        let shim = Self {
            dir,
            bin_dir,
            socket_path,
        };
        shim.write_sudo_stub(broker_bin)?;
        Ok(shim)
    }

    fn write_sudo_stub(&self, broker_bin: &Path) -> std::io::Result<()> {
        let stub_path = self.bin_dir.join("sudo");
        let script = format!(
            "#!/usr/bin/env bash\nexec {} client \"$@\"\n",
            shell_quote(&broker_bin.to_string_lossy())
        );
        {
            let mut f = std::fs::File::create(&stub_path)?;
            f.write_all(script.as_bytes())?;
        }
        set_mode(&stub_path, 0o700)?;
        Ok(())
    }

    /// The `PATH` prefix to prepend so the shim `sudo` wins over the real one.
    pub fn path_prefix(&self) -> &Path {
        &self.bin_dir
    }

    /// Build a `PATH` value with the shim dir prepended to `base_path`.
    pub fn prepend_path(&self, base_path: &str) -> String {
        if base_path.is_empty() {
            self.bin_dir.to_string_lossy().into_owned()
        } else {
            format!("{}:{}", self.bin_dir.to_string_lossy(), base_path)
        }
    }

    /// The env vars to inject into the agent's environment when armed.
    ///
    /// Returns `(name, value)` pairs: the socket path and the session marker.
    /// `PATH` is handled separately via [`Shim::prepend_path`] because it must
    /// merge with the inherited value.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        vec![
            (
                SOCKET_ENV.to_string(),
                self.socket_path.to_string_lossy().into_owned(),
            ),
            (SESSION_ACTIVE_ENV.to_string(), "1".to_string()),
        ]
    }

    /// Best-effort removal of the runtime dir (call on session shutdown).
    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Pick a base directory for the runtime dir, preferring `XDG_RUNTIME_DIR`,
/// then `TMPDIR`, then `/tmp` — exactly like the prototype's
/// `make_ai_runtime_dir`.
fn runtime_base() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let p = PathBuf::from(xdg);
        if p.is_dir() {
            return p;
        }
    }
    if let Some(tmp) = std::env::var_os("TMPDIR") {
        let p = PathBuf::from(tmp);
        if p.is_dir() {
            return p;
        }
    }
    PathBuf::from("/tmp")
}

/// Create a unique `ah-sudo.XXXXXX` directory under the runtime base.
fn make_runtime_dir() -> std::io::Result<PathBuf> {
    let base = runtime_base();
    // Use a randomized name; retry a few times to avoid collisions without
    // pulling in a tempdir crate for the runtime path (mode is set by caller).
    for _ in 0..64 {
        let suffix = random_suffix();
        let candidate = base.join(format!("ah-sudo.{suffix}"));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "could not create a unique sudo-broker runtime dir",
    ))
}

/// A short random alphanumeric suffix derived from OS randomness.
fn random_suffix() -> String {
    let mut bytes = [0u8; 8];
    // Fill `bytes` with OS randomness. Linux has `getrandom(2)`; Darwin's libc
    // has no `getrandom` but provides `getentropy(2)` (which fills at most 256
    // bytes per call — 8 is well under that limit). Both fall back to a
    // pid/time mix on failure.
    #[cfg(target_os = "linux")]
    // SAFETY: getrandom writes up to `len` bytes into the buffer; we pass a
    // valid pointer/len pair and check the return value.
    #[allow(unsafe_code)]
    let ok = {
        let rc =
            unsafe { libc::getrandom(bytes.as_mut_ptr() as *mut libc::c_void, bytes.len(), 0) };
        rc == bytes.len() as isize
    };
    #[cfg(not(target_os = "linux"))]
    // SAFETY: getentropy writes exactly `len` bytes (<= 256) into a valid
    // buffer; we check the return value and fall back on failure.
    #[allow(unsafe_code)]
    let ok = {
        let rc = unsafe { libc::getentropy(bytes.as_mut_ptr() as *mut libc::c_void, bytes.len()) };
        rc == 0
    };
    if !ok {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let mix = (pid as u64) ^ ((nanos as u64) << 16);
        bytes.copy_from_slice(&mix.to_le_bytes());
    }
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    bytes.iter().map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char).collect()
}

fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// Minimal POSIX single-quote shell quoting for embedding a path in the stub.
fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-' | b'+' | b'=' | b':')
        })
    {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_creates_0700_dir_and_sudo_stub() {
        let broker = PathBuf::from("/opt/ah/bin/ah-sudo-broker");
        let shim = Shim::create(&broker).unwrap();

        // Dir is 0700.
        let dir_mode = std::fs::metadata(&shim.dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "runtime dir must be 0700");

        // sudo stub exists, is executable, and forwards to the broker client.
        let stub = shim.bin_dir.join("sudo");
        let stub_mode = std::fs::metadata(&stub).unwrap().permissions().mode() & 0o777;
        assert_eq!(stub_mode & 0o100, 0o100, "sudo stub must be executable");
        let body = std::fs::read_to_string(&stub).unwrap();
        assert!(
            body.contains("ah-sudo-broker"),
            "stub forwards to broker: {body}"
        );
        assert!(
            body.contains("client"),
            "stub uses client subcommand: {body}"
        );

        // Env vars and PATH prefix.
        let env = shim.env_vars();
        assert!(env.iter().any(|(k, _)| k == SOCKET_ENV));
        assert_eq!(shim.path_prefix(), shim.bin_dir);
        let merged = shim.prepend_path("/usr/bin");
        assert!(merged.starts_with(&*shim.bin_dir.to_string_lossy()));
        assert!(merged.ends_with("/usr/bin"));

        shim.cleanup();
        assert!(!shim.dir.exists(), "cleanup removes the runtime dir");
    }

    #[test]
    fn shell_quote_handles_spaces_and_quotes() {
        assert_eq!(
            shell_quote("/usr/bin/ah-sudo-broker"),
            "/usr/bin/ah-sudo-broker"
        );
        assert_eq!(shell_quote("/path with space"), "'/path with space'");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
