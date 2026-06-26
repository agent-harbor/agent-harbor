// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windows PATH shims: a private per-session directory holding `sudo.exe` and
//! `runas.exe` stand-ins that forward to `ah-sudo-broker client`, plus the env
//! vars the agent needs.
//!
//! This is the Windows analogue of [`crate::shim`] (the POSIX `sudo` stand-in).
//! Where the POSIX shim writes a `sudo` bash script, here we write `sudo.cmd`
//! and `runas.cmd` batch stand-ins (and, when a prebuilt forwarder exe is
//! supplied, copy it as `sudo.exe` / `runas.exe`) into a shim `bin` dir that is
//! prepended to the agent's `PATH`. The stand-ins forward every argument to
//! `ah-sudo-broker client`, which connects to the per-session named pipe
//! (`\\.\pipe\ah-sudo-<session>`) instead of a Unix socket.
//!
//! The directory layout, env-var names (`AH_SUDO_*`), and PATH-prepend behavior
//! are kept identical to the POSIX shim so the M3 arming path treats both the
//! same. Only the stand-in *bodies* and the transport differ.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Env var naming the broker socket / pipe (shared name with the POSIX shim's
/// `crate::shim::SOCKET_ENV`; duplicated here as a literal so this module does
/// not depend on the POSIX-only `shim` module compiling).
pub const SOCKET_ENV: &str = "AH_SUDO_SOCKET";
/// Env var marking the broker armed/active (shared name with the POSIX shim's
/// `crate::shim::SESSION_ACTIVE_ENV`).
pub const SESSION_ACTIVE_ENV: &str = "AH_SUDO_SESSION_ACTIVE";

/// Env var naming the per-session named pipe (Windows analogue of
/// `AH_SUDO_SOCKET`'s socket path; on Windows it holds the pipe name).
pub const PIPE_ENV: &str = "AH_SUDO_PIPE";

/// A materialized per-session Windows shim: a private dir holding `sudo.exe` /
/// `runas.exe` (or their `.cmd` stand-ins), the pipe name, and the bin dir to
/// prepend to `PATH`.
#[derive(Debug, Clone)]
pub struct WinShim {
    /// Root per-session dir.
    pub dir: PathBuf,
    /// The directory holding the stand-ins; prepend this to `PATH`.
    pub bin_dir: PathBuf,
    /// The named pipe the broker listens on / the client connects to.
    pub pipe_name: String,
}

impl WinShim {
    /// Create a fresh per-session dir and write `sudo.cmd` / `runas.cmd`
    /// stand-ins that forward to `ah-sudo-broker client`. `broker_bin` is the
    /// absolute path of the `ah-sudo-broker.exe` the shim forwards to;
    /// `session_id` selects the per-session named pipe.
    ///
    /// `parent_dir` is where the per-session dir is created (e.g. `%TEMP%` or a
    /// LOCALAPPDATA path); on POSIX hosts (host tests) it is just a temp dir.
    pub fn create(parent_dir: &Path, broker_bin: &Path, session_id: &str) -> std::io::Result<Self> {
        let dir = unique_dir(parent_dir, "ah-sudo")?;
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir)?;

        let pipe_name = crate::win_transport::pipe_path_for(session_id);

        let shim = Self {
            dir,
            bin_dir,
            pipe_name,
        };
        shim.write_cmd_stub("sudo", broker_bin)?;
        shim.write_cmd_stub("runas", broker_bin)?;
        Ok(shim)
    }

    /// Write a `<name>.cmd` stand-in that forwards `%*` (all args, with `<name>`
    /// prepended so the broker's front-end parser sees the original argv[0]) to
    /// `ah-sudo-broker client`.
    fn write_cmd_stub(&self, name: &str, broker_bin: &Path) -> std::io::Result<()> {
        let stub_path = self.bin_dir.join(format!("{name}.cmd"));
        // `@echo off` keeps the batch quiet; we re-prepend the front-end name so
        // the broker parser strips the right flags, then forward the rest.
        let script = format!(
            "@echo off\r\n\"{}\" client {} %*\r\n",
            broker_bin.display(),
            name
        );
        let mut f = std::fs::File::create(&stub_path)?;
        f.write_all(script.as_bytes())?;
        Ok(())
    }

    /// The `PATH` prefix to prepend so the shim wins over the real binaries.
    pub fn path_prefix(&self) -> &Path {
        &self.bin_dir
    }

    /// Build a `PATH` value with the shim dir prepended to `base_path`, using
    /// the Windows `;` separator.
    pub fn prepend_path(&self, base_path: &str) -> String {
        if base_path.is_empty() {
            self.bin_dir.to_string_lossy().into_owned()
        } else {
            format!("{};{}", self.bin_dir.to_string_lossy(), base_path)
        }
    }

    /// The env vars to inject into the agent's environment when armed.
    ///
    /// `AH_SUDO_PIPE` carries the named pipe; `AH_SUDO_SOCKET` is set to the same
    /// value so the shared client/arming code paths that read `SOCKET_ENV` work
    /// unchanged; `AH_SUDO_SESSION_ACTIVE` marks the broker armed.
    pub fn env_vars(&self) -> Vec<(String, String)> {
        vec![
            (PIPE_ENV.to_string(), self.pipe_name.clone()),
            (SOCKET_ENV.to_string(), self.pipe_name.clone()),
            (SESSION_ACTIVE_ENV.to_string(), "1".to_string()),
        ]
    }

    /// Best-effort removal of the per-session dir (call on session shutdown).
    pub fn cleanup(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Create a unique `<prefix>.XXXXXX` directory under `base`.
fn unique_dir(base: &Path, prefix: &str) -> std::io::Result<PathBuf> {
    for _ in 0..64 {
        let suffix = random_suffix();
        let candidate = base.join(format!("{prefix}.{suffix}"));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(
        "could not create a unique sudo-broker shim dir",
    ))
}

/// A short random alphanumeric suffix. Uses a pid/time mix (portable, no
/// platform RNG syscall) since this only needs to avoid same-process collisions.
fn random_suffix() -> String {
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let mut mix = (pid as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ ((nanos as u64) << 16);
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(12);
    for _ in 0..12 {
        out.push(ALPHABET[(mix % ALPHABET.len() as u64) as usize] as char);
        mix = mix.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shim_creates_dir_and_both_stubs() {
        let parent = tempfile::tempdir().unwrap();
        let broker = PathBuf::from(r"C:\opt\ah\ah-sudo-broker.exe");
        let shim = WinShim::create(parent.path(), &broker, "sudo-42").unwrap();

        let sudo_cmd = shim.bin_dir.join("sudo.cmd");
        let runas_cmd = shim.bin_dir.join("runas.cmd");
        assert!(sudo_cmd.exists(), "sudo.cmd stand-in written");
        assert!(runas_cmd.exists(), "runas.cmd stand-in written");

        let sudo_body = std::fs::read_to_string(&sudo_cmd).unwrap();
        assert!(sudo_body.contains("ah-sudo-broker.exe"), "{sudo_body}");
        assert!(sudo_body.contains("client"), "{sudo_body}");
        assert!(sudo_body.contains("sudo"), "{sudo_body}");

        let runas_body = std::fs::read_to_string(&runas_cmd).unwrap();
        assert!(runas_body.contains("client runas"), "{runas_body}");

        // Pipe + env wiring.
        assert_eq!(shim.pipe_name, r"\\.\pipe\ah-sudo-sudo-42");
        let env = shim.env_vars();
        assert!(env.iter().any(|(k, v)| k == PIPE_ENV && v == &shim.pipe_name));
        assert!(env.iter().any(|(k, _)| k == SOCKET_ENV));
        assert!(env.iter().any(|(k, _)| k == SESSION_ACTIVE_ENV));

        // PATH uses ';' on Windows.
        let merged = shim.prepend_path(r"C:\Windows\System32");
        assert!(merged.starts_with(&*shim.bin_dir.to_string_lossy()));
        assert!(merged.contains(';'));
        assert!(merged.ends_with(r"C:\Windows\System32"));

        shim.cleanup();
        assert!(!shim.dir.exists(), "cleanup removes the per-session dir");
    }

    /// Guard: the locally-duplicated env-var names must stay in lock-step with
    /// the POSIX shim's canonical names so both transports export the same env.
    /// (Compiled on POSIX hosts where `crate::shim` builds, e.g. this CI host.)
    #[cfg(unix)]
    #[test]
    fn env_var_names_match_posix_shim() {
        assert_eq!(SOCKET_ENV, crate::shim::SOCKET_ENV);
        assert_eq!(SESSION_ACTIVE_ENV, crate::shim::SESSION_ACTIVE_ENV);
    }
}
