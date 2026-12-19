// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one command Agent Harbor may run to ask a `zcode` executable for its
//! version, and the check that keeps it from starting the ZCode desktop app.
//!
//! Two different programs answer to `zcode`: the standalone ZCode CLI (the
//! agent Agent Harbor launches, `apps/zcode-cli` in
//! <https://github.com/zai-org/ZCode>) and the ZCode desktop application, an
//! Electron app whose launcher accepts no CLI flags. Running the desktop
//! launcher with any argument starts the GUI: on 2026-12-04 the configuration
//! survey ran `zcode --help` against ZCode 3.17.2 and it opened the desktop
//! window, installed the macOS Finder service `~/Library/Services/Open in
//! ZCode.workflow` and wrote `~/.zcode/v2/crash`
//! (`docs/research/Agent-Configuration-Survey-2026-12/Antigravity-Grok-Muse-ZCode-MiniMax-Kimi.md`).
//! `--version` is no safer there: the desktop launcher ignores it and starts
//! Electron too.
//!
//! So every version probe of ZCode in this crate:
//!
//! - runs exactly [`ZCODE_VERSION_PROBE_ARGS`] (`--version`), never `--help`
//!   or any other subcommand; and
//! - first inspects the resolved executable **without running it**
//!   ([`desktop_app_marker`]) and refuses when it is the desktop app, or a
//!   wrapper script (a Nix `makeWrapper` script, a shell shim) that `exec`s
//!   the desktop app.
//!
//! The spec is `specs/3rd-Party-Agents/Zai-ZCode.md` ("Identifying the
//! first-party agent").

use std::path::{Component, Path, PathBuf};

/// The arguments of the ZCode version probe. Nothing else may be passed to a
/// `zcode` executable to identify it.
pub const ZCODE_VERSION_PROBE_ARGS: &[&str] = &["--version"];

/// The executable name both ZCode programs install.
pub const ZCODE_EXECUTABLE_NAME: &str = "zcode";

/// The largest wrapper script read while looking for the program it `exec`s.
/// A Nix wrapper is a few hundred bytes; anything larger is a real binary.
const MAX_WRAPPER_SCRIPT_BYTES: u64 = 64 * 1024;

/// How many wrapper scripts are followed before giving up (a wrapper may
/// `exec` another wrapper, as `wrapProgram` chains do).
const MAX_WRAPPER_DEPTH: usize = 4;

/// Why `executable` must not be run: the path of the desktop-application
/// evidence found (an Electron `app.asar`, or a macOS `.app` bundle), or
/// `None` when nothing marks it as the desktop app.
///
/// Reads the file system only. Follows symlinks, and the absolute paths a
/// shell wrapper script `exec`s, up to [`MAX_WRAPPER_DEPTH`] levels.
pub fn desktop_app_marker(executable: &Path) -> Option<PathBuf> {
    desktop_app_marker_at_depth(executable, 0)
}

fn desktop_app_marker_at_depth(executable: &Path, depth: usize) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    if let Some(marker) = app_bundle_ancestor(&resolved) {
        return Some(marker);
    }
    if let Some(dir) = resolved.parent() {
        // Electron's layout: the launcher sits beside `resources/app.asar`
        // (Linux, Windows) or in `Contents/MacOS` beside `../Resources`.
        for candidate in [
            dir.join("resources").join("app.asar"),
            dir.join("..").join("Resources").join("app.asar"),
        ] {
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if depth >= MAX_WRAPPER_DEPTH {
        return None;
    }
    wrapper_exec_targets(&resolved)
        .into_iter()
        .find_map(|target| desktop_app_marker_at_depth(&target, depth + 1))
}

/// The `*.app` bundle directory `path` lies inside, if any (macOS).
fn app_bundle_ancestor(path: &Path) -> Option<PathBuf> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        if let Component::Normal(name) = component {
            if Path::new(name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("app")) {
                return Some(prefix);
            }
        }
    }
    None
}

/// The absolute program paths a `#!` script `exec`s. Empty for anything that
/// is not a small script.
fn wrapper_exec_targets(path: &Path) -> Vec<PathBuf> {
    let Ok(metadata) = std::fs::metadata(path) else {
        return Vec::new();
    };
    if !metadata.is_file() || metadata.len() > MAX_WRAPPER_SCRIPT_BYTES {
        return Vec::new();
    }
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    if !bytes.starts_with(b"#!") {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    text.lines()
        .map(str::trim)
        .filter_map(|line| line.strip_prefix("exec "))
        .filter_map(|rest| {
            // `exec -a "$0" "/nix/store/…/zcode" "$@"`: the program is the
            // first absolute path among the words.
            rest.split_whitespace()
                .map(|word| word.trim_matches(|c| c == '"' || c == '\''))
                .find(|word| word.starts_with('/'))
                .map(PathBuf::from)
        })
        .collect()
}

/// `Ok` when `executable` may be probed with [`ZCODE_VERSION_PROBE_ARGS`];
/// otherwise the reason, naming the desktop-app evidence.
pub fn check_probe_target(executable: &Path) -> Result<(), String> {
    match desktop_app_marker(executable) {
        None => Ok(()),
        Some(marker) => Err(format!(
            "`{}` is the ZCode desktop application ({} found), not the ZCode CLI; it is not \
             run, because any argument opens the desktop window. Set AH_ZCODE_BINARY to a ZCode \
             CLI build",
            executable.display(),
            marker.display()
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn write_script(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn electron_layout_and_wrappers_are_desktop_app() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("lib/ZCode/zcode");
        write_script(&app, "#!/bin/sh\nexit 0\n");
        std::fs::create_dir_all(dir.path().join("lib/ZCode/resources")).unwrap();
        std::fs::write(dir.path().join("lib/ZCode/resources/app.asar"), b"").unwrap();
        assert!(desktop_app_marker(&app).is_some());

        let wrapper = dir.path().join("bin/zcode");
        write_script(
            &wrapper,
            &format!(
                "#!/bin/sh -e\nexport X=1\nexec \"{}\"  \"$@\" \n",
                app.display()
            ),
        );
        assert!(desktop_app_marker(&wrapper).is_some());
        assert!(check_probe_target(&wrapper).is_err());

        let bundle = dir.path().join("ZCode.app/Contents/Resources/app/bin/zcode");
        write_script(&bundle, "#!/bin/sh\nexit 0\n");
        assert!(desktop_app_marker(&bundle).is_some());
    }

    /// A per-test log; a failure names it instead of printing it.
    struct Log(PathBuf);

    impl Log {
        fn new(test: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-agents-zcode-probe-test-logs");
            std::fs::create_dir_all(&dir).expect("create the log directory");
            let path = dir.join(format!("{test}-{}.log", std::process::id()));
            std::fs::write(&path, "").expect("create the log");
            Self(path)
        }

        fn record(&self, line: &str) {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
            let _ = writeln!(file, "{line}");
        }

        #[track_caller]
        fn check(&self, condition: bool, message: &str) {
            self.record(&format!(
                "{} {message}",
                if condition { "ok  " } else { "FAIL" }
            ));
            if !condition {
                let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
                panic!("{message} (full log: {}, {size} bytes)", self.0.display());
            }
        }
    }

    /// SAC-M0 (`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`):
    /// the ZCode version probe uses a command that does not start the GUI.
    ///
    /// Every route that asks a `zcode` for its version — the adapter's
    /// `detect_version`, the generic `installed_version::version_of`, and the
    /// recovery registry's declared probe run by `recovery_probe` — passes
    /// exactly `--version`, and none of them runs a `zcode` that is the
    /// desktop app (here a fake Electron layout behind a Nix-style wrapper).
    /// Each fake `zcode` appends its arguments to a tripwire file when run, so
    /// "not run" is observed, not inferred. Mocks: the two fake executables
    /// stand in for the ZCode desktop app and the ZCode CLI; running the real
    /// desktop app is exactly what this test exists to prevent.
    #[tokio::test]
    async fn sac_m0_zcode_probe_never_opens_gui() {
        let log = Log::new("sac_m0_zcode_probe_never_opens_gui");
        let dir = tempfile::tempdir().unwrap();
        let tripwire = dir.path().join("ran.txt");
        let record_args = format!("printf '%s\\n' \"$*\" >> '{}'\n", tripwire.display());

        // The declared probe arguments, in this module and in the registry.
        log.check(
            ZCODE_VERSION_PROBE_ARGS == ["--version"],
            "the ZCode probe passes exactly --version",
        );
        let zcode_probes: Vec<_> = ah_recovery_capability::registry()
            .entries()
            .iter()
            .filter(|entry| entry.key.software == ah_domain_types::AgentSoftware::Zcode)
            .map(|entry| entry.probe.clone())
            .collect();
        log.record(&format!("registry probes: {zcode_probes:?}"));
        log.check(
            !zcode_probes.is_empty(),
            "the registry declares a ZCode probe",
        );
        for probe in &zcode_probes {
            let ah_recovery_capability::ProbeSpec::VersionCommand {
                program,
                version_args,
            } = probe
            else {
                continue;
            };
            log.check(program == "zcode", "the registry probe runs zcode");
            log.check(
                version_args
                    .iter()
                    .map(String::as_str)
                    .eq(ZCODE_VERSION_PROBE_ARGS.iter().copied()),
                "the registry probe's arguments are the guarded --version",
            );
        }
        // No ZCode source passes --help to the binary.
        for source in [
            include_str!("zcode.rs"),
            include_str!("zcode_session/mod.rs"),
            include_str!("zcode_session/schema_template.rs"),
            include_str!("zcode_session/session_writer.rs"),
        ] {
            log.check(
                !source.contains(&format!("\"{}\"", "--help")),
                "no ZCode source passes a --help argument",
            );
        }

        // The desktop app: an Electron launcher beside resources/app.asar,
        // reached through a Nix makeWrapper-style script named zcode.
        let electron = dir.path().join("desktop/lib/ZCode/zcode");
        write_script(&electron, &format!("#!/bin/sh\n{record_args}exit 0\n"));
        std::fs::create_dir_all(dir.path().join("desktop/lib/ZCode/resources")).unwrap();
        std::fs::write(dir.path().join("desktop/lib/ZCode/resources/app.asar"), b"").unwrap();
        let desktop = dir.path().join("desktop/bin/zcode");
        write_script(
            &desktop,
            &format!(
                "#! /bin/sh -e\n{record_args}export XDG_DATA_DIRS=/x\nexec \"{}\"  \"$@\" \n",
                electron.display()
            ),
        );

        #[cfg(feature = "zcode")]
        {
            use crate::traits::AgentExecutor as _;
            let refused = crate::zcode::ZcodeAgent::with_binary(desktop.to_string_lossy())
                .detect_version()
                .await;
            log.record(&format!("detect_version(desktop): {refused:?}"));
            log.check(refused.is_err(), "detect_version refuses the desktop app");
        }
        let refused =
            crate::installed_version::version_of(&desktop, std::time::Duration::from_secs(10))
                .await;
        log.record(&format!("version_of(desktop): {refused:?}"));
        log.check(
            matches!(
                refused,
                Err(crate::installed_version::VersionProbeError::Refused { .. })
            ),
            "installed_version refuses the desktop app",
        );
        let environment = crate::recovery_probe::LaunchEnvironment {
            set: vec![("AH_ZCODE_BINARY".to_string(), desktop.display().to_string())],
            removed: Vec::new(),
        };
        let spec = ah_recovery_capability::ProbeSpec::VersionCommand {
            program: "zcode".to_string(),
            version_args: vec!["--version".to_string()],
        };
        let outcome = crate::recovery_probe::probe(
            ah_domain_types::AgentSoftware::Zcode,
            ah_recovery_capability::Backend::NativeCli,
            &spec,
            &environment,
            None,
        )
        .await;
        log.record(&format!("recovery probe(desktop): {outcome:?}"));
        log.check(
            !matches!(
                outcome,
                ah_recovery_capability::ProbeOutcome::Succeeded { .. }
            ),
            "the recovery probe refuses the desktop app",
        );
        let help_spec = ah_recovery_capability::ProbeSpec::VersionCommand {
            program: "zcode".to_string(),
            version_args: vec!["--help".to_string()],
        };
        let cli = dir.path().join("cli/bin/zcode");
        write_script(&cli, &format!("#!/bin/sh\n{record_args}echo 0.18.0\n"));
        let cli_environment = crate::recovery_probe::LaunchEnvironment {
            set: vec![("AH_ZCODE_BINARY".to_string(), cli.display().to_string())],
            removed: Vec::new(),
        };
        let outcome = crate::recovery_probe::probe(
            ah_domain_types::AgentSoftware::Zcode,
            ah_recovery_capability::Backend::NativeCli,
            &help_spec,
            &cli_environment,
            None,
        )
        .await;
        log.record(&format!("recovery probe(cli, --help): {outcome:?}"));
        log.check(
            !matches!(
                outcome,
                ah_recovery_capability::ProbeOutcome::Succeeded { .. }
            ),
            "the recovery probe refuses a declared --help",
        );
        log.check(
            !tripwire.exists(),
            "neither the desktop app nor its wrapper was run, and --help was never passed",
        );

        // The CLI is run, with exactly --version.
        #[cfg(feature = "zcode")]
        {
            use crate::traits::AgentExecutor as _;
            let version = crate::zcode::ZcodeAgent::with_binary(cli.to_string_lossy())
                .detect_version()
                .await;
            log.record(&format!("detect_version(cli): {version:?}"));
            log.check(
                version.map(|v| v.version).ok().as_deref() == Some("0.18.0"),
                "detect_version reads the CLI's version",
            );
        }
        let version =
            crate::installed_version::version_of(&cli, std::time::Duration::from_secs(10)).await;
        log.record(&format!("version_of(cli): {version:?}"));
        log.check(
            version.ok().as_deref() == Some("0.18.0"),
            "version_of reads the CLI's version",
        );
        let ran = std::fs::read_to_string(&tripwire).unwrap_or_default();
        log.record(&format!("tripwire:\n{ran}"));
        log.check(
            !ran.is_empty() && ran.lines().all(|line| line == "--version"),
            "the CLI was run only with --version",
        );
    }

    #[test]
    fn a_plain_cli_script_is_not_desktop_app() {
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("bin/zcode");
        write_script(&cli, "#!/bin/sh\necho 0.18.0\n");
        assert_eq!(desktop_app_marker(&cli), None);
        assert!(check_probe_target(&cli).is_ok());
    }
}
