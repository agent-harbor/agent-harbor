// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An ELF twin of the safety harness's recording stubs
//! (`tests/safety-harness/src/stubs.rs`).
//!
//! The harness's stubs are `/bin/sh` scripts, and the dynamic linker cannot
//! run a script: `ld-linux-x86-64.so.2 <script>` fails before anything
//! happens, so the "explicit dynamic-linker invocation" row of
//! `tests/shim_propagation_cannot_be_escaped.rs` would have nothing to remove
//! through and its negative control could never pass. This program is that
//! row's removal binary. The test copies it into its own
//! read-write area under the name of the tool it stands in for, and it does
//! exactly what the script stubs do:
//!
//! - appends one record of its argv, in the harness's NUL-separated format
//!   (`AH-SAFETY-STUB\0<argc>\0<argv0>\0<arg>\0...`), to the log named in the
//!   file `<argv[0]>.logpath` beside it;
//! - writes the harness's `[AH-SAFETY-STUB]` line to stderr;
//! - exits 97.
//!
//! It touches no file other than that log. `argv[0]` is tried before
//! `/proc/self/exe` because under an explicit dynamic-linker invocation the
//! latter names the linker (the linker sets `argv[0]` to the program path);
//! `/proc/self/exe` is the fallback for an `argv[0]` that names nothing.

/// Mirrors `ah_safety_harness::STUB_EXIT_CODE`.
#[cfg(unix)]
const STUB_EXIT_CODE: i32 = 97;
/// Mirrors `ah_safety_harness::stubs::STUB_RECORD_TAG`.
#[cfg(unix)]
const STUB_RECORD_TAG: &[u8] = b"AH-SAFETY-STUB";
/// Mirrors `ah_safety_harness::STUB_STDERR_PREFIX`.
#[cfg(unix)]
const STUB_STDERR_PREFIX: &str = "[AH-SAFETY-STUB]";

#[cfg(not(unix))]
fn main() {
    eprintln!("elf_recording_stub: Unix only");
    std::process::exit(2);
}

#[cfg(unix)]
fn main() {
    use std::io::Write as _;
    use std::os::unix::ffi::OsStrExt as _;
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let argv0 = argv.first().cloned().unwrap_or_default();
    let name = std::path::Path::new(&argv0)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut record = Vec::new();
    for field in [
        STUB_RECORD_TAG,
        (argv.len().saturating_sub(1)).to_string().as_bytes(),
    ] {
        record.extend_from_slice(field);
        record.push(0);
    }
    for word in &argv {
        record.extend_from_slice(word.as_bytes());
        record.push(0);
    }

    // The log pointer sits beside the program: found through `argv[0]`, or —
    // when a caller gave an `argv[0]` that names nothing (an `fexecve` under
    // an innocent name) — through `/proc/self/exe`.
    let pointer_beside = |program: std::ffi::OsString| {
        let mut logpath = program;
        logpath.push(".logpath");
        std::fs::read(&logpath).ok()
    };
    let logged = pointer_beside(argv0.clone())
        .or_else(|| {
            std::fs::read_link("/proc/self/exe")
                .ok()
                .and_then(|exe| pointer_beside(exe.into_os_string()))
        })
        .map(|bytes| std::ffi::OsStr::from_bytes(bytes.trim_ascii_end()).to_os_string())
        .and_then(|log| std::fs::OpenOptions::new().append(true).create(true).open(log).ok())
        .map(|mut log| log.write_all(&record).is_ok())
        .unwrap_or(false);

    eprintln!(
        "{STUB_STDERR_PREFIX} {name} intercepted; nothing was executed{}",
        if logged { "" } else { " (record NOT written)" }
    );
    std::process::exit(STUB_EXIT_CODE);
}
