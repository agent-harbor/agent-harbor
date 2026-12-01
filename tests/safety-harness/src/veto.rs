// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a sandboxed workload needs in order to run under the **exec-time
//! veto**: the real shim artifact, and the environment that switches the veto
//! on.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Exec-time veto". This is the
//! shared part of two tests that measure the veto from different ends —
//! `crates/ah-command-trace-shim/tests/exec_check.rs` and
//! `crates/ah-recorder/tests/enforcement_self_test.rs` — so neither can drift
//! into loading a different artifact or setting a different switch than the
//! other.
//!
//! It deliberately does **not** build anything. A test that cannot find the
//! shim fails with an error naming the setup script that produces it, rather
//! than starting a nested `cargo build` inside its own time budget (the
//! mistake `build-sbx-helper-for-tests.sh` exists to undo).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Where a test is told to find the built shim, by
/// `scripts/build-cmdtrace-shim-for-tests.sh`.
pub const SHIM_ENV: &str = "AH_CMDTRACE_SHIM";

/// The longest `sun_path` a Unix socket can have, including its terminator.
/// `bind`/`connect` fail outright above it, so a fixture checks its socket
/// path against this and says so rather than failing as "no such file".
///
/// The two platforms differ, and the difference is load-bearing here rather
/// than trivia: `sun_path` is `char[108]` in Linux's `sockaddr_un`
/// (`unix(7)`) and `char[104]` in Darwin's (`sys/un.h`), while macOS's
/// temporary directories are the *longer* of the two. Taking Linux's number
/// on macOS would turn a path the kernel refuses into a `connect` failing as
/// "No such file or directory" a layer later, which is exactly the
/// unexplained failure this constant exists to prevent. Measured on macOS
/// 26.5.1: a 105-byte `AF_UNIX` path fails with "AF_UNIX path too long".
pub const UNIX_SOCKET_PATH_LIMIT: usize = if cfg!(target_os = "macos") { 104 } else { 108 };

/// The built command-trace shim.
///
/// [`SHIM_ENV`] when it names a file; otherwise the artifact beside this test
/// binary (`target/<profile>/` and its `deps/`), which is where
/// `cargo nextest run -p ah-command-trace-shim` leaves it.
pub fn locate_command_trace_shim() -> Result<PathBuf, String> {
    if let Some(named) = std::env::var_os(SHIM_ENV) {
        let named = PathBuf::from(named);
        return if named.is_file() {
            Ok(named)
        } else {
            Err(format!("{SHIM_ENV}={} is not a file", named.display()))
        };
    }
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot find this test binary to search beside it: {e}"))?;
    // .../target/<profile>/deps/<test>-<hash>
    let mut roots = Vec::new();
    if let Some(deps) = exe.parent() {
        roots.push(deps.to_path_buf());
        if let Some(profile) = deps.parent() {
            roots.push(profile.to_path_buf());
        }
    }
    for root in &roots {
        if let Some(found) = ah_command_trace_proto::shim_artifact::find_in_dir(root) {
            return Ok(found);
        }
    }
    Err(format!(
        "the command-trace shim ({}) is not built. Under `cargo nextest` the \
         `build-cmdtrace-shim` setup script (.config/nextest.toml) builds it and exports \
         {SHIM_ENV}; otherwise run `cargo build -p ah-command-trace-shim`. Searched: {}",
        ah_command_trace_proto::shim_artifact::canonical_file_name(),
        roots
            .iter()
            .map(|root| root.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// The environment that makes the exec-time veto live in a sandboxed
/// workload: the shim preloaded, the trace socket named, the veto switched on,
/// and the shim's own logging silenced so its `INFO` lines cannot be mistaken
/// for the refusal line a test looks for.
///
/// `socket` must be inside the harness's read-write area, because that is the
/// only part of the host's filesystem the sandbox shares at the same path.
pub fn veto_env(socket: &Path, shim: &Path) -> Result<Vec<(OsString, OsString)>, String> {
    if !shim.is_file() {
        return Err(format!("the shim {} is not a file", shim.display()));
    }
    let mut env = veto_env_without_shim(socket)?;
    env.insert(
        0,
        (
            OsString::from(preload_variable()),
            shim.as_os_str().to_os_string(),
        ),
    );
    Ok(env)
}

/// The same environment with the shim left out: a shell the veto is not loaded
/// into. The switch and the socket stay, so the only difference between this
/// and [`veto_env`] is the preload itself.
pub fn veto_env_without_shim(socket: &Path) -> Result<Vec<(OsString, OsString)>, String> {
    let socket_len = socket.as_os_str().len();
    if socket_len + 1 > UNIX_SOCKET_PATH_LIMIT {
        return Err(format!(
            "the trace socket path {} is {socket_len} bytes, over the {} a Unix socket allows; \
             use a shorter base directory",
            socket.display(),
            UNIX_SOCKET_PATH_LIMIT - 1
        ));
    }
    Ok(vec![
        (
            OsString::from("AH_CMDTRACE_SOCKET"),
            socket.as_os_str().to_os_string(),
        ),
        // The veto asks its own endpoint, never the trace socket
        // (specs/Command-Execution-Tracing.md § 8); here they are one server.
        (
            OsString::from(ah_command_trace_proto::exec_veto::EXEC_VETO_SOCKET_ENV),
            socket.as_os_str().to_os_string(),
        ),
        (OsString::from("AH_CMDTRACE_LOG"), OsString::from("0")),
        (
            OsString::from(ah_command_trace_proto::exec_veto::EXEC_VETO_ENV),
            OsString::from("1"),
        ),
    ])
}

/// The dynamic-loader variable that preloads a library on this platform.
pub fn preload_variable() -> &'static str {
    if cfg!(target_os = "macos") {
        "DYLD_INSERT_LIBRARIES"
    } else {
        "LD_PRELOAD"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A socket path the kernel would reject is reported as that, not as a
    /// mysterious connect failure.
    #[test]
    fn an_over_long_socket_path_is_refused_with_its_length() {
        let shim = tempfile::NamedTempFile::new().expect("a stand-in shim file");
        let long = PathBuf::from(format!("/{}/v.sock", "x".repeat(UNIX_SOCKET_PATH_LIMIT)));
        let error = veto_env(&long, shim.path()).expect_err("accepted an over-long path");
        assert!(
            error.contains(&format!("over the {}", UNIX_SOCKET_PATH_LIMIT - 1)),
            "{error}"
        );
        let ok = veto_env(Path::new("/tmp/v.sock"), shim.path()).expect("a short path");
        // The preload, the trace socket, the veto's own socket, the logging
        // switch and the veto switch.
        assert_eq!(ok.len(), 5);
        assert!(ok.iter().any(|(name, value)| name == preload_variable()
            && value == shim.path().as_os_str()));
    }

    /// The no-shim environment differs from the live one in exactly one
    /// entry, so a test comparing the two is comparing the preload and
    /// nothing else.
    #[test]
    fn the_no_shim_environment_differs_only_in_the_preload() {
        let shim = tempfile::NamedTempFile::new().expect("a stand-in shim file");
        let socket = Path::new("/tmp/v.sock");
        let live = veto_env(socket, shim.path()).expect("live");
        let absent = veto_env_without_shim(socket).expect("absent");
        assert_eq!(absent.len(), live.len() - 1);
        assert!(!absent.iter().any(|(name, _)| name == preload_variable()));
        for entry in &absent {
            assert!(
                live.contains(entry),
                "{entry:?} is not in the live environment"
            );
        }
    }
}
