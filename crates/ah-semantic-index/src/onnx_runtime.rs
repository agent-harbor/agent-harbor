// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Run-time loading of ONNX Runtime on Windows.
//!
//! On Windows, `ort` is built with `load-dynamic`: ONNX Runtime is not linked
//! into `ah.exe` but loaded from Microsoft's `onnxruntime.dll`, which the
//! Windows package ships beside `ah.exe`. Linking pyke's prebuilt static ONNX
//! Runtime made `ah.exe` die with STATUS_ILLEGAL_INSTRUCTION before `main` on
//! CPUs without BMI2 (see the resolved issue, in git history:
//! `issues/2026-10-11-windows-ah-exe-dies-with-illegal-instruction-on-cpus-without-bmi2.org`).
//!
//! `ort` must never be handed a library it cannot load. Its lazy loading
//! panics ("Failed to load ONNX Runtime dylib"), and [`ort::init_from`] --
//! the explicit, fallible-looking entry point -- does not return at all on a
//! failed load: measured on the Windows release runner (diagnostic runs
//! 38426908934 and 38473838131), it hung for a missing file and for a file
//! that is not a DLL, while `libloading` returned an error in 0.2 s. (The
//! likely cause: building its error re-enters the load from inside the
//! `std::sync::Once` that guards it.) So [`ensure_loaded`] first checks the
//! library itself with `libloading` -- that it loads, exports
//! `OrtGetApiBase`, is new enough, and serves the API version `ort` asks
//! for -- and only then calls `ort::init_from`, which then succeeds.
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

/// Check an ONNX Runtime version string (`"1.24.2"`) against the API version
/// `ort` is built for: ONNX Runtime 1.N serves API version N, and `ort`
/// refuses a library whose minor version is below the one it asks for.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn check_version(version: &str, required_minor: u32) -> Result<(), String> {
    let mut parts = version.trim().split('.');
    let major = parts.next().and_then(|p| p.parse::<u32>().ok());
    let minor = parts.next().and_then(|p| p.parse::<u32>().ok());
    match (major, minor) {
        (Some(1), Some(minor)) if minor >= required_minor => Ok(()),
        (Some(1), Some(_)) => Err(format!(
            "it is ONNX Runtime {version}, older than the 1.{required_minor} this build needs"
        )),
        _ => Err(format!("it reports an unrecognised version {version:?}")),
    }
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
    // ort::init_from hangs on any library it cannot load (see the module
    // docs), so it only ever sees one this check has accepted.
    check_library(path).map_err(|cause| load_error_message(path, &cause))?;
    let builder = ort::init_from(path).map_err(|e| load_error_message(path, &e.to_string()))?;
    // `commit` reports whether these became the global environment's options;
    // false only means another caller configured it first, which is fine.
    let _ = builder.with_name("agent-harbor").commit();
    Ok(())
}

/// Everything `ort` needs from the library, checked without `ort`: it loads,
/// exports `OrtGetApiBase`, is new enough, and serves API version
/// `ort::MINOR_VERSION` (the call `ort` makes when it sets up). The handle is
/// dropped afterwards; `ort` loads the same file again.
#[cfg(windows)]
fn check_library(path: &Path) -> Result<(), String> {
    use ort::sys::OrtApiBase;
    use std::ffi::CStr;

    if !path.is_file() {
        return Err("the file does not exist".to_string());
    }
    // SAFETY: loading a DLL runs its initialisers; this is the library the
    // package ships, and the same one ort would load.
    let library = unsafe { libloading::Library::new(path) }.map_err(|e| e.to_string())?;
    // SAFETY: the symbol's type is the one ONNX Runtime's C API declares
    // (ort-sys's `OrtGetApiBase`).
    let get_api_base = unsafe {
        library.get::<unsafe extern "system" fn() -> *const OrtApiBase>(b"OrtGetApiBase")
    }
    .map_err(|_| "it does not export OrtGetApiBase, so it is not ONNX Runtime".to_string())?;
    // SAFETY: OrtGetApiBase takes no arguments and returns a pointer to a
    // static table, or null.
    let base = unsafe { get_api_base() };
    if base.is_null() {
        return Err("OrtGetApiBase returned null".to_string());
    }
    // SAFETY: `base` is non-null and points at ONNX Runtime's static
    // OrtApiBase; GetVersionString returns a static, NUL-terminated string.
    let version = unsafe { CStr::from_ptr(((*base).GetVersionString)()) }
        .to_string_lossy()
        .into_owned();
    check_version(&version, ort::MINOR_VERSION)?;
    // SAFETY: as above; GetApi returns a static table or null.
    if unsafe { ((*base).GetApi)(ort::MINOR_VERSION) }.is_null() {
        return Err(format!(
            "ONNX Runtime {version} does not serve API version {}",
            ort::MINOR_VERSION
        ));
    }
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

    #[test]
    fn a_version_at_or_above_the_api_level_is_accepted() {
        assert_eq!(check_version("1.24.2", 24), Ok(()));
        assert_eq!(check_version("1.25.0", 24), Ok(()));
    }

    #[test]
    fn an_older_version_is_refused_with_both_numbers() {
        let error = check_version("1.22.1", 24).expect_err("too old");
        assert!(
            error.contains("1.22.1") && error.contains("1.24"),
            "{error}"
        );
    }

    #[test]
    fn an_unrecognised_version_is_refused() {
        assert!(check_version("2.0.0", 24).is_err());
        assert!(check_version("garbage", 24).is_err());
    }

    /// The real Windows path: a missing DLL is an error that names the file,
    /// returned promptly -- not ort's panic, and not ort::init_from's hang.
    #[cfg(windows)]
    #[test]
    fn a_missing_dll_is_an_error_not_a_panic_or_a_hang() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("onnxruntime.dll");
        let error = load_from(&path).expect_err("no DLL there");
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("does not exist"), "{error}");
    }

    /// A file that is not a DLL is refused by the libloading check; handing
    /// it to ort::init_from hung on the Windows release runner.
    #[cfg(windows)]
    #[test]
    fn a_file_that_is_not_a_dll_is_an_error_not_a_hang() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("onnxruntime.dll");
        std::fs::write(&path, b"this is not a DLL").expect("write");
        let error = load_from(&path).expect_err("not a DLL");
        assert!(error.contains(&path.display().to_string()), "{error}");
    }

    /// With a real ONNX Runtime (AH_TEST_ONNXRUNTIME_DLL, set where one is
    /// provisioned), the check accepts it and ort then loads it.
    #[cfg(windows)]
    #[test]
    fn a_real_onnx_runtime_is_accepted() {
        let Some(path) = std::env::var_os("AH_TEST_ONNXRUNTIME_DLL") else {
            tracing::warn!("skipped: AH_TEST_ONNXRUNTIME_DLL is not set");
            return;
        };
        let path = PathBuf::from(path);
        check_library(&path).expect("Microsoft's onnxruntime.dll passes the check");
        load_from(&path).expect("and ort loads it");
    }
}
