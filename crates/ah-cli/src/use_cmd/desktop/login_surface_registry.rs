// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Request-id-keyed login surface registry (Interactive-Login-Requests M2).
//!
//! This is the writer side of the per-request surface registry that replaces
//! the single global `ah-remote-view-state.json` / `state_path()` from
//! `remote_view_cmd`. Each `LoginRequest` owns its own surface entry, persisted
//! as `login-surface-<request_id>.json` under the registry directory, so
//! concurrent login requests never collide (normative decision 4).
//!
//! Lifetime is tied to the request, not a clock (normative decision 3): a
//! surface entry is created when the request enters `Pending`
//! ([`register_surface`]) and torn down on ANY terminal transition
//! ([`teardown_surface`], invoked for `Completed` / `Expired` / `Withdrawn`).
//! There is no `AH_LOGIN_TIMEOUT_SECS` and no child-exit race here.
//!
//! The registry stores each entry through the same
//! symlink-refusing / atomic-rename discipline the old global writer used, so a
//! local attacker cannot redirect an entry to attacker-controlled JSON. The
//! `ah-rest-server` `novnc_proxy` reads these entries (request-scoped) and
//! enforces the `owner` before forwarding to the surface.

#![allow(dead_code)] // Registry API surfaces are exercised by tests + later milestones.

use ah_domain_types::login_surface::{self, LoginSurfaceEntry};
use anyhow::{Context, Result};
use tempfile::NamedTempFile;

/// Directory holding the per-request surface entries. Delegates to the shared
/// domain-types resolver so the `ah-rest-server` reader agrees on the same
/// directory (the request-id-keyed replacement for the single global
/// `ah-remote-view-state.json` file).
pub(crate) fn registry_dir() -> std::path::PathBuf {
    login_surface::registry_dir()
}

/// The on-disk path for a request's surface entry. Rejects a `request_id` that
/// contains path separators or `.`/`..` so a caller-supplied id can never escape
/// the registry directory (delegates to the shared domain-types resolver).
pub(crate) fn entry_path(request_id: &str) -> Result<std::path::PathBuf> {
    login_surface::entry_path(request_id)
        .with_context(|| format!("invalid login-request id for surface registry: {request_id:?}"))
}

/// Persist a surface entry for a request that has entered `Pending`.
///
/// This is the create-on-Pending seam: the entry becomes the request's owned
/// surface (its wayvnc/noVNC endpoint, its `/novnc/{id}/…` proxy scope, its
/// owner). Writing is atomic (temp file + rename) and refuses to follow a
/// symlink at the target path.
pub(crate) fn register_surface(entry: &LoginSurfaceEntry) -> Result<()> {
    let path = entry_path(&entry.request_id)?;
    let dir = registry_dir();
    ensure_registry_dir(&dir)?;
    let contents =
        serde_json::to_string_pretty(entry).context("failed to serialize login surface entry")?;
    write_entry_file(&path, &contents)
}

/// Load a request's surface entry, or `None` if no surface is registered for it.
/// Refuses to read through a symlink (parity with the writer). Delegates to the
/// shared domain-types reader so the `ah-rest-server` proxy resolves entries the
/// same way.
pub(crate) fn load_surface(request_id: &str) -> Option<LoginSurfaceEntry> {
    login_surface::load_entry(request_id)
}

/// List every currently-registered surface entry. Used by teardown sweeps and
/// diagnostics; each concurrent request has a distinct entry.
pub(crate) fn list_surfaces() -> Vec<LoginSurfaceEntry> {
    let dir = registry_dir();
    let read = match std::fs::read_dir(&dir) {
        Ok(read) => read,
        Err(_) => return Vec::new(),
    };
    let mut entries = Vec::new();
    for item in read.flatten() {
        let name = item.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("login-surface-") || !name.ends_with(".json") {
            continue;
        }
        if let Some(entry) = read_entry_file(&item.path()) {
            entries.push(entry);
        }
    }
    entries
}

/// Tear down a request's surface on a terminal transition (`Completed` /
/// `Expired` / `Withdrawn`). Kills the surface's detached host PIDs and removes
/// the registry entry. Idempotent: a missing entry is a no-op.
///
/// This is the only teardown path — there is no clock-based teardown and no
/// `AH_LOGIN_TIMEOUT_SECS`.
pub(crate) fn teardown_surface(request_id: &str) -> Result<()> {
    let path = entry_path(request_id)?;
    if let Some(entry) = read_entry_file(&path) {
        kill_pids(&entry.pids);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err)
            .with_context(|| format!("failed to remove login surface entry {}", path.display())),
    }
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

fn ensure_registry_dir(dir: &std::path::Path) -> Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(dir) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            anyhow::bail!(
                "login surface registry path must be a real directory: {}",
                dir.display()
            );
        }
        return Ok(());
    }
    std::fs::create_dir_all(dir).with_context(|| {
        format!(
            "failed to create login surface registry dir {}",
            dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn read_entry_file(path: &std::path::Path) -> Option<LoginSurfaceEntry> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return None;
        }
    } else {
        return None;
    }
    let data = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&data).ok()
}

fn write_entry_file(path: &std::path::Path, contents: &str) -> Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            anyhow::bail!(
                "login surface entry path must be a regular file: {}",
                path.display()
            );
        }
    }
    let parent = path.parent().context("login surface entry path must have a parent directory")?;
    let parent_metadata = std::fs::symlink_metadata(parent)
        .with_context(|| format!("failed to inspect registry dir {}", parent.display()))?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        anyhow::bail!("login surface registry parent must be a real directory");
    }

    let mut temp = NamedTempFile::new_in(parent)
        .context("failed to create temp file for login surface entry")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write;
    temp.write_all(contents.as_bytes())?;
    temp.flush()?;
    temp.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("failed to persist login surface entry {}", path.display()))?;
    Ok(())
}

/// Terminate the persisted surface host PIDs (SIGTERM then SIGKILL). Sentinel
/// PIDs (`<= 1`) are skipped so we never signal init or the whole group.
#[cfg(unix)]
fn kill_pids(pids: &[u32]) {
    for &pid in pids.iter().filter(|&&p| p > 1) {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    for &pid in pids.iter().filter(|&&p| p > 1) {
        unsafe {
            if libc::kill(pid as libc::pid_t, 0) == 0 {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
fn kill_pids(_pids: &[u32]) {}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceEngine, LoginSurfaceKind};

    /// Point `AH_LOGIN_SURFACE_REGISTRY_DIR` at a per-test temp dir so parallel
    /// test processes never share the global registry directory.
    struct RegistryDirGuard {
        _temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl RegistryDirGuard {
        fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create surface registry temp dir");
            let previous = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR");
            unsafe {
                std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", temp_dir.path());
            }
            Self {
                _temp_dir: temp_dir,
                previous,
            }
        }
    }

    impl Drop for RegistryDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", value),
                    None => std::env::remove_var("AH_LOGIN_SURFACE_REGISTRY_DIR"),
                }
            }
        }
    }

    fn entry(request_id: &str, provider: &str, owner: Option<&str>) -> LoginSurfaceEntry {
        LoginSurfaceEntry {
            request_id: request_id.to_string(),
            owner: owner.map(str::to_string),
            surface: LoginSurface::remote_view(request_id, provider),
            config: None,
            status: None,
            pids: vec![],
        }
    }

    /// Concurrent LoginRequests each own an isolated surface entry keyed by
    /// request id, with no global collision (normative decision 4).
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn test_surface_registry_keyed_by_request_id() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();

        // Two concurrent requests (different providers), each registered.
        register_surface(&entry("101", "gemini", Some("tenant-a"))).unwrap();
        register_surface(&entry("202", "chatgpt", Some("tenant-b"))).unwrap();

        // Each resolves to its own isolated entry — no overwrite, no collision.
        let a = load_surface("101").expect("request 101 surface present");
        let b = load_surface("202").expect("request 202 surface present");
        assert_eq!(a.request_id, "101");
        assert_eq!(b.request_id, "202");
        assert_eq!(a.surface.kind, LoginSurfaceKind::RemoteView);
        assert_eq!(a.owner.as_deref(), Some("tenant-a"));
        assert_eq!(b.owner.as_deref(), Some("tenant-b"));

        // The request-scoped /novnc proxy path embeds each id distinctly.
        assert!(a.surface.handle.as_deref().unwrap().starts_with("/novnc/101/"));
        assert!(b.surface.handle.as_deref().unwrap().starts_with("/novnc/202/"));

        // Both are present simultaneously — the registry holds many at once,
        // unlike the old single global state file.
        let all: std::collections::BTreeSet<_> =
            list_surfaces().into_iter().map(|e| e.request_id).collect();
        assert!(all.contains("101"));
        assert!(all.contains("202"));

        // Tearing one down leaves the other untouched.
        teardown_surface("101").unwrap();
        assert!(load_surface("101").is_none());
        assert!(load_surface("202").is_some());
    }

    /// Every registered LoginSurface, regardless of provider class, is hosted in
    /// a real system Chromium and never in Electron (normative engine decision).
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn test_login_surface_engine_is_real_chromium_for_all_providers() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();

        for (id, provider) in [
            ("1", "chatgpt"),
            ("2", "gemini"),
            ("3", "claude"),
            ("4", "grok"),
            ("5", "some-future-provider"),
        ] {
            let mut e = entry(id, provider, None);
            // Also cover the LocalDesktop kind for one provider.
            if provider == "claude" {
                e.surface = LoginSurface::local_desktop(provider);
            }
            register_surface(&e).unwrap();

            let loaded = load_surface(id).expect("surface present");
            assert_eq!(
                loaded.surface.engine,
                LoginSurfaceEngine::SystemChromium,
                "provider {provider} must use real system Chromium, never Electron"
            );
            assert!(loaded.surface.engine.is_real_chromium());
        }
    }

    /// The owned surface is alive while Pending and torn down exactly on a
    /// terminal transition, with no timeout-driven teardown (normative
    /// decision 3).
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn test_surface_torn_down_on_terminal_transition() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();

        // Created when the request enters Pending — alive.
        register_surface(&entry("777", "gemini", None)).unwrap();
        assert!(
            load_surface("777").is_some(),
            "surface must be alive while the request is Pending"
        );

        // No clock elapses here; the surface stays alive until an explicit
        // terminal transition tears it down.
        for terminal in ["completed", "expired", "withdrawn"] {
            register_surface(&entry("777", "gemini", None)).unwrap();
            assert!(load_surface("777").is_some());
            // Simulate the terminal transition invoking teardown.
            teardown_surface("777").unwrap();
            assert!(
                load_surface("777").is_none(),
                "surface must be torn down on {terminal}"
            );
        }
    }

    /// A surface stays alive past any former `AH_LOGIN_TIMEOUT_SECS` bound as
    /// long as the request remains Pending — there is no clock-based teardown.
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn e2e_login_surface_outlives_arbitrary_timeout() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();

        // Even with a (removed) timeout env var set to a tiny value, the surface
        // is governed only by the request lifetime — it does not read the env.
        unsafe {
            std::env::set_var("AH_LOGIN_TIMEOUT_SECS", "1");
        }
        register_surface(&entry("555", "chatgpt", None)).unwrap();

        // Sleep past the former 1s bound; the surface must still be alive because
        // the request has not transitioned.
        std::thread::sleep(std::time::Duration::from_millis(1200));
        assert!(
            load_surface("555").is_some(),
            "surface must outlive any former AH_LOGIN_TIMEOUT_SECS while Pending"
        );

        // Only a terminal transition removes it.
        teardown_surface("555").unwrap();
        assert!(load_surface("555").is_none());
        unsafe {
            std::env::remove_var("AH_LOGIN_TIMEOUT_SECS");
        }
    }

    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn entry_path_rejects_path_traversal_ids() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        for bad in ["../escape", "a/b", "..", ".", ""] {
            assert!(
                entry_path(bad).is_err(),
                "id {bad:?} must be rejected as a registry key"
            );
        }
        assert!(entry_path("valid-123").is_ok());
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn register_surface_refuses_symlinked_entry_path() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        let dir = registry_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let outside = dir.join("outside.json");
        std::fs::write(&outside, "sentinel").unwrap();
        let target = entry_path("sym").unwrap();
        std::os::unix::fs::symlink(&outside, &target).unwrap();

        let err = register_surface(&entry("sym", "gemini", None)).expect_err("must reject symlink");
        assert!(
            err.to_string().contains("regular file"),
            "unexpected: {err}"
        );
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "sentinel");
    }
}
