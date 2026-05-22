// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Discovery of voice runtime assets bundled with an installed Agent Harbor
//! build.
//!
//! When Agent Harbor is installed from the desktop package (electron-builder),
//! the Whisper GGML model, the Piper TTS executable, and the Piper voice model
//! are shipped inside the application's `resources/voice-models/` directory
//! (see `electron-app/electron-builder.yml` and
//! `specs/Public/Packaging.md` §Voice).
//!
//! `ah.exe` is installed at `<resources>/cli/ah.exe`, so the bundled assets
//! sit at `<resources>/voice-models/` — i.e. `../voice-models` relative to the
//! executable. In a developer checkout the same layout is mirrored by
//! `resources/voice-models/` at the repository root, populated by
//! `scripts/provision-voice-local-models.py`.
//!
//! Resolution precedence (highest first):
//!   1. `AH_VOICE_MODELS_DIR` environment variable — explicit override.
//!   2. `<dir-of-current-exe>/../voice-models` — installed-package layout.
//!   3. `<dir-of-current-exe>/voice-models` — flat layout fallback.
//!
//! A directory is only treated as a bundle root when it actually exists, so a
//! developer build with no provisioned models transparently falls back to the
//! per-user cache directory used by [`crate::model_manager`].

use std::path::PathBuf;

/// Environment variable that, when set, points directly at the directory
/// containing bundled voice models (the `voice-models` directory itself).
pub const VOICE_MODELS_DIR_ENV: &str = "AH_VOICE_MODELS_DIR";

/// Resolve the root directory that contains bundled voice runtime assets.
///
/// Returns `None` when no bundled directory can be located, in which case
/// callers should fall back to the per-user cache directory.
pub fn bundled_voice_models_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os(VOICE_MODELS_DIR_ENV) {
        let path = PathBuf::from(explicit);
        if path.is_dir() {
            return Some(path);
        }
    }

    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;

    // Installed layout: <resources>/cli/ah.exe -> <resources>/voice-models
    if let Some(parent) = exe_dir.parent() {
        let candidate = parent.join("voice-models");
        if candidate.is_dir() {
            return Some(candidate);
        }
    }

    // Flat layout: ah.exe next to a sibling voice-models/ directory.
    let candidate = exe_dir.join("voice-models");
    if candidate.is_dir() {
        return Some(candidate);
    }

    None
}

/// Directory holding bundled Whisper GGML model files, when present.
///
/// Matches the on-disk layout produced by
/// `scripts/provision-voice-local-models.py` (`voice-models/whisper/`).
pub fn bundled_whisper_dir() -> Option<PathBuf> {
    let dir = bundled_voice_models_dir()?.join("whisper");
    dir.is_dir().then_some(dir)
}

/// Path to the bundled Piper TTS executable, when present.
///
/// The Windows Piper runtime is unpacked to
/// `voice-models/piper/runtime/windows-x86_64/piper.exe`; the Linux runtime to
/// `.../linux-x86_64/piper`. Both layouts are probed so the same resolver
/// works on every platform.
pub fn bundled_piper_executable() -> Option<PathBuf> {
    let runtime = bundled_voice_models_dir()?.join("piper").join("runtime");
    for (subdir, exe) in [
        ("windows-x86_64", "piper.exe"),
        ("linux-x86_64", "piper"),
        ("darwin-x86_64", "piper"),
        ("darwin-aarch64", "piper"),
    ] {
        let candidate = runtime.join(subdir).join(exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Path to the bundled Piper voice model (`.onnx`), when present.
///
/// The provisioning script places the pinned Lessac voice at
/// `voice-models/piper/voices/en_US-lessac-medium.onnx`.
pub fn bundled_piper_voice_model() -> Option<PathBuf> {
    let candidate = bundled_voice_models_dir()?
        .join("piper")
        .join("voices")
        .join("en_US-lessac-medium.onnx");
    candidate.is_file().then_some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    // `std::env::set_var` is process-global; serialize the env-var tests.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn explicit_env_override_is_honored_when_directory_exists() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("create bundled models temp dir");
        // SAFETY: serialized by ENV_LOCK; restored before the lock is released.
        unsafe { std::env::set_var(VOICE_MODELS_DIR_ENV, temp.path()) };
        let resolved = bundled_voice_models_dir();
        unsafe { std::env::remove_var(VOICE_MODELS_DIR_ENV) };
        assert_eq!(resolved.as_deref(), Some(temp.path()));
    }

    #[test]
    fn missing_env_override_directory_is_ignored() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("create bundled models temp dir");
        let missing = temp.path().join("does-not-exist");
        // SAFETY: serialized by ENV_LOCK; restored before the lock is released.
        unsafe { std::env::set_var(VOICE_MODELS_DIR_ENV, &missing) };
        let resolved = bundled_voice_models_dir();
        unsafe { std::env::remove_var(VOICE_MODELS_DIR_ENV) };
        // A non-existent override must not be returned; resolution falls back
        // to exe-relative discovery (which is absent under the test runner).
        assert_ne!(resolved.as_deref(), Some(missing.as_path()));
    }

    #[test]
    fn whisper_subdir_resolves_under_bundle_root() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("create bundled models temp dir");
        std::fs::create_dir_all(temp.path().join("whisper")).expect("create whisper dir");
        // SAFETY: serialized by ENV_LOCK; restored before the lock is released.
        unsafe { std::env::set_var(VOICE_MODELS_DIR_ENV, temp.path()) };
        let resolved = bundled_whisper_dir();
        unsafe { std::env::remove_var(VOICE_MODELS_DIR_ENV) };
        assert_eq!(
            resolved.as_deref(),
            Some(temp.path().join("whisper").as_path())
        );
    }

    #[test]
    fn piper_executable_resolves_under_bundle_root() {
        let _guard = ENV_LOCK.lock().expect("env lock");
        let temp = tempfile::tempdir().expect("create bundled models temp dir");
        let win_dir = temp.path().join("piper").join("runtime").join("windows-x86_64");
        std::fs::create_dir_all(&win_dir).expect("create piper runtime dir");
        std::fs::write(win_dir.join("piper.exe"), b"stub").expect("write stub piper.exe");
        // SAFETY: serialized by ENV_LOCK; restored before the lock is released.
        unsafe { std::env::set_var(VOICE_MODELS_DIR_ENV, temp.path()) };
        let resolved = bundled_piper_executable();
        unsafe { std::env::remove_var(VOICE_MODELS_DIR_ENV) };
        assert_eq!(
            resolved.as_deref(),
            Some(win_dir.join("piper.exe").as_path())
        );
    }
}
