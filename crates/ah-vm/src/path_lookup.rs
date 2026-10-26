// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Portable `$PATH` lookup for the external tools the VM backends drive.
//!
//! Every backend has to answer the same question before it shells out: "is
//! `qemu-img` / `oscdimg.exe` / `docker` actually installed here?". This module
//! is the single answer, so the rule cannot drift between backends.
//!
//! # Why not `sh -c "command -v <name>"`
//!
//! [`qemu_kvm`](crate::backends::qemu_kvm) used to probe with
//! `sh -c "command -v <name>"`, ungated by platform, and its doc comment
//! claimed `command -v` was "more portable than `which`". That is true *among
//! POSIX shells* and false on the platform actually at issue: Windows has no
//! `sh`, so the spawn fails and the probe reports **every** tool absent. A
//! developer with QEMU on `%PATH%` is told `qemu-system binary not found in
//! PATH` — a silent false negative that sends them looking for a fault in
//! their QEMU install rather than in this probe.
//!
//! The `where.exe`-based twin in [`hyperv`](crate::backends::hyperv) has the
//! mirror-image problem: it is a subprocess spawn that only resolves on
//! Windows, in a module that compiles everywhere.
//!
//! [`which`] performs the same `PATH` walk a shell would, in-process, and on
//! Windows additionally honours `%PATHEXT%` — so a bare `qemu-img` matches
//! `qemu-img.exe`, which no amount of literal `PATH`-joining would. It is
//! already this crate's convention (`backends::docker` used it directly) and
//! the repository's (see `ah_agents::binary_resolver`,
//! `ah_container_runtime::locate_program`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Locate `program` on an explicit search path.
///
/// Factored out of [`locate_program`] solely so the resolution rule can be
/// exercised against a hermetic, single-directory search path — one that
/// deliberately contains no shell — which is what pins the regression tests
/// below. Product code calls [`locate_program`] / [`program_exists`].
///
/// `cwd` matters only for a `program` that already contains a path separator,
/// which is resolved relative to it rather than searched for. No probe caller
/// passes such a name, so it acts purely as the "not found" anchor.
pub(crate) fn locate_program_in(
    program: &str,
    search_path: Option<&OsStr>,
    cwd: &Path,
) -> Option<PathBuf> {
    which::which_in(program, search_path, cwd).ok()
}

/// Locate an executable on this process's `PATH`, without spawning anything.
///
/// Returns the resolved absolute path, or `None` when the program is not
/// installed. See the [module docs](self) for why this does not shell out.
pub(crate) fn locate_program(program: &str) -> Option<PathBuf> {
    // Spelled out in terms of `locate_program_in` (rather than calling
    // `which::which`, which is the same thing) so that the product path and the
    // path the regression tests exercise are one function. An unreadable
    // working directory falls back to `.` rather than turning into a spurious
    // "not found".
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    locate_program_in(program, std::env::var_os("PATH").as_deref(), &cwd)
}

/// Whether `program` can be found on this host's `PATH`.
///
/// This is the predicate the backends use to decide whether a helper tool
/// (`qemu-img`, `cloud-localds`, `genisoimage`, `mkisofs`, `oscdimg.exe`,
/// `docker`, …) is installed.
pub(crate) fn program_exists(program: &str) -> bool {
    locate_program(program).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The directory holding the running test binary, plus the name it should
    /// be found under when searching that directory.
    ///
    /// On Windows the file on disk is `<stem>.exe` while the searched-for name
    /// is the bare `<stem>` — exactly the `%PATHEXT%` case a naive `PATH` join
    /// gets wrong, and the reason the probe must go through `which` rather
    /// than through `dir.join(name).is_file()`.
    fn own_binary_dir_and_stem() -> (PathBuf, String) {
        let exe = std::env::current_exe().expect("test binary path");
        let dir = exe.parent().expect("test binary has a parent directory").to_path_buf();
        let stem = exe
            .file_stem()
            .and_then(OsStr::to_str)
            .expect("test binary has a UTF-8 file stem")
            .to_owned();
        (dir, stem)
    }

    /// REGRESSION: the tool probe must resolve executables **without a POSIX
    /// shell**, and must honour the search path it is given.
    ///
    /// The search path handed in here holds exactly one directory — the one
    /// containing this test binary — and demonstrably no `sh` (asserted, so
    /// the test cannot silently stop proving anything). The previous
    /// implementation spawned `sh -c "command -v <name>"`: it consulted the
    /// *ambient* shell regardless of the search path, so it did no path-scoped
    /// resolution at all and answered "not found" for a program that is
    /// plainly right there.
    ///
    /// That is the Windows failure mode verbatim. A stock Windows host has no
    /// `sh`, so `QemuKvmOrchestrator::with_base_dir` returned
    /// `NotAvailable("qemu-system binary not found in PATH")` with QEMU
    /// installed and on `%PATH%`.
    #[test]
    #[serial_test::parallel(env)]
    fn program_resolution_needs_no_shell_on_the_search_path() {
        let (dir, stem) = own_binary_dir_and_stem();
        let search_path = OsStr::new(dir.as_os_str());

        assert!(
            locate_program_in("sh", Some(search_path), &dir).is_none(),
            "the hermetic search path {} must not contain a shell, or this \
             test proves nothing",
            dir.display()
        );

        let found = locate_program_in(&stem, Some(search_path), &dir).unwrap_or_else(|| {
            panic!(
                "`{stem}` must resolve from {} without a shell (this is the \
                 Windows false-negative regression)",
                dir.display()
            )
        });
        assert!(
            found.is_file(),
            "resolution must yield the real file, got {}",
            found.display()
        );
    }

    /// The probe must find a program that is present under a platform-specific
    /// executable extension, given only its bare stem.
    ///
    /// On Windows this is the `%PATHEXT%` requirement: the QEMU tools install
    /// as `qemu-img.exe` / `qemu-system-x86_64.exe`, and the backends ask for
    /// them by the bare Unix name. A `PATH`-join probe (and `command -v` under
    /// a POSIX shell that does not apply `PATHEXT`) misses those. On Unix the
    /// stem *is* the filename, so the same assertion holds trivially and the
    /// test stays meaningful — and identical — on every platform.
    #[test]
    #[serial_test::parallel(env)]
    fn bare_stem_resolves_to_the_platform_executable_file_name() {
        let (dir, stem) = own_binary_dir_and_stem();
        let resolved = locate_program_in(&stem, Some(OsStr::new(dir.as_os_str())), &dir)
            .expect("own binary must resolve by bare stem");

        let expected_file_name = std::env::current_exe()
            .expect("test binary path")
            .file_name()
            .expect("test binary has a file name")
            .to_owned();
        assert_eq!(
            resolved.file_name().expect("resolved path has a file name"),
            expected_file_name,
            "the bare stem `{stem}` must resolve to the real on-disk file name"
        );
    }

    /// A name that exists nowhere resolves to `None` rather than to a spawn
    /// error swallowed into a wrong answer.
    ///
    /// This is the only assertion here that consults the ambient machine, and
    /// it is safe to: it asserts *absence* of a name no host can plausibly
    /// have, so it cannot pass for an environmental reason the way
    /// `command_exists("sh")` did.
    #[test]
    #[serial_test::parallel(env)]
    fn absent_program_resolves_to_none() {
        assert!(
            locate_program("ah-vm-no-such-helper-binary-4a1f").is_none(),
            "a nonexistent program must not resolve"
        );
        assert!(
            !program_exists("ah-vm-no-such-helper-binary-4a1f"),
            "`program_exists` must agree with `locate_program`"
        );
    }

    /// The predicate and the locator are one rule, not two that can drift.
    #[test]
    #[serial_test::parallel(env)]
    fn program_exists_agrees_with_locate_program() {
        // Deliberately covers both a plausibly-present name and a certainly
        // absent one, and asserts only that the two functions *agree*. Nothing
        // here depends on whether `cargo` is actually installed, so unlike the
        // old `command_exists("sh")` this cannot pass (or fail) for an
        // environmental reason.
        for candidate in ["cargo", "ah-vm-no-such-helper-binary-4a1f"] {
            assert_eq!(
                program_exists(candidate),
                locate_program(candidate).is_some(),
                "`program_exists({candidate})` must be `locate_program(...).is_some()`"
            );
        }
    }
}
