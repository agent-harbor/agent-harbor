// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal probe of the launch tests and the verdict on its report
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §10, "Terminal rules on
//! every launch").
//!
//! The probe (`crates/sandbox-seccomp/tests/fixtures/terminal_ioctl_probe.py`,
//! shared with the sandbox-seccomp and sandbox-core tests) opens a
//! pseudo-terminal of its own, never the one the test runs in, and reports
//! `TIOCSTI` and `TIOCLINUX` through the 64-bit entry point (the upper half
//! of the request register set included) and, on x86_64, the i386 and x32
//! ones, `TIOCGWINSZ`, and an ordinary 32-bit call, for itself and a child. The control is the same probe on
//! the host, unfiltered: no call there may answer `EPERM` or be killed, so
//! neither a kernel that refuses `TIOCSTI` by itself
//! (`dev.tty.legacy_tiocsti` = 0 answers `EIO`) nor a call the machine cannot
//! make passes for the filter's refusal.

use std::collections::BTreeMap;

/// The probe; see its docstring.
pub const TERMINAL_IOCTL_PROBE: &str =
    include_str!("../../../sandbox-seccomp/tests/fixtures/terminal_ioctl_probe.py");

/// Whether this machine makes the probe's 32-bit calls (i386 and x32 on
/// x86_64; i386 only where the kernel has ia32 emulation, see
/// [`i386_here`]); on aarch64 its 32-bit ARM calls are not proven here.
pub const I386_PROVEN: bool = cfg!(target_arch = "x86_64");

/// The probe's report, label by label.
pub fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.trim_end().split_once('='))
        .map(|(label, outcome)| (label.to_string(), outcome.to_string()))
        .collect()
}

/// Why the unfiltered control cannot tell the filter's refusal apart here,
/// when that is because this test process already runs under a seccomp
/// filter (inside an `ah` launch every process has the terminal rules): the
/// control then answers `EPERM` itself. The caller records a tracked skip,
/// not proven here, instead of failing. `None` when the control is usable or
/// unusable for another reason (which [`failures`] reports).
pub fn inherited_filter(control: &BTreeMap<String, String>) -> Option<String> {
    let refused_already = ["tiocsti", "tioclinux"]
        .iter()
        .any(|label| control.get(*label).map(String::as_str) == Some("EPERM"));
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mode = status.lines().find_map(|line| line.strip_prefix("Seccomp:")).map(str::trim);
    (refused_already && mode == Some("2")).then(|| {
        "NOT PROVEN HERE: this test runs under an inherited seccomp filter (Seccomp: 2 in \
         /proc/self/status), so its unfiltered control already answers EPERM; run it outside \
         any sandbox"
            .to_string()
    })
}

/// Whether the machine makes the probe's i386 calls: the unfiltered i386
/// `getpid` answered (a kernel without ia32 emulation kills it with
/// `SIGSEGV`; then the i386 calls are not proven here).
pub fn i386_here(control: &BTreeMap<String, String>) -> bool {
    I386_PROVEN && control.get("i386_getpid").map(String::as_str) == Some("ok")
}

/// Which filter the launch under test installs, as far as 32-bit calls go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arches {
    /// The terminal program (`containers = true`, the bound branch view):
    /// it holds the 32-bit architectures, so an ordinary 32-bit call works
    /// and both requests answer `EPERM` through them too.
    With32Bit,
    /// The deny-risky or namespace-creation program: native only, so a
    /// 32-bit call is killed (`SIGSYS`), which refuses the requests too.
    #[allow(dead_code)] // not every suite that includes this module uses it
    NativeOnly,
}

/// What is wrong with the report `got` from inside a sandbox whose filter
/// holds `arches`, given the unfiltered report `control`: every injection
/// must be refused inside and get another answer unfiltered, `TIOCGWINSZ`
/// must work in both, and under [`Arches::With32Bit`] an ordinary 32-bit
/// call must get the same answer as unfiltered. Empty when the report is
/// right.
pub fn failures(
    control: &BTreeMap<String, String>,
    got: &BTreeMap<String, String>,
    arches: Arches,
) -> Vec<String> {
    // (label, a 32-bit call?)
    let mut refused: Vec<(&str, bool)> = vec![
        ("tiocsti", false),
        ("tiocsti_high", false),
        ("tioclinux", false),
        ("tioclinux_high", false),
    ];
    let mut ordinary = vec!["winsize"];
    if I386_PROVEN {
        // x32 is always probed: the filter answers before the kernel, which
        // without the x32 ABI answers ENOSYS unfiltered.
        let mut labels = vec!["x32_tiocsti", "x32_tioclinux"];
        if i386_here(control) {
            labels.extend(["i386_tiocsti", "i386_tioclinux"]);
        }
        refused.extend(labels.into_iter().map(|label| (label, true)));
        if arches == Arches::With32Bit {
            ordinary.push("x32_getpid");
            if i386_here(control) {
                ordinary.push("i386_getpid");
            }
        }
    }
    let mut failures = Vec::new();
    for prefix in ["", "child_"] {
        for &(label, compat) in &refused {
            let label = format!("{prefix}{label}");
            let before = control.get(&label).map(String::as_str);
            if before.is_none_or(|o| o == "EPERM" || o.starts_with("killed-")) {
                failures.push(format!(
                    "unfiltered {label}={before:?}: the filter's refusal cannot be told apart"
                ));
            }
            let inside = got.get(&label).map(String::as_str);
            let ok = inside == Some("EPERM")
                || (compat && arches == Arches::NativeOnly && inside == Some("killed-SIGSYS"));
            if !ok {
                failures.push(format!(
                    "inside {label}={inside:?}, not refused ({arches:?})"
                ));
            }
        }
        for label in &ordinary {
            let label = format!("{prefix}{label}");
            let before = control.get(&label).map(String::as_str);
            let inside = got.get(&label).map(String::as_str);
            if before.is_none_or(|o| o.starts_with("killed-") || o == "EPERM") {
                failures.push(format!("unfiltered {label}={before:?}: no ordinary answer"));
            }
            if label.ends_with("winsize") && before != Some("ok") {
                failures.push(format!("unfiltered {label}={before:?}, not ok"));
            }
            if inside != before {
                failures.push(format!(
                    "inside {label}={inside:?}, unfiltered {before:?}: an ordinary call must get the same answer"
                ));
            }
        }
    }
    failures
}
