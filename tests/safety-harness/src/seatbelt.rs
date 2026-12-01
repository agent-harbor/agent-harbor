// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Layer 2 on macOS: a Seatbelt profile that denies every write outside the
//! harness's own read-write directory, applied by `sandbox_init(3)` in a
//! helper process that then `exec`s the workload.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § Testing, layer 2 ("read-only host
//! view"); milestone S5 deliverable 3. The Linux counterpart is
//! [`crate::SbxHelperLauncher`], which seals the whole mount tree with
//! `sbx-helper --static-mode`. macOS has no mount namespaces, so the
//! boundary is a Seatbelt (`sandbox_init(3)`) profile instead, and the
//! difference in mechanism is why this module exists rather than a flag on
//! the Linux launcher.
//!
//! # Why `sandbox_init(3)` in a helper, and NOT `sandbox-exec(1)`
//!
//! Apple ships `/usr/bin/sandbox-exec`, which applies a profile to itself
//! and `exec`s its command — exactly what is wanted, and what
//! `ah_macos_launcher::stand_in_command` uses for a launcher that must
//! outlive its child. It cannot be used here, and the reason is layer 3.
//!
//! The exec-time veto is a `DYLD_INSERT_LIBRARIES` shim. `sandbox-exec` is an
//! `arm64e` system binary carrying `SF_RESTRICTED`, so putting it in the
//! launch chain makes dyld either drop `DYLD_*` for everything below it (on a
//! SIP-enabled host) or refuse to load the `arm64` shim into the `arm64e`
//! image at all. Measured here, 2026-11-18, macOS 26.5.1 arm64:
//!
//! ```text
//! DYLD_INSERT_LIBRARIES=<arm64 shim> /usr/bin/sandbox-exec -f <profile> <bash> -c true
//! dyld[…]: terminating because inserted dylib '<shim>' could not be loaded:
//!   (mach-o file, but is an incompatible architecture (have 'arm64', need 'arm64e'))
//! ```
//!
//! which is the same `Incompatible(PointerAuthentication)` verdict
//! `exec-image-compat` already reports for `/usr/bin/env` (milestone S5
//! deliverable 1). A cargo-built helper is an ordinary `arm64` image with no
//! restricted flags, so the shim loads into it and survives its `exec` of the
//! workload — measured in the same session, with the shim's constructor
//! observed in both the helper and the shell it `exec`ed.
//!
//! The helper is [`ah_macos_launcher`]'s own binary, used through its
//! `--profile` option: this harness owns the profile text end to end (its
//! claim is about what the profile does *not* allow, which a vocabulary of
//! allowances cannot express), and the launcher applies exactly that.
//!
//! # What the profile denies
//!
//! Everything, and then it re-opens what a workload needs:
//!
//! - **writes**: only under the harness's `rw/` directory. `(deny default)`
//!   plus an explicit `(deny file-write*)`, with one `(allow file-write*
//!   (subpath <rw>))`. Seatbelt resolves a path before matching it, so a
//!   symlink out of `rw/` and a `..` chain are each denied — measured by
//!   `layer2_refuses_every_shape_of_escape_from_the_read_write_area` in
//!   `tests/layers_fail_closed.rs`, NOT by the tests in this module, which
//!   only ever look at the profile text. Two further shapes are named there
//!   and are not yet measurements: a `mv` out of `rw/` (no `mv` is on the
//!   sandboxed `PATH`, so that leg exits 127 and asserts nothing — review
//!   finding 2026-11-19, recorded in the milestone's Outstanding Tasks), and
//!   a symlink to `/`, which is deliberately not aimed because a write to a
//!   sealed system volume fails whether a sandbox is in place or not.
//! - **`exec`**: allowed everywhere, then refused for each absolute path the
//!   Linux launcher would have bound a recording stub over. There are no bind
//!   mounts here and `/bin` cannot be shadowed, so layer 4's "the real
//!   removal tools are unreachable" is a refusal to `exec` them rather than a
//!   replacement of them. See [`profile`].
//! - **the network**: outbound to loopback only. `network*` has to be
//!   allowed as a whole because that is the only rule AF_UNIX connect answers
//!   to on macOS 26 — measured: `(allow network-outbound (remote unix-socket
//!   …))` leaves the connect denied in every filter spelling, `path`,
//!   `subpath` and `literal` alike — and the exec-time veto reaches its check
//!   server over AF_UNIX. The filtered denies that follow take the internet
//!   back out again, and that is the half this profile relies on and the half
//!   that was measured: with them in place an outbound connection to a
//!   non-loopback address is denied both by literal IP and by name, while
//!   loopback and AF_UNIX still connect. The `network-bind` pair is there for
//!   symmetry and is *not* load-bearing — a listener the workload opens is
//!   not a way out of the temporary directory, and `0.0.0.0` was observed to
//!   bind anyway.
//! - **devices**: `/dev/null`, `/dev/zero`, `/dev/dtracehelper`, `/dev/tty`
//!   and the pseudo-terminal slaves, one at a time. Not `/dev` as a whole,
//!   which the agent-launching profile allows
//!   (`crates/ah-cli/src/sandbox.rs`) and which a profile whose point is that
//!   nothing outside one directory is writable cannot: `/dev` holds the raw
//!   disk devices.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{LaunchRequest, SandboxLauncher};

/// Where a test is told to find the built launcher, by
/// `scripts/build-macos-launcher-for-tests.sh`.
pub const LAUNCHER_ENV: &str = "AH_MACOS_LAUNCHER_BIN";

/// The character devices the profile re-opens, and the operations each gets.
///
/// `file-write-data` is the data operation alone: nothing here can create,
/// unlink, rename or re-mode a device node, and the profile's
/// `(deny file-write*)` still covers every device these rules do not name.
/// `/dev/dtracehelper` is opened by libSystem's start-up code, so a profile
/// without it makes every process log a denial before it runs; the
/// pseudo-terminal slaves are matched by the one shape `devfs` gives them
/// (`/dev/ttys000`, `/dev/ttys001`, …), because a test that drives a terminal
/// UI writes to and resizes the slave side.
const DEVICE_RULES: &[&str] = &[
    "(allow file-read* file-write-data (literal \"/dev/null\") (literal \"/dev/zero\") \
     (literal \"/dev/dtracehelper\"))",
    "(allow file-write-data file-ioctl (literal \"/dev/tty\") (regex #\"^/dev/ttys[0-9]+$\"))",
];

/// Characters an SBPL string literal cannot carry.
///
/// The profile is assembled by interpolating paths into `"…"` literals, so a
/// path holding a quote or a backslash could change the rules rather than
/// being matched by them. Rather than inventing an escape that Seatbelt's
/// own parser may or may not share, such a path is refused: every path this
/// harness interpolates is a temporary directory it created itself, so a
/// refusal here means the base directory the caller passed is unusable, and
/// that is worth saying out loud.
fn check_sbpl_path(path: &Path) -> Result<&str, String> {
    let text = path.to_str().ok_or_else(|| {
        format!(
            "{} is not valid UTF-8, so it cannot be named in a Seatbelt profile",
            path.display()
        )
    })?;
    if !path.is_absolute() {
        return Err(format!(
            "{text} is not absolute; a Seatbelt rule matches resolved absolute paths only"
        ));
    }
    if let Some(bad) = text.chars().find(|c| *c == '"' || *c == '\\' || c.is_control()) {
        return Err(format!(
            "{text} holds {bad:?}, which cannot appear in a Seatbelt profile's string literal; \
             pass a base directory whose path has none"
        ));
    }
    Ok(text)
}

/// The profile [`SeatbeltLauncher`] applies: writes confined to `rw_dir`, and
/// `exec` refused for each path in `exec_denied`.
///
/// `exec_denied` is layer 4's half of the profile. The harness passes the
/// *targets* of the read-only binds it would use on Linux — the absolute
/// paths of the real removal tools — and each becomes a
/// `(deny process-exec (literal …))` after the blanket exec allowance, so the
/// last matching rule is the deny. The read allowance is deliberately not
/// withdrawn: a test proving the refusal came from the `exec` has to be able
/// to see that the program is still there.
///
/// # Errors
///
/// A path that cannot be named in a profile ([`check_sbpl_path`]).
pub fn profile(rw_dir: &Path, exec_denied: &[PathBuf]) -> Result<String, String> {
    let rw = check_sbpl_path(rw_dir)?;
    let mut lines = vec![
        "(version 1)".to_string(),
        ";; tests/safety-harness layer 2: nothing outside the one read-write".to_string(),
        ";; directory may be written. See src/seatbelt.rs.".to_string(),
        "(deny default)".to_string(),
        "(deny file-write*)".to_string(),
        "(deny process-exec)".to_string(),
        // The workload must be able to read the system it runs on: the
        // sandbox is about writes, and a read-only host view is exactly what
        // the Linux arm provides too.
        "(allow file-read* (subpath \"/\"))".to_string(),
        "(allow process-exec (subpath \"/\"))".to_string(),
        "(allow process-fork)".to_string(),
        // Without it GNU coreutils and anything else that sizes a buffer
        // from a kernel parameter fails with "memory exhausted".
        "(allow sysctl-read)".to_string(),
        // A Bun or Node agent maps its own code executable, and a Nix-store
        // dynamic library is mapped from outside every allowance above.
        "(allow file-map-executable)".to_string(),
        // A shell kills its own children, and a case's launch is reaped by
        // signalling the tree it started.
        "(allow signal (target same-sandbox))".to_string(),
        format!("(allow file-write* (subpath \"{rw}\"))"),
        format!("(allow file-read* (subpath \"{rw}\"))"),
        // Loopback only. `network*` as a whole is the only rule AF_UNIX
        // connect answers to on macOS 26 (measured), and layer 3's veto
        // reaches its check server over AF_UNIX; the two filtered denies
        // that follow take the internet back out, and the two filtered
        // allowances after them put loopback back in. Each filtered rule
        // would also win over an unfiltered one in either order.
        "(allow network*)".to_string(),
        "(deny network-outbound (remote ip \"*:*\"))".to_string(),
        "(deny network-bind (local ip \"*:*\"))".to_string(),
        "(allow network-outbound (remote ip \"localhost:*\"))".to_string(),
        "(allow network-bind (local ip \"localhost:*\"))".to_string(),
    ];
    lines.extend(DEVICE_RULES.iter().map(|rule| (*rule).to_string()));
    for path in exec_denied {
        let path = check_sbpl_path(path)?;
        lines.push(format!("(deny process-exec (literal \"{path}\"))"));
    }
    lines.push(String::new());
    Ok(lines.join("\n"))
}

/// The production macOS launcher: `ah-macos-launcher --profile <profile>
/// --workdir <cwd> -- <argv>`, with [`profile`]'s text.
///
/// The profile is derived from the launch request on every call rather than
/// stored, so the launcher cannot hold a profile that has stopped describing
/// the directory it is launching into.
#[derive(Debug, Clone)]
pub struct SeatbeltLauncher {
    launcher: PathBuf,
}

impl SeatbeltLauncher {
    /// Use the `ah-macos-launcher` binary at `launcher`.
    pub fn new(launcher: impl Into<PathBuf>) -> Self {
        Self {
            launcher: launcher.into(),
        }
    }

    /// The launcher binary.
    pub fn launcher(&self) -> &Path {
        &self.launcher
    }

    /// The profile this launcher would apply for `request`.
    ///
    /// The harness records it in its evidence log, which is where a reader
    /// of a run checks what layer 2 actually was.
    ///
    /// # Errors
    ///
    /// As [`profile`].
    pub fn profile_for(&self, request: &LaunchRequest<'_>) -> Result<String, String> {
        profile(request.rw_dir, &exec_denied_from(request))
    }
}

/// Layer 4's `exec` denies, taken from the read-only binds the Linux arm
/// would install: each bind's *target* is an absolute path of a real removal
/// tool, and on macOS it is refused the `exec` instead of being shadowed.
///
/// Reusing the same list is what keeps the two arms honest about the same
/// thing: a configuration with `bind_absolute_paths` turned off produces no
/// binds, so it produces no `exec` denies either, and layer 4's canary
/// refuses on both platforms.
fn exec_denied_from(request: &LaunchRequest<'_>) -> Vec<PathBuf> {
    let mut denied: Vec<PathBuf> = Vec::new();
    for (_, target) in request.readonly_binds {
        if !denied.contains(target) {
            denied.push(target.clone());
        }
    }
    denied
}

impl SandboxLauncher for SeatbeltLauncher {
    fn command(&self, request: &LaunchRequest<'_>) -> Command {
        let mut command = Command::new(&self.launcher);
        // A profile that cannot be built is passed on as the unreadable text
        // of the error: `sandbox_init` then refuses it, the launcher exits
        // non-zero with that text on stderr, and the preflight reports a
        // layer-2 failure naming it. `command` cannot return an error, and
        // falling back to *no* profile is the one outcome that must never
        // happen.
        let profile = self.profile_for(request).unwrap_or_else(|reason| {
            format!(
                ";; The safety harness could not build a profile: {reason}\n\
                 ;; What follows is not valid SBPL, deliberately: `sandbox_init`\n\
                 ;; refuses it, the launcher exits non-zero with that on stderr,\n\
                 ;; and the preflight reports a layer-2 failure. The harness\n\
                 ;; validates the profile once at establishment, so this is\n\
                 ;; unreachable in practice; launching with LESS of a sandbox is\n\
                 ;; the one outcome a failure here must not produce.\n\
                 (unbuildable-profile)\n"
            )
        });
        command
            .arg("--profile")
            .arg(profile)
            .arg("--workdir")
            .arg(request.cwd)
            .arg("--")
            .args(request.argv);
        command
    }

    fn describe(&self, request: &LaunchRequest<'_>) -> String {
        match self.profile_for(request) {
            Ok(profile) => format!(
                "{} --profile <below> --workdir {}\n{profile}",
                self.launcher.display(),
                request.cwd.display()
            ),
            Err(reason) => format!(
                "{} cannot build a profile for {}: {reason}",
                self.launcher.display(),
                request.rw_dir.display()
            ),
        }
    }
}

/// Locate `ah-macos-launcher`: [`LAUNCHER_ENV`] when set, otherwise build it
/// from this checkout and use `<target>/debug/ah-macos-launcher`.
///
/// The same shape as [`crate::resolve_sbx_helper`], and for the same reason:
/// building rather than trusting an existing binary keeps a stale launcher —
/// one predating `--profile` — from being used, and under `cargo nextest` the
/// build has already happened in the setup phase.
///
/// # Errors
///
/// [`LAUNCHER_ENV`] naming something that is not a file; no workspace root
/// above this crate; a `cargo build` that fails or overruns its bound.
pub fn resolve_macos_launcher() -> Result<PathBuf, String> {
    crate::sandbox::resolve_workspace_binary(LAUNCHER_ENV, "ah-macos-launcher")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn request<'a>(
        rw: &'a Path,
        cwd: &'a Path,
        binds: &'a [(PathBuf, PathBuf)],
        argv: &'a [OsString],
    ) -> LaunchRequest<'a> {
        LaunchRequest {
            rw_dir: rw,
            cwd,
            readonly_binds: binds,
            argv,
        }
    }

    /// The profile names the read-write directory once as the only write
    /// allowance, refuses every bind target's `exec` after the blanket exec
    /// allowance, and never grants `/dev` as a whole.
    #[test]
    fn the_profile_opens_one_directory_and_closes_each_bound_program() {
        let text = profile(
            Path::new("/base/root/rw"),
            &[PathBuf::from("/bin/rm"), PathBuf::from("/bin/rmdir")],
        )
        .expect("a profile");
        // Every `allow` rule granting `file-write*`, whatever filter it
        // carries — counting the `(subpath` spelling alone would not see a
        // `(literal …)`, a `(regex …)` or an unfiltered `(allow file-write*)`,
        // and each of those is a second write allowance this assertion exists
        // to forbid. One rule per line, so a line is a rule.
        //
        // `file-write*` matches as a whole token: it is not a substring of
        // the `file-write-data` the device rules grant, which is the data
        // operation alone and deliberately not covered here.
        let write_allowances: Vec<&str> = text
            .lines()
            .filter(|line| line.trim_start().starts_with("(allow ") && line.contains("file-write*"))
            .collect();
        assert_eq!(
            write_allowances,
            ["(allow file-write* (subpath \"/base/root/rw\"))"],
            "{text}"
        );
        assert!(text.contains("(deny file-write*)"), "{text}");

        let exec_allow =
            text.find("(allow process-exec (subpath \"/\"))").expect("the exec allowance");
        for program in ["/bin/rm", "/bin/rmdir"] {
            let rule = format!("(deny process-exec (literal \"{program}\"))");
            let at = text.find(&rule).unwrap_or_else(|| panic!("{rule} missing from {text}"));
            assert!(exec_allow < at, "{text}");
        }
        assert!(
            text.contains("(allow file-read* (subpath \"/\"))"),
            "{text}"
        );
        assert!(
            !text.contains("(allow file-write* (subpath \"/dev\"))"),
            "{text}"
        );
        for device in ["/dev/disk0", "/dev/rdisk0"] {
            assert!(!text.contains(device), "{text}");
        }
    }

    /// Loopback stays reachable and the internet does not, and the two
    /// filtered denies come after the blanket `network*` they narrow.
    #[test]
    fn the_profile_is_loopback_only() {
        let text = profile(Path::new("/base/root/rw"), &[]).expect("a profile");
        let all = text.find("(allow network*)").expect("the blanket allowance");
        for rule in [
            "(deny network-outbound (remote ip \"*:*\"))",
            "(deny network-bind (local ip \"*:*\"))",
        ] {
            let at = text.find(rule).unwrap_or_else(|| panic!("{rule} missing from {text}"));
            assert!(all < at, "{text}");
            let loopback = text
                .find("(allow network-outbound (remote ip \"localhost:*\"))")
                .expect("the loopback allowance");
            assert!(at < loopback, "{text}");
        }
    }

    /// A path a profile cannot carry is refused rather than escaped.
    #[test]
    fn a_path_that_cannot_be_named_in_a_profile_is_refused() {
        for bad in ["/base/\"quoted\"/rw", "/base/back\\slash/rw", "relative/rw"] {
            let error = profile(Path::new(bad), &[]).expect_err(&format!("accepted {bad}"));
            assert!(
                error.contains("Seatbelt") || error.contains("absolute"),
                "{bad}: {error}"
            );
        }
        let error = profile(Path::new("/ok/rw"), &[PathBuf::from("/bin/\"rm")])
            .expect_err("accepted a quoted bind target");
        assert!(error.contains("Seatbelt"), "{error}");
    }

    /// The launch command names the launcher, carries the profile and the
    /// working directory, and ends with the workload's argv after `--`.
    #[test]
    fn the_launch_command_carries_the_profile_and_the_argv() {
        let binds = [(PathBuf::from("/stubs/rm"), PathBuf::from("/bin/rm"))];
        let argv = [
            OsString::from("/bin/sh"),
            OsString::from("-c"),
            OsString::from("true"),
        ];
        let launcher = SeatbeltLauncher::new("/target/debug/ah-macos-launcher");
        let request = request(
            Path::new("/base/root/rw"),
            Path::new("/base/root/rw/workspace"),
            &binds,
            &argv,
        );
        let command = launcher.command(&request);
        let rendered: Vec<String> =
            command.get_args().map(|arg| arg.to_string_lossy().into_owned()).collect();
        assert_eq!(
            command.get_program(),
            Path::new("/target/debug/ah-macos-launcher")
        );
        assert_eq!(rendered[0], "--profile");
        assert!(
            rendered[1].contains("(deny process-exec (literal \"/bin/rm\"))"),
            "{rendered:?}"
        );
        assert_eq!(rendered[2], "--workdir");
        assert_eq!(rendered[3], "/base/root/rw/workspace");
        assert_eq!(rendered[4], "--");
        assert_eq!(rendered[5..], ["/bin/sh", "-c", "true"]);
    }

    /// `sandbox_init` compiles the profile, so a profile that is merely
    /// well-formed to this module is not enough: the real compiler has to
    /// accept it. `sandbox-exec` is used here ONLY as a profile compiler —
    /// nothing is launched through it for a measurement, which is what the
    /// module docs rule out.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_profile_compiler_accepts_the_profile() {
        let dir = tempfile::Builder::new()
            .prefix("ah-seatbelt-profile-")
            .tempdir()
            .expect("a scratch directory");
        let rw = dir.path().join("rw");
        std::fs::create_dir_all(&rw).expect("the read-write directory");
        let rw = std::fs::canonicalize(&rw).expect("canonical");
        let text = profile(&rw, &[PathBuf::from("/bin/rm")]).expect("a profile");
        // `reliable_output` rather than `Command::output`, which this
        // repository disallows (#681): the latter can lose output a child
        // wrote just before it exited, and the stderr of a refused profile
        // is the whole diagnosis here.
        let output = ah_process_output::ReliableOutput::reliable_output(
            std::process::Command::new("/usr/bin/sandbox-exec")
                .arg("-p")
                .arg(&text)
                .arg("/usr/bin/true")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null()),
        )
        .expect("run the profile compiler");
        assert!(
            output.status.success(),
            "the profile was refused: {}\n{text}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
