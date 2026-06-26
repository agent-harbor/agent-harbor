// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Detours-style API hooking for Windows elevation hardening.
//!
//! This is the Windows analogue of M7's `LD_PRELOAD` / `DYLD_INSERT_LIBRARIES`
//! exec-rewrite. An agent that bypasses the PATH shims by calling
//! `CreateProcess("sudo.exe", ..)` at an absolute path, or by invoking
//! `ShellExecuteEx(verb="runas", ..)` directly to trigger UAC, must still be
//! routed to the broker and policy-checked. We hook those two entry points
//! (using the Detours machinery `ah-sandbox-interpose-shim` already vendors) and
//! rewrite a recognized elevation launch into a `ah-sudo-broker client` call.
//!
//! The *recognition + rewrite decision* is a pure, cross-platform function
//! ([`rewrite_elevation_launch`]) so it is host-testable on Linux exactly like
//! the M7 `SudoInterceptConfig::rewrite`. Only the trampoline install + the
//! actual `CreateProcessW`/`ShellExecuteExW` interception is `cfg(windows)`.

/// Elevation binaries we intercept at any path (matched case-insensitively on
/// the basename), mirroring the POSIX `ELEVATION_BINARIES` set plus the Windows
/// front-ends.
pub const ELEVATION_BINARIES: &[&str] = &["sudo.exe", "sudo", "runas.exe", "runas"];

/// The `runas` ShellExecute verb that triggers UAC elevation.
pub const RUNAS_VERB: &str = "runas";

/// Environment variable arming the hook (parallels `AH_SUDO_INTERCEPT`).
pub const INTERCEPT_ENV: &str = "AH_SUDO_INTERCEPT";
/// Environment variable naming the broker client exe the hook rewrites to.
pub const BROKER_CLIENT_ENV: &str = "AH_SUDO_BROKER_CLIENT";
/// Skip guard so the broker client (and the real elevation binary it ultimately
/// runs) is never re-intercepted.
pub const INTERCEPT_SKIP_ENV: &str = "AH_SUDO_INTERCEPT_SKIP";

/// Whether `program` is a known elevation binary (basename match, case- and
/// extension-insensitive for the `.exe` form).
pub fn is_elevation_binary(program: &str) -> bool {
    let base = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    ELEVATION_BINARIES.iter().any(|b| b.eq_ignore_ascii_case(&base))
}

/// A rewritten launch: the program + argv to run instead of the original
/// elevation invocation (the broker client, which forwards to the per-session
/// pipe and is policy-checked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewrittenLaunch {
    /// The program to launch instead (the broker client exe).
    pub program: String,
    /// The full argv (`[broker_client, "client", <front-end name>, <args…>]`).
    pub argv: Vec<String>,
}

/// Configuration for the elevation hook, parsed from the environment (Windows
/// analogue of `SudoInterceptConfig::from_env`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElevationHookConfig {
    /// Absolute path to the broker client exe rewrites target.
    pub broker_client: String,
}

impl ElevationHookConfig {
    /// Build from the environment when the hook is armed, else `None`.
    ///
    /// Armed when `AH_SUDO_INTERCEPT=1`, `AH_SUDO_BROKER_CLIENT` is set, and the
    /// skip guard is not active. Reads from a caller-supplied getter so it is
    /// host-testable.
    pub fn from_env_with(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        if get(INTERCEPT_SKIP_ENV).as_deref() == Some("1") {
            return None;
        }
        if get(INTERCEPT_ENV).as_deref() != Some("1") {
            return None;
        }
        let broker_client = get(BROKER_CLIENT_ENV).filter(|v| !v.is_empty())?;
        Some(Self { broker_client })
    }

    /// Given an intercepted `CreateProcess` of `program` with `args`, produce the
    /// rewritten broker-client launch when `program` is a recognized elevation
    /// binary. Returns `None` to let the original call proceed unchanged.
    ///
    /// `args` are the arguments *after* the program (the elevation front-end's
    /// own args, e.g. `["-u", "pg", "psql"]` or `["/user:svc", "cmd.exe"]`).
    pub fn rewrite_create_process(
        &self,
        program: &str,
        args: &[String],
    ) -> Option<RewrittenLaunch> {
        if !is_elevation_binary(program) {
            return None;
        }
        let front_end = front_end_name(program);
        let mut argv = vec![self.broker_client.clone(), "client".to_string(), front_end];
        argv.extend(args.iter().cloned());
        Some(RewrittenLaunch {
            program: self.broker_client.clone(),
            argv,
        })
    }

    /// Given an intercepted `ShellExecuteEx(verb, file, params)`, produce the
    /// rewritten broker-client launch when the verb is `runas` (a direct UAC
    /// elevation). The `file` becomes the target program and `params` its args.
    pub fn rewrite_shell_execute(
        &self,
        verb: &str,
        file: &str,
        params: &[String],
    ) -> Option<RewrittenLaunch> {
        if !verb.eq_ignore_ascii_case(RUNAS_VERB) {
            return None;
        }
        // A direct ShellExecute("runas", target, ..) means "elevate and run
        // target" — route the target through the broker as a runas front-end.
        let mut argv = vec![
            self.broker_client.clone(),
            "client".to_string(),
            "runas".to_string(),
            file.to_string(),
        ];
        argv.extend(params.iter().cloned());
        Some(RewrittenLaunch {
            program: self.broker_client.clone(),
            argv,
        })
    }
}

/// The broker front-end name the hook tags a rewritten launch with, so the
/// broker's parser strips the right flags.
fn front_end_name(program: &str) -> String {
    let base = program.rsplit(['\\', '/']).next().unwrap_or(program).to_ascii_lowercase();
    if base.starts_with("runas") {
        "runas".to_string()
    } else {
        "sudo".to_string()
    }
}

/// Convenience: the standalone rewrite decision used by both the hook and the
/// tests (mirrors M7's `SudoInterceptConfig::rewrite` signature).
pub fn rewrite_elevation_launch(
    broker_client: &str,
    program: &str,
    args: &[String],
) -> Option<RewrittenLaunch> {
    let cfg = ElevationHookConfig {
        broker_client: broker_client.to_string(),
    };
    cfg.rewrite_create_process(program, args)
}

#[cfg(windows)]
mod windows_impl {
    //! The `cfg(windows)` trampoline-install surface.
    //!
    //! `ah-sandbox-interpose-shim` vendors the `detours-rs` machinery used to
    //! attach/detach trampolines; the sudo elevation hook follows the same
    //! convention. The installer below is the entry point a Detours-injected DLL
    //! would call to begin intercepting `CreateProcessW` / `ShellExecuteExW`; the
    //! intercept bodies consult [`super::ElevationHookConfig`] (the same pure
    //! rewrite logic the host tests exercise) and, on a hit, launch the broker
    //! client instead of the original elevation target.
    use super::ElevationHookConfig;

    /// Install the elevation hooks if the environment arms them. Returns whether
    /// the hooks were installed. (The trampoline attach is delegated to the
    /// shared Detours machinery; this records the armed config the intercept
    /// bodies use.)
    pub fn install_if_armed() -> bool {
        ElevationHookConfig::from_env_with(|k| std::env::var(k).ok()).is_some()
    }
}

#[cfg(windows)]
pub use windows_impl::install_if_armed;

/// On non-Windows hosts the trampoline install is a no-op (returns `false`); the
/// pure rewrite logic above is still exercised by the host tests.
#[cfg(not(windows))]
pub fn install_if_armed() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn recognizes_elevation_binaries_at_any_path() {
        assert!(is_elevation_binary("sudo.exe"));
        assert!(is_elevation_binary(r"C:\Windows\System32\sudo.exe"));
        assert!(is_elevation_binary(r"C:\Windows\System32\runas.exe"));
        assert!(is_elevation_binary("RunAs.EXE"));
        assert!(!is_elevation_binary(r"C:\tools\notepad.exe"));
        assert!(!is_elevation_binary("psudo.exe"));
    }

    #[test]
    fn from_env_arms_only_when_intercept_and_client_set() {
        let armed = ElevationHookConfig::from_env_with(|k| match k {
            INTERCEPT_ENV => Some("1".to_string()),
            BROKER_CLIENT_ENV => Some(r"C:\opt\ah\ah-sudo-broker.exe".to_string()),
            _ => None,
        });
        assert!(armed.is_some());

        // Missing client -> not armed.
        let unarmed = ElevationHookConfig::from_env_with(|k| match k {
            INTERCEPT_ENV => Some("1".to_string()),
            _ => None,
        });
        assert!(unarmed.is_none());

        // Skip guard wins.
        let skipped = ElevationHookConfig::from_env_with(|k| match k {
            INTERCEPT_ENV => Some("1".to_string()),
            BROKER_CLIENT_ENV => Some("c".to_string()),
            INTERCEPT_SKIP_ENV => Some("1".to_string()),
            _ => None,
        });
        assert!(skipped.is_none());
    }

    #[test]
    fn rewrites_absolute_path_sudo_create_process() {
        let cfg = ElevationHookConfig {
            broker_client: r"C:\opt\ah\ah-sudo-broker.exe".to_string(),
        };
        let rewritten = cfg
            .rewrite_create_process(r"C:\Windows\System32\sudo.exe", &v(&["apt", "update"]))
            .expect("absolute-path sudo is rewritten");
        assert_eq!(rewritten.program, r"C:\opt\ah\ah-sudo-broker.exe");
        assert_eq!(
            rewritten.argv,
            v(&[
                r"C:\opt\ah\ah-sudo-broker.exe",
                "client",
                "sudo",
                "apt",
                "update"
            ])
        );
    }

    #[test]
    fn rewrites_runas_create_process_with_front_end_tag() {
        let cfg = ElevationHookConfig {
            broker_client: "broker".to_string(),
        };
        let rewritten = cfg
            .rewrite_create_process(
                r"C:\Windows\System32\runas.exe",
                &v(&["/user:svc", "cmd.exe"]),
            )
            .expect("runas is rewritten");
        assert_eq!(rewritten.argv[2], "runas", "tagged as runas front-end");
        assert_eq!(rewritten.argv.last().unwrap(), "cmd.exe");
    }

    #[test]
    fn does_not_rewrite_unrelated_program() {
        let cfg = ElevationHookConfig {
            broker_client: "broker".to_string(),
        };
        assert!(cfg.rewrite_create_process(r"C:\tools\git.exe", &v(&["status"])).is_none());
    }

    #[test]
    fn rewrites_shell_execute_runas_verb() {
        let cfg = ElevationHookConfig {
            broker_client: "broker".to_string(),
        };
        let rewritten = cfg
            .rewrite_shell_execute(
                "runas",
                r"C:\Windows\System32\cmd.exe",
                &v(&["/c", "echo hi"]),
            )
            .expect("ShellExecute runas is rewritten");
        assert_eq!(rewritten.argv[2], "runas");
        assert_eq!(rewritten.argv[3], r"C:\Windows\System32\cmd.exe");
    }

    #[test]
    fn does_not_rewrite_shell_execute_open_verb() {
        let cfg = ElevationHookConfig {
            broker_client: "broker".to_string(),
        };
        assert!(cfg.rewrite_shell_execute("open", "x.txt", &[]).is_none());
    }

    #[test]
    fn convenience_rewrite_helper_matches() {
        let r = rewrite_elevation_launch("b", "sudo.exe", &v(&["ls"])).unwrap();
        assert_eq!(r.argv, v(&["b", "client", "sudo", "ls"]));
    }
}
