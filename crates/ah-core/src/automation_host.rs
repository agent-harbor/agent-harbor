// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether the Electron automation host can start on this host, and what is
//! missing when it cannot.
//!
//! Browser automation (`ah browser`, `ah ask`, `ah agent ask-expert`, the
//! cloud-agent adapters, the browser step of `ah credentials`) runs in the
//! Electron app's automation host. `ah` itself is a static executable and
//! starts without the app or its libraries, so a command that needs the host
//! must say exactly what is missing (specs/Packaging.md § Package Hierarchy,
//! last paragraph; PKG-AREQ10; milestone BPP-M2p):
//!
//! - the app itself ([`AutomationHostProblem::AppMissing`]): it is part of the
//!   `agent-harbor` package;
//! - a shared library the dynamic loader cannot find
//!   ([`AutomationHostProblem::LibrariesMissing`]): the Electron runtime
//!   libraries are hard dependencies of the `.deb`, `.rpm` and Arch packages,
//!   so this is a broken install, or the `.apk` (whose glibc Electron cannot
//!   run on musl);
//! - on Linux, a compositor on a host without a display
//!   ([`AutomationHostProblem::SwayMissing`]): with neither `WAYLAND_DISPLAY`
//!   nor `DISPLAY`, the host runs inside a headless `sway` session, and `sway`
//!   is only a Recommends of the package (§ System Dependencies), so
//!   `--no-install-recommends` leaves it out.
//!
//! The command paths ([`crate::nodejs_interpreter::find_electron_for_automation`]
//! and `ah`'s display session) and `ah health`'s `automation-host` check read
//! the same functions, so they cannot disagree.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput;

/// Something that keeps the Electron automation host from starting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutomationHostProblem {
    /// No Electron app was found. `searched` is the human-readable list of the
    /// places looked at (and, in a development checkout, how to build one).
    AppMissing { searched: String },
    /// The app was found, but the dynamic loader cannot resolve these
    /// libraries (sonames, in the loader's order).
    LibrariesMissing {
        binary: PathBuf,
        sonames: Vec<String>,
    },
    /// Linux: neither `WAYLAND_DISPLAY` nor `DISPLAY` is set, and no
    /// compositor (`sway`, or the `weston` fallback) is on `PATH`.
    SwayMissing,
}

impl AutomationHostProblem {
    /// The stable `ah health` issue id.
    pub fn issue_id(&self) -> &'static str {
        match self {
            Self::AppMissing { .. } => "automation-host.app-missing",
            Self::LibrariesMissing { .. } => "automation-host.library-missing",
            Self::SwayMissing => "automation-host.sway-missing",
        }
    }

    /// One sentence naming what is missing.
    pub fn summary(&self) -> String {
        match self {
            Self::AppMissing { .. } => {
                "the Agent Harbor app, which hosts browser automation, is not installed".to_string()
            }
            Self::LibrariesMissing { binary, sonames } => format!(
                "the Agent Harbor app at {} cannot start: the dynamic loader cannot find {}",
                binary.display(),
                sonames.join(", ")
            ),
            Self::SwayMissing => "no display (neither WAYLAND_DISPLAY nor DISPLAY is set) and \
                                  `sway` is not installed"
                .to_string(),
        }
    }

    /// What to do about it.
    pub fn remedy(&self) -> String {
        match self {
            Self::AppMissing { searched } => format!(
                "{}\nOr, with a development build, set AH_ELECTRON_DEV_CHECKOUT to the absolute \
                 path of a checkout with a built electron-app, or set AH_ELECTRON_PATH to an \
                 Electron binary.\nChecked:\n{searched}",
                install_app_hint()
            ),
            Self::LibrariesMissing { .. } => {
                let mut text = "These libraries are dependencies of the agent-harbor package. \
                                Reinstall it so that the package manager installs them \
                                (`sudo apt install --reinstall agent-harbor`, \
                                `sudo dnf reinstall agent-harbor`, \
                                `sudo pacman -S agent-harbor`), or install the packages that \
                                provide them."
                    .to_string();
                if Path::new("/etc/alpine-release").exists() {
                    text.push_str(
                        " On Alpine the app cannot start: its bundled Electron is a glibc \
                         build, and browser automation is not supported there.",
                    );
                }
                text
            }
            Self::SwayMissing => "On a host without a display, browser automation runs the \
                                  Agent Harbor app in a headless sway session. Install sway \
                                  (`sudo apt install sway`, `sudo dnf install sway`); the \
                                  agent-harbor package recommends it, so an install without \
                                  recommended packages leaves it out. Or run the command from \
                                  a desktop session."
                .to_string(),
        }
    }
}

impl fmt::Display for AutomationHostProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.\n{}", capitalize(&self.summary()), self.remedy())
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// How to install the app on this platform: it is the `agent-harbor` package
/// on Linux, the app of the DMG and the cask on macOS, and the MSI on Windows
/// (PKG-AREQ10).
fn install_app_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Install Agent Harbor: `brew install --cask agent-harbor/tap/agent-harbor`, or the DMG \
         from https://get.agent-harbor.com."
    } else if cfg!(target_os = "windows") {
        "Install Agent Harbor from its MSI installer (https://get.agent-harbor.com)."
    } else {
        "The app is part of the agent-harbor package. Install or reinstall it \
         (`sudo apt install agent-harbor`, `sudo dnf install agent-harbor`, \
         `sudo pacman -S agent-harbor`), or use the Agent Harbor AppImage."
    }
}

// =============================================================================
// Missing libraries
// =============================================================================

/// The sonames a dynamic loader's listing reports missing, once each, in the
/// listing's order.
///
/// Reads both listings `ldd` prints:
/// - glibc (`ldd`, or `ld-linux*.so --list`): `\tlibgtk-3.so.0 => not found`
///   (<https://man7.org/linux/man-pages/man1/ldd.1.html>);
/// - musl's `ldd`: `Error loading shared library libgtk-3.so.0: No such file
///   or directory (needed by …)`.
pub fn parse_loader_listing(listing: &str) -> Vec<String> {
    let mut missing: Vec<String> = Vec::new();
    for line in listing.lines() {
        let line = line.trim();
        let soname = if let Some((name, rest)) = line.split_once("=>") {
            (rest.trim() == "not found").then(|| name.trim())
        } else if let Some(rest) = line.strip_prefix("Error loading shared library ") {
            rest.split_once(':').map(|(name, _)| name.trim())
        } else {
            None
        };
        if let Some(name) = soname.filter(|name| !name.is_empty()) {
            if !missing.iter().any(|known| known == name) {
                missing.push(name.to_string());
            }
        }
    }
    missing
}

/// The libraries `binary` needs that the loader cannot find, as listed by
/// running `lister` (a program followed by its leading arguments) on it.
///
/// `None` when the lister cannot be run. A binary that is not dynamically
/// linked (a script, a static executable) lists no library, so it yields an
/// empty list. The exit status is not used: glibc's `ldd` exits 0 with
/// missing libraries, musl's exits non-zero.
pub fn missing_libraries_with(lister: &[OsString], binary: &Path) -> Option<Vec<String>> {
    let (program, leading) = lister.split_first()?;
    let output = Command::new(program)
        .args(leading)
        .arg(binary)
        .stdin(Stdio::null())
        .reliable_output()
        .ok()?;
    let mut listing = String::from_utf8_lossy(&output.stdout).into_owned();
    listing.push('\n');
    listing.push_str(&String::from_utf8_lossy(&output.stderr));
    Some(parse_loader_listing(&listing))
}

/// The glibc dynamic loaders, for a host that has no `ldd` on `PATH`.
const LOADERS: &[&str] = &[
    "/lib64/ld-linux-x86-64.so.2",
    "/lib/ld-linux-aarch64.so.1",
    "/lib/ld-linux-x86-64.so.2",
];

/// The libraries the Electron executable `binary` needs that this host's
/// dynamic loader cannot find (the loader pre-check). It runs `ldd` from
/// `PATH`, else the glibc loader's `--list`; when neither can run, it reports
/// nothing rather than guessing. Linux only: elsewhere the app bundles its
/// libraries, and the list is empty.
pub fn missing_libraries(binary: &Path) -> Vec<String> {
    if !cfg!(target_os = "linux") {
        return Vec::new();
    }
    if let Ok(ldd) = which::which("ldd") {
        if let Some(missing) = missing_libraries_with(&[ldd.into_os_string()], binary) {
            return missing;
        }
    }
    for loader in LOADERS.iter().map(Path::new).filter(|loader| loader.is_file()) {
        let lister = [loader.as_os_str().to_owned(), OsString::from("--list")];
        if let Some(missing) = missing_libraries_with(&lister, binary) {
            return missing;
        }
    }
    tracing::debug!("no ldd or dynamic loader to list the app's libraries with");
    Vec::new()
}

// =============================================================================
// The display, or a compositor for a headless one
// =============================================================================

/// [`AutomationHostProblem::SwayMissing`] when neither `WAYLAND_DISPLAY` nor
/// `DISPLAY` is set (empty counts as unset) and neither `sway` nor the `weston`
/// fallback is a program `on_path` knows. Linux only: elsewhere the app uses
/// the platform's window server.
pub fn display_problem_with(
    env: &dyn Fn(&str) -> Option<OsString>,
    on_path: &dyn Fn(&str) -> bool,
) -> Option<AutomationHostProblem> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty());
    if set("WAYLAND_DISPLAY") || set("DISPLAY") {
        return None;
    }
    if on_path("sway") || on_path("weston") {
        return None;
    }
    Some(AutomationHostProblem::SwayMissing)
}

/// [`display_problem_with`] for this process's environment and `PATH`.
pub fn display_problem() -> Option<AutomationHostProblem> {
    display_problem_with(&|name| std::env::var_os(name), &|program| {
        which::which(program).is_ok()
    })
}

// =============================================================================
// Everything at once, for `ah health`
// =============================================================================

/// What `ah health` reports about the automation host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutomationHostDiagnosis {
    /// The Electron binary the commands would start, when one was found and
    /// its libraries resolve.
    pub app: Option<PathBuf>,
    /// Everything that keeps the host from starting, in the order a command
    /// meets them: the app or its libraries, then the display.
    pub problems: Vec<AutomationHostProblem>,
}

/// Diagnose the automation host the way a command that needs it resolves it:
/// [`crate::nodejs_interpreter::find_electron_for_automation`] (which includes
/// the loader pre-check), then [`display_problem`]. Unlike a command, it does
/// not stop at the first problem. Read-only: it starts nothing but the loader
/// listing.
pub fn diagnose() -> AutomationHostDiagnosis {
    let mut problems = Vec::new();
    let app = match crate::nodejs_interpreter::find_electron_for_automation() {
        Ok(config) => Some(config.binary_path),
        Err(crate::nodejs_interpreter::NodejsInterpreterError::AutomationHost(problem)) => {
            problems.push(problem);
            None
        }
        Err(other) => {
            // A bare Electron with no built app, or a development checkout
            // that AH_ELECTRON_DEV_CHECKOUT names but that is refused.
            problems.push(AutomationHostProblem::AppMissing {
                searched: format!("  {other}"),
            });
            None
        }
    };
    problems.extend(display_problem());
    AutomationHostDiagnosis { app, problems }
}

#[cfg(test)]
mod tests {
    //! Mock justification: `fake_lister` is a shell script that prints a
    //! loader listing, so the parser and the lister plumbing are shown
    //! independently of this host's libraries. The real loader is exercised
    //! by `real_ldd_names_a_library_the_loader_cannot_find` (a copy of a real
    //! executable given an extra NEEDED entry with patchelf) and by the
    //! container test tests/native-linux-package-headless/. The display check
    //! takes its environment and PATH as closures so that the developer's own
    //! session cannot decide the outcome.

    use super::*;
    use std::collections::HashMap;

    const GLIBC_LISTING: &str = "\tlinux-vdso.so.1 (0x00007ffc5d1f2000)\n\
         \tlibgtk-3.so.0 => not found\n\
         \tlibnss3.so => /lib/x86_64-linux-gnu/libnss3.so (0x00007f0e0c000000)\n\
         \tlibasound.so.2 => not found\n\
         \tlibgtk-3.so.0 => not found\n\
         \t/lib64/ld-linux-x86-64.so.2 (0x00007f0e0d000000)\n";

    const MUSL_LISTING: &str = "\t/lib/ld-musl-x86_64.so.1 (0x7f6f1c0a4000)\n\
         Error loading shared library libgtk-3.so.0: No such file or directory (needed by /x/agent-harbor-gui)\n\
         Error loading shared library libasound.so.2: No such file or directory (needed by /x/agent-harbor-gui)\n\
         Error relocating /x/agent-harbor-gui: gtk_init: symbol not found\n";

    #[test]
    fn glibc_listing_names_each_missing_soname_once_in_order() {
        assert_eq!(
            parse_loader_listing(GLIBC_LISTING),
            vec!["libgtk-3.so.0".to_string(), "libasound.so.2".to_string()]
        );
    }

    #[test]
    fn musl_listing_names_the_missing_sonames() {
        assert_eq!(
            parse_loader_listing(MUSL_LISTING),
            vec!["libgtk-3.so.0".to_string(), "libasound.so.2".to_string()]
        );
    }

    #[test]
    fn a_complete_or_static_listing_names_nothing() {
        assert!(parse_loader_listing("\tnot a dynamic executable\n").is_empty());
        assert!(
            parse_loader_listing("\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f)\n")
                .is_empty()
        );
    }

    #[cfg(unix)]
    fn fake_lister(dir: &Path, listing: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-ldd");
        std::fs::write(
            &path,
            format!("#!/bin/sh\ncat <<'EOF'\n{listing}EOF\nexit 1\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn the_lister_output_is_read_whatever_its_exit_status() {
        let dir = tempfile::TempDir::new().unwrap();
        let lister = fake_lister(dir.path(), GLIBC_LISTING);
        assert_eq!(
            missing_libraries_with(&[lister.into_os_string()], Path::new("/x/app")),
            Some(vec![
                "libgtk-3.so.0".to_string(),
                "libasound.so.2".to_string()
            ])
        );
    }

    #[test]
    fn a_lister_that_cannot_run_reports_nothing() {
        assert_eq!(
            missing_libraries_with(
                &[OsString::from("/nonexistent/ah-test-ldd")],
                Path::new("/x/app")
            ),
            None
        );
    }

    /// The real `ldd` on a copy of a real executable that names one library
    /// no host has. Needs patchelf, which the dev shell provides.
    #[cfg(target_os = "linux")]
    #[test]
    fn real_ldd_names_a_library_the_loader_cannot_find() {
        let patchelf = which::which("patchelf").expect("patchelf on PATH (the dev shell has it)");
        let dir = tempfile::TempDir::new().unwrap();
        let ls = which::which("ls").expect("ls on PATH");
        let app = dir.path().join("agent-harbor-gui");
        std::fs::copy(std::fs::canonicalize(&ls).unwrap(), &app).unwrap();
        // The store copy is read-only; patchelf rewrites the file in place.
        std::fs::set_permissions(&app, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let status = Command::new(patchelf)
            .args(["--add-needed", "libah-test-missing.so.7"])
            .arg(&app)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(
            missing_libraries(&app),
            vec!["libah-test-missing.so.7".to_string()]
        );
        // Vacuity guard: the unmodified executable resolves.
        assert!(missing_libraries(&std::fs::canonicalize(&ls).unwrap()).is_empty());
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> =
            pairs.iter().map(|(k, v)| ((*k).to_string(), OsString::from(*v))).collect();
        move |name| map.get(name).cloned()
    }

    fn path_of(programs: &'static [&'static str]) -> impl Fn(&str) -> bool {
        move |program| programs.contains(&program)
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn no_display_and_no_compositor_names_sway() {
        let problem = display_problem_with(&env_of(&[]), &path_of(&[])).expect("a problem");
        assert_eq!(problem, AutomationHostProblem::SwayMissing);
        let text = problem.to_string();
        assert!(text.contains("`sway`"), "{text}");
        assert!(
            text.contains("WAYLAND_DISPLAY") && text.contains("DISPLAY"),
            "{text}"
        );
        // Empty values count as unset.
        assert_eq!(
            display_problem_with(
                &env_of(&[("WAYLAND_DISPLAY", ""), ("DISPLAY", "")]),
                &path_of(&[])
            ),
            Some(AutomationHostProblem::SwayMissing)
        );
    }

    #[test]
    fn a_display_or_a_compositor_is_enough() {
        for env in [
            &[("WAYLAND_DISPLAY", "wayland-0")][..],
            &[("DISPLAY", ":0")][..],
        ] {
            assert_eq!(display_problem_with(&env_of(env), &path_of(&[])), None);
        }
        assert_eq!(
            display_problem_with(&env_of(&[]), &path_of(&["sway"])),
            None
        );
        assert_eq!(
            display_problem_with(&env_of(&[]), &path_of(&["weston"])),
            None
        );
    }

    #[test]
    fn each_message_names_what_is_missing() {
        let app = AutomationHostProblem::AppMissing {
            searched:
                "  - /var/lib/agent-harbor/current/opt/agent-harbor/electron/agent-harbor-gui"
                    .to_string(),
        };
        let text = app.to_string();
        assert!(text.contains("Agent Harbor app"), "{text}");
        assert!(text.contains("/var/lib/agent-harbor/current"), "{text}");
        if cfg!(target_os = "linux") {
            assert!(text.contains("agent-harbor package"), "{text}");
        }
        assert!(!text.contains("GUI application"), "{text}");

        let libs = AutomationHostProblem::LibrariesMissing {
            binary: PathBuf::from("/x/agent-harbor-gui"),
            sonames: vec!["libgtk-3.so.0".to_string(), "libasound.so.2".to_string()],
        };
        let text = libs.to_string();
        assert!(text.contains("libgtk-3.so.0, libasound.so.2"), "{text}");
        assert!(text.contains("agent-harbor package"), "{text}");

        assert_eq!(app.issue_id(), "automation-host.app-missing");
        assert_eq!(libs.issue_id(), "automation-host.library-missing");
        assert_eq!(
            AutomationHostProblem::SwayMissing.issue_id(),
            "automation-host.sway-missing"
        );
    }
}
