// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hand a bash script to MSYS2 bash as a **file**, never as `bash -c <script>`.
//!
//! # Why
//!
//! A program that is not itself an MSYS2 (Cygwin) program — `ah.exe`, the test
//! harness, Python — starts MSYS2 bash with a Windows command line, and the
//! MSYS2 runtime rebuilds `argv` from it before `main`. Every argument that
//! contains a quote or a wildcard character (`?*["'(){}`) or starts with `~`
//! goes through the runtime's command-line *globbing* (`globify` in
//! `winsup/cygwin/dcrt0.cc`, which calls `glob()` with `GLOB_NOCHECK`), and
//! `glob()` copies the pattern into a fixed `patbuf[MAXPATHLEN]` of 8192
//! characters (`winsup/cygwin/glob.cc`), stopping when fewer than
//! `MB_CUR_MAX` slots remain. An argument the native caller quoted because it
//! contains a space is such an argument, so a `bash -c` script longer than
//! that buffer reaches bash **silently cut at 8186 characters**, and bash
//! then fails to parse it (`unexpected EOF while looking for matching '''`)
//! or, worse, runs a prefix of it.
//!
//! Measured with Git for Windows 2.55's `usr\bin\bash.exe` (MSYS2 runtime 3.6.10),
//! started from Python's `subprocess` (2026-10-09): `${#1}` of an argument
//! with a space or a `*` is 8186 for any length above that; an argument with
//! neither arrives whole at 20 000 characters; with `MSYS=noglob` (which skips
//! `globify`) the quoted one arrives whole too; the whole command line is not
//! the limit (a short script with a 20 000-character plain `$1` is fine).
//! The e2e suites build their probe scripts from temp-directory paths, so a
//! script that fits with the suite's temp root on `D:` did not with the
//! longer `C:\Users\…\AppData\Local\Temp\…` root
//! (agent-harbor-pm `issues/2026-10-09-the-attributes-e2e-script-does-not-parse-with-the-temp-root-on-c.md`).
//!
//! A script file has no such limit — bash reads it itself — and its path is a
//! short argument with nothing to glob. Setting `MSYS=noglob` would also
//! work, but it changes the environment of the program under test, which
//! the sandbox suites exist to observe.
//!
//! References:
//! - `globify`: <https://github.com/msys2/msys2-runtime/blob/msys2-3.6.4/winsup/cygwin/dcrt0.cc>
//! - `glob()` and `MAXPATHLEN`: <https://github.com/msys2/msys2-runtime/blob/msys2-3.6.4/winsup/cygwin/glob.cc>
//! - the `glob` / `noglob` runtime option: <https://cygwin.com/cygwin-ug-net/using-cygwinenv.html>

#![allow(dead_code)] // Each test binary uses the subset it needs.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A bash script written to a file of its own temporary directory, which
/// lives as long as this value: keep it alive until the command that runs it
/// has finished.
pub struct BashScript {
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl BashScript {
    /// Write `script` to a fresh `script.sh` in a new temporary directory.
    /// The directory is the test's temp root (`TMP`), outside any workspace a
    /// test makes, so the file is not one of the objects a test observes.
    ///
    /// Panics when the file cannot be written: a test cannot run without it.
    pub fn new(script: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("bash-script-")
            .tempdir()
            .expect("create a temporary directory for a bash script");
        let path = dir.path().join("script.sh");
        std::fs::write(&path, script)
            .unwrap_or_else(|err| panic!("write bash script {}: {err}", path.display()));
        Self { _dir: dir, path }
    }

    /// The script file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The argument that makes bash run the script: the file, spelled with
    /// forward slashes, which MSYS2 bash opens as written. It holds no quote
    /// or wildcard character unless the temp root does, and is far shorter
    /// than the glob buffer either way.
    pub fn file_arg(&self) -> OsString {
        OsString::from(self.path.to_string_lossy().replace('\\', "/"))
    }

    /// The command that runs the script: `bash <file>`.
    pub fn argv(&self, bash: &str) -> [OsString; 2] {
        [OsString::from(bash), self.file_arg()]
    }
}
