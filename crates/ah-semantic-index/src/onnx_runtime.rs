// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run-time loading of ONNX Runtime on Windows.
//!
//! On Windows, `ort` is built with `load-dynamic`: ONNX Runtime is not linked
//! into `ah.exe` but loaded from Microsoft's `onnxruntime.dll`, which the
//! Windows package ships beside `ah.exe`. Linking pyke's prebuilt static ONNX
//! Runtime made `ah.exe` die with STATUS_ILLEGAL_INSTRUCTION before `main` on
//! CPUs without BMI2 (see
//! `issues/2026-10-11-windows-ah-exe-dies-with-illegal-instruction-on-cpus-without-bmi2.org`).
//!
//! `ort`'s own lazy loading panics ("Failed to load ONNX Runtime dylib") when
//! the DLL is missing or too old. [`ensure_loaded`] loads it explicitly through
//! [`ort::init_from`] before fastembed first touches ONNX Runtime, so that
//! case becomes an ordinary error naming the path it tried.
//!
//! `ort` resolves a relative path against the executable's directory and
//! honours `ORT_DYLIB_PATH`; [`dll_path`] makes the same choice explicitly so
//! the error message can name the file. See
//! <https://ort.pyke.io/setup/linking#dynamic-linking>.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The DLL `ort` loads on Windows when `ORT_DYLIB_PATH` is unset.
pub(crate) const DLL_NAME: &str = "onnxruntime.dll";

/// The environment variable `ort` reads for an explicit library path.
pub(crate) const DLL_PATH_ENV: &str = "ORT_DYLIB_PATH";

/// The ONNX Runtime library to load: `ORT_DYLIB_PATH` when it is set and not
/// empty, otherwise `onnxruntime.dll` in the executable's directory.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn dll_path(env_override: Option<OsString>, exe_dir: &Path) -> PathBuf {
    match env_override {
        Some(path) if !path.is_empty() => PathBuf::from(path),
        _ => exe_dir.join(DLL_NAME),
    }
}

/// The message for a library that could not be loaded.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn load_error_message(path: &Path, cause: &str) -> String {
    format!(
        "ONNX Runtime could not be loaded from {}: {cause}. Agent Harbor ships \
         {DLL_NAME} beside ah.exe for semantic search; reinstall Agent Harbor, \
         or set {DLL_PATH_ENV} to an {DLL_NAME} of ONNX Runtime 1.24 or later",
        path.display()
    )
}

/// Load ONNX Runtime once per process. Later calls return the first result.
#[cfg(windows)]
pub(crate) fn ensure_loaded() -> crate::Result<()> {
    use std::sync::OnceLock;

    static LOADED: OnceLock<Result<(), String>> = OnceLock::new();
    LOADED
        .get_or_init(|| {
            let exe_dir = std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(Path::to_path_buf))
                .unwrap_or_default();
            let path = dll_path(std::env::var_os(DLL_PATH_ENV), &exe_dir);
            load_from(&path)
        })
        .clone()
        .map_err(crate::SemanticIndexError::Other)
}

/// Load ONNX Runtime from `path` and make it the process's ONNX Runtime.
#[cfg(windows)]
fn load_from(path: &Path) -> Result<(), String> {
    let builder = ort::init_from(path).map_err(|e| load_error_message(path, &e.to_string()))?;
    // `commit` reports whether these became the global environment's options;
    // false only means another caller configured it first, which is fine.
    let _ = builder.with_name("agent-harbor").commit();
    Ok(())
}

/// No-op off Windows, where ONNX Runtime is linked into the binary.
#[cfg(not(windows))]
pub(crate) fn ensure_loaded() -> crate::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_the_dll_beside_the_executable() {
        let exe_dir = Path::new("C:/Program Files/Agent Harbor/resources/cli");
        assert_eq!(dll_path(None, exe_dir), exe_dir.join("onnxruntime.dll"));
    }

    #[test]
    fn an_empty_override_is_ignored() {
        let exe_dir = Path::new("/opt/ah");
        assert_eq!(
            dll_path(Some(OsString::new()), exe_dir),
            exe_dir.join("onnxruntime.dll")
        );
    }

    #[test]
    fn a_set_override_wins() {
        assert_eq!(
            dll_path(
                Some(OsString::from("D:/ort/onnxruntime.dll")),
                Path::new("/opt/ah")
            ),
            PathBuf::from("D:/ort/onnxruntime.dll")
        );
    }

    #[test]
    fn the_load_error_names_the_path_and_the_remedy() {
        let message = load_error_message(Path::new("C:/ah/onnxruntime.dll"), "not found");
        assert!(message.contains("C:/ah/onnxruntime.dll"), "{message}");
        assert!(message.contains("not found"), "{message}");
        assert!(message.contains("ORT_DYLIB_PATH"), "{message}");
    }

    /// The real Windows path: a missing DLL is an error that names the file,
    /// not ort's "Failed to load ONNX Runtime dylib" panic.
    #[cfg(windows)]
    #[test]
    fn a_missing_dll_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("onnxruntime.dll");
        let error = load_from(&path).expect_err("no DLL there");
        assert!(error.contains(&path.display().to_string()), "{error}");
    }
}
