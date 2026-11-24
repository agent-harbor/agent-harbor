// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! User home directory resolution.
//!
//! There are two *different* questions a caller can be asking, and conflating
//! them is a security-relevant bug in both directions. This module is the single
//! place that answers either one.
//!
//! * [`resolve_real_user_home()`] — "where does the human who owns this machine
//!   keep their credentials?" When Agent Harbor runs inside a sandboxed
//!   environment (e.g. Claude Code sets `HOME` to its agent sandbox directory),
//!   `$HOME` no longer points at the real OS user home where agent CLIs store
//!   their OAuth tokens and API keys. This function deliberately looks *past*
//!   the environment, via the OS passwd database on unix.
//!
//! * [`resolve_effective_user_home()`] — "what should this process treat as
//!   `~`?" This is the one to use for anything Agent Harbor **writes**, because
//!   it is the only one an isolated caller (a test, a sandbox, a CI runner) can
//!   redirect. See the module note below for why `dirs::home_dir()` is not an
//!   acceptable substitute on Windows.
//!
//! # Why `dirs::home_dir()` cannot be used for isolation
//!
//! `dirs::home_dir()` is asymmetric across platforms, and the Windows half of
//! that asymmetry is not documented anywhere near the call sites that depend on
//! it. Verified empirically against the workspace-pinned `dirs` 5.0.1 /
//! `dirs-sys` 0.4.1:
//!
//! * **unix** — `dirs_sys::home_dir()` reads `$HOME` first and only falls back
//!   to `getpwuid_r`. An environment override therefore works.
//! * **Windows** — `dirs::home_dir()` is `dirs_sys::known_folder_profile()`,
//!   i.e. `SHGetKnownFolderPath(FOLDERID_Profile)`. That is a registry read
//!   (`ProfileImagePath`); it **ignores `HOME` and `USERPROFILE` completely**.
//!   With both variables pointed at a scratch directory it still returns the
//!   real `C:\Users\<user>`.
//!
//! So a test that isolates itself by setting `HOME` + `USERPROFILE` is isolated
//! on Linux and **silently not isolated on Windows**: the code under test writes
//! into the developer's real profile. That is exactly how a temp test workspace
//! ended up recorded in this machine's real `~/.claude.json` `projects` map, and
//! it is the same class of defect as the 2026-07-17 `~/.codex/config.toml`
//! pollution incident (see `AgentStartArgs::build_agent_config`).
//!
//! Note that the *sibling* `dirs` functions do not share the behavior:
//! `dirs::config_dir()`, `data_dir()`, `data_local_dir()` and `cache_dir()` all
//! resolve through `FOLDERID_RoamingAppData` / `FOLDERID_LocalAppData`, which
//! *do* compose on top of a `USERPROFILE` override — but return `None` when the
//! composed `AppData\{Roaming,Local}` directory does not exist, which sends
//! callers down whatever fallback they wrote (often a hard-coded `/tmp`, which
//! is not a real path on Windows). Do not reason about `dirs::*` as a family.

use std::path::PathBuf;

/// Read `key` from the environment, treating an empty value as unset.
///
/// An empty string is never a usable home directory, and letting one through
/// would turn every `home.join(...)` into a relative path rooted at the process
/// cwd — a silent, hard-to-trace escape from whatever isolation the caller
/// intended.
fn non_empty_env(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Name of the test-only home override honored by **both** resolvers.
///
/// Deliberately prefixed with `_` to signal that it is an internal, unsupported
/// hook — production code must never set it. Tests (and test harnesses that
/// spawn `ah` as a child process) set it to redirect every home-derived path
/// into a per-test temporary directory.
pub const AH_TEST_HOME_ENV: &str = "_AH_TEST_HOME";

/// Resolve the directory this process should treat as `~`.
///
/// This is the resolver to use for anything Agent Harbor **writes** into a
/// home-relative location: the AH state directory, AH-managed agent HOMEs,
/// projected credentials, seeded agent configuration. It is the only home
/// resolver a caller can redirect from the outside, which is what makes an
/// isolated test (or a sandboxed run) actually isolated.
///
/// Precedence:
///
/// 1. [`AH_TEST_HOME_ENV`] — the explicit override, honored on every platform.
/// 2. On Windows only: `HOME`, then `USERPROFILE`.
/// 3. [`dirs::home_dir()`], which on unix already reads `$HOME` first and falls
///    back to the passwd database.
///
/// Net effect: this is what `dirs::home_dir()` would do **if Windows behaved
/// like unix**, plus the explicit test hook. That equivalence is deliberate —
/// it makes the resolver's behavior one rule rather than two.
///
/// The `HOME`-before-`USERPROFILE` order is not arbitrary either: it is the
/// order the *consumer* side already uses when it reconstructs an AH-managed
/// agent home to watch
/// (`ah_agents::session_watchers::recorder_ingest::{explicit_child_home,
/// ah_managed_native_home}`). Producer and consumer deriving the same directory
/// by two different rules is precisely the drift
/// [`crate::agent_paths`] exists to prevent, so if this order is ever revisited
/// both sides must move together.
///
/// Returns `None` only if every source failed, which on a healthy system means
/// the process has no resolvable home at all. Callers must surface that as an
/// error rather than substituting a guess like `/tmp` — a wrong home is worse
/// than a failed launch, because it writes real state to the wrong place, and
/// on Windows `/tmp` is not even a real location.
pub fn resolve_effective_user_home() -> Option<PathBuf> {
    if let Some(test_home) = non_empty_env(AH_TEST_HOME_ENV) {
        return Some(test_home);
    }

    // Only Windows needs the explicit environment layer: `dirs::home_dir()`
    // already consults `$HOME` on unix, and adding a second reading of it here
    // would diverge from `dirs`' empty-value handling for no benefit.
    #[cfg(windows)]
    {
        if let Some(home) = non_empty_env("HOME") {
            return Some(home);
        }
        if let Some(profile) = non_empty_env("USERPROFILE") {
            return Some(profile);
        }
    }

    dirs::home_dir()
}

/// Resolve the home directory third-party agents keep their native session
/// stores under (`~/.claude`, `~/.codex`, `~/.gemini`, ...): the `~` of
/// `ah session import` and `ah session-file audit` discovery, and of their
/// `~`-relative settings such as `[import] exclude`
/// (`specs/Fleet-Session-Archive.md` §3 "Bulk import").
///
/// Precedence:
///
/// 1. [`AH_TEST_HOME_ENV`] — the test hook, on every platform.
/// 2. On Windows only: `USERPROFILE`.
/// 3. [`dirs::home_dir()`]: on unix `$HOME`, then the passwd database; on
///    Windows the profile's known folder (`FOLDERID_Profile`).
///
/// This is not [`resolve_effective_user_home`], which prefers `HOME` on
/// Windows. That is where Agent Harbor writes, and where it points the agents
/// it launches itself. A user's own agents on Windows never look at `HOME`:
/// Node agents (Claude Code, Gemini CLI, Qwen, Copilot) take `os.homedir()`,
/// which is `USERPROFILE`; Go agents (`agy`) take `os.UserHomeDir()`, also
/// `USERPROFILE`; Rust agents (Codex) take the known folder, which is what
/// `USERPROFILE` names unless something redirected it. An MSYS2, Cygwin or
/// Git Bash `HOME` that is not the profile would otherwise send discovery to a
/// directory holding no store, and expand an `[import] exclude` of
/// `~/.claude/projects/...` to a path no discovered session is under, so the
/// exclude would silently stop applying.
///
/// Returns `None` only when every source failed.
pub fn resolve_native_agent_store_home() -> Option<PathBuf> {
    if let Some(test_home) = non_empty_env(AH_TEST_HOME_ENV) {
        return Some(test_home);
    }
    #[cfg(windows)]
    if let Some(profile) = non_empty_env("USERPROFILE") {
        return Some(profile);
    }
    dirs::home_dir()
}

/// Resolve the per-user local application-data directory, honoring isolation.
///
/// [`dirs::data_local_dir`] is the right primary source — unlike
/// [`dirs::home_dir`] it DOES follow a `USERPROFILE` override on Windows — but
/// it returns `None` when the composed `AppData\Local` does not exist beneath
/// the resolved profile. That is exactly the shape of an isolated test home: a
/// fresh temp directory pointed at by `HOME`/`USERPROFILE` has no `AppData`
/// tree. Callers that fell back to a fixed literal therefore placed runtime
/// artifacts — daemon PID files, control sockets — OUTSIDE the isolated home
/// and back into a shared location, which is the same class of leak
/// [`resolve_effective_user_home`] exists to prevent.
///
/// So the fallback derives what `dirs::data_local_dir()` WOULD have returned
/// had the directory existed: `<effective home>/AppData/Local` on Windows, and
/// the XDG default `<effective home>/.local/share` elsewhere. The artifact
/// stays inside whatever home this process was told to use.
///
/// Returns `None` only when there is no resolvable home at all; callers must
/// surface that as an error rather than substituting a guess.
pub fn resolve_effective_local_data_dir() -> Option<PathBuf> {
    if let Some(dir) = dirs::data_local_dir() {
        return Some(dir);
    }

    let home = resolve_effective_user_home()?;
    if cfg!(windows) {
        Some(home.join("AppData").join("Local"))
    } else {
        Some(home.join(".local").join("share"))
    }
}

/// This user's project materializer preparer directory
/// (`<local data>/agent-harbor/project-materializers`): its `cache/` holds what
/// `resolve` fetched and its `state/` the invocation records and the resolution
/// snapshots a pure preview plans from (`specs/Workspace-Repositories.md`
/// § "Project materializer protocol"). Shared by `ah workspace materialize`,
/// `ah execution-profile preview` and a single-user server, so a preview sees
/// what a materialization resolved. `None` when there is no resolvable home.
pub fn project_materializer_dir() -> Option<PathBuf> {
    Some(
        resolve_effective_local_data_dir()?
            .join("agent-harbor")
            .join("project-materializers"),
    )
}

/// Resolve the per-user roaming configuration directory, honoring isolation.
///
/// The [`dirs::config_dir`] counterpart of [`resolve_effective_local_data_dir`],
/// with the same reasoning: it composes on a `USERPROFILE` override but returns
/// `None` when `AppData\Roaming` is absent beneath the resolved profile, which is
/// what a freshly-created isolated home looks like. The fallback therefore
/// derives what `config_dir()` WOULD have returned — `<effective
/// home>/AppData/Roaming` on Windows, the XDG `<effective home>/.config`
/// elsewhere — instead of a fixed literal.
pub fn resolve_effective_config_dir() -> Option<PathBuf> {
    if let Some(dir) = dirs::config_dir() {
        return Some(dir);
    }

    let home = resolve_effective_user_home()?;
    if cfg!(windows) {
        Some(home.join("AppData").join("Roaming"))
    } else {
        Some(home.join(".config"))
    }
}

/// The base directory for Agent Harbor's own configuration state.
///
/// `$AH_HOME` when set, otherwise `<effective config dir>/agent-harbor`. This is
/// the ONE definition of that rule: it was previously open-coded in four places
/// (the credential vault's three loaders plus the Extras store), every copy
/// ending `dirs::config_dir().unwrap_or_else(|| PathBuf::from("/tmp"))`. Four
/// copies of one rule is the drift these resolvers exist to prevent, and `/tmp`
/// is not a real location on Windows.
///
/// This follows the EFFECTIVE home, not the real one. Everything under here is
/// state Agent Harbor itself writes — `accounts.toml`, the credential vault, the
/// Extras store and its publish audit log — so an isolated caller must be able
/// to redirect it. That is the whole point of `$AH_HOME` being the first
/// precedence step, and it is what makes a test's writes land in its own
/// temporary directory instead of the developer's real profile. Reading a *real
/// user's* agent OAuth tokens is the other question entirely; that is
/// [`resolve_real_user_home`].
///
/// An empty `$AH_HOME` is treated as unset rather than as the current directory:
/// see [`non_empty_env`].
pub fn ah_base_config_dir() -> Option<PathBuf> {
    if let Some(ah_home) = non_empty_env("AH_HOME") {
        return Some(ah_home);
    }
    Some(resolve_effective_config_dir()?.join("agent-harbor"))
}

/// Resolve the real user home directory from the OS passwd database.
///
/// On Unix: uses `getpwuid_r(getuid())` to read `pw_dir` from `/etc/passwd`
/// (or NSS). Falls back to [`dirs::home_dir()`] (i.e., `$HOME`) if the lookup
/// fails.
///
/// On Windows: delegates to [`dirs::home_dir()`], which is
/// `SHGetKnownFolderPath(FOLDERID_Profile)` — a registry read that already
/// ignores `HOME`/`USERPROFILE`, and is therefore the correct primitive for
/// *this* function's contract. (It is the wrong primitive for anything that
/// wants to be redirectable; use [`resolve_effective_user_home()`] there.)
///
/// # Why not just use `dirs::home_dir()`?
///
/// On unix `dirs::home_dir()` reads `$HOME`, which may be an agent sandbox path
/// (e.g., `/home/user/.agent-harbor/agents/claude`) instead of the real OS
/// user home (`/home/user`). This is critical for credential copying: Codex
/// stores OAuth tokens at `~/.codex/auth.json`, Claude Code at
/// `~/.claude/credentials.json`, etc. — all under the real home.
///
/// # This is NOT the resolver to write through
///
/// Anything that creates files must go through
/// [`resolve_effective_user_home()`] instead, so an isolated caller can
/// redirect it. This function's whole purpose is to defeat that redirection.
#[cfg(unix)]
pub fn resolve_real_user_home() -> Option<PathBuf> {
    // Test-only override: when `_AH_TEST_HOME` is set, return that path
    // instead of consulting the passwd database. This allows unit tests to
    // redirect home-based lookups (credential files, preferred binaries)
    // into a temporary directory without needing to mock libc calls.
    // See [`AH_TEST_HOME_ENV`].
    if let Some(test_home) = non_empty_env(AH_TEST_HOME_ENV) {
        return Some(test_home);
    }

    resolve_real_user_home_unix().or_else(|| {
        tracing::warn!(
            "Failed to resolve real user home from passwd database, \
             falling back to dirs::home_dir() ($HOME)"
        );
        dirs::home_dir()
    })
}

/// Is `home` the caller's own home rather than a home Agent Harbor owns?
///
/// Agent launchers seed onboarding state, hook settings and credential
/// projections into the HOME they launch an agent with, but only when that
/// HOME is an isolated session home Agent Harbor created. Writing them into
/// the caller's own home overwrites the user's real agent configuration
/// (`~/.claude.json`, `~/.claude/settings.json`, ...) and the hooks it
/// installs outlive the session and fire in every later agent session on the
/// host.
///
/// Comparing `home` against `$HOME` alone is not enough to answer this: a
/// `--home-isolation host` launch resolves its home through
/// [`resolve_real_user_home`] (the passwd entry), which differs from `$HOME`
/// whenever the caller's `$HOME` was redirected — by a test that sets `HOME`
/// to a scratch directory, or by a sandbox wrapper. The redirected `$HOME`
/// then made the user's real home look like a foreign, AH-owned one. So
/// `home` counts as the caller's own when it names any of:
///
/// * `$HOME` (and `USERPROFILE` on Windows) — the home the process was given;
/// * [`resolve_effective_user_home`] — the home the process treats as `~`;
/// * [`resolve_real_user_home`] — the real user home, or the `_AH_TEST_HOME`
///   stand-in a test supplies for it;
/// * the OS account's own home (the passwd entry on unix, the profile folder
///   on Windows), consulted even when `_AH_TEST_HOME` is set, so no test
///   override can make the developer's real home look writable.
///
/// Paths are compared lexically and, when both exist, after
/// canonicalization, so a symlinked or differently spelled home still
/// matches.
pub fn is_callers_own_home(home: &std::path::Path) -> bool {
    let mut candidates: Vec<PathBuf> = Vec::new();
    candidates.extend(non_empty_env("HOME"));
    #[cfg(windows)]
    candidates.extend(non_empty_env("USERPROFILE"));
    candidates.extend(resolve_effective_user_home());
    candidates.extend(resolve_real_user_home());
    candidates.extend(resolve_os_account_home());

    candidates.iter().any(|candidate| same_directory(candidate, home))
}

/// The OS account's own home: the passwd entry on unix, the profile folder
/// elsewhere. Unlike [`resolve_real_user_home`] it ignores `_AH_TEST_HOME` as
/// well as `$HOME`, so it names the developer's real home even inside a test
/// that redirected both — which is what a guard keeping tests out of that
/// home must compare against.
pub fn resolve_os_account_home() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        resolve_real_user_home_unix()
    }
    #[cfg(not(unix))]
    {
        dirs::home_dir()
    }
}

/// `a` and `b` name the same directory: equal as written, or equal once both
/// are canonicalized. A path that cannot be canonicalized (it does not exist)
/// is compared only as written.
fn same_directory(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Unix implementation: call `getuid()` + `getpwuid_r()` and extract `pw_dir`.
#[cfg(unix)]
fn resolve_real_user_home_unix() -> Option<PathBuf> {
    use std::ffi::CStr;

    // Buffer size for getpwuid_r. 4096 is generous for most systems.
    // See sysconf(_SC_GETPW_R_SIZE_MAX) — typical default is 1024.
    let mut buf = vec![0u8; 4096];
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();

    let uid = unsafe { libc::getuid() };

    // SAFETY: We pass properly sized buffers and check the return value.
    // The passwd struct and buffer are valid for the duration of the call.
    // getpwuid_r is thread-safe (unlike getpwuid).
    let ret = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buf.as_mut_ptr() as *mut libc::c_char,
            buf.len(),
            &mut result,
        )
    };

    if ret != 0 || result.is_null() {
        tracing::debug!(
            uid,
            ret,
            "getpwuid_r failed or returned no entry for current uid"
        );
        return None;
    }

    // SAFETY: We've verified result is not null and getpwuid_r succeeded.
    // pw_dir is valid as long as we don't modify buf.
    let pw_dir = unsafe { (*result).pw_dir };
    if pw_dir.is_null() {
        tracing::debug!(uid, "getpwuid_r returned null pw_dir");
        return None;
    }

    // SAFETY: pw_dir is a valid null-terminated C string from the passwd database.
    let home_cstr = unsafe { CStr::from_ptr(pw_dir) };
    let home_path = PathBuf::from(home_cstr.to_string_lossy().into_owned());

    if home_path.as_os_str().is_empty() {
        tracing::debug!(uid, "getpwuid_r returned empty pw_dir");
        return None;
    }

    tracing::debug!(uid, home = %home_path.display(), "resolved real user home from passwd");
    Some(home_path)
}

/// Non-unix implementation.
///
/// On Windows `dirs::home_dir()` is already the "look past the environment"
/// primitive this function's contract calls for — see the type-level docs.
#[cfg(not(unix))]
pub fn resolve_real_user_home() -> Option<PathBuf> {
    // Test-only override (see Unix implementation for rationale).
    if let Some(test_home) = non_empty_env(AH_TEST_HOME_ENV) {
        return Some(test_home);
    }
    dirs::home_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies resolve_real_user_home() returns a valid, existing directory
    /// even when $HOME is overridden to a nonexistent path.
    ///
    /// This simulates the sandboxed environment where Claude Code sets HOME
    /// to an agent sandbox directory.
    #[test]
    #[serial_test::serial(env)]
    fn resolve_real_user_home_ignores_env_home_override() {
        let _env = crate::test_env::EnvRestore::home();
        // Ensure the test-only override is not set so we exercise the
        // real passwd lookup path.
        let original_test_home = std::env::var("_AH_TEST_HOME").ok();
        std::env::remove_var("_AH_TEST_HOME");

        // Save and override $HOME to a bogus path that definitely isn't the
        // real user home directory.
        let original_home = std::env::var("HOME").ok();
        std::env::set_var("HOME", "/tmp/ah-test-fake-sandbox-home");

        let result = resolve_real_user_home();

        // Restore original $HOME and _AH_TEST_HOME
        match original_home {
            Some(val) => std::env::set_var("HOME", val),
            None => std::env::remove_var("HOME"),
        }
        if let Some(val) = original_test_home {
            std::env::set_var("_AH_TEST_HOME", val);
        }

        let home = result.expect("resolve_real_user_home should return Some even with fake $HOME");

        // The resolved home should NOT be our fake sandbox path
        assert_ne!(
            home,
            PathBuf::from("/tmp/ah-test-fake-sandbox-home"),
            "resolve_real_user_home() must not return the overridden $HOME"
        );

        // It should be a real directory that exists on the system
        assert!(
            home.is_dir(),
            "resolved real user home {:?} should be an existing directory",
            home
        );
    }

    /// Verifies that _AH_TEST_HOME overrides the passwd-based lookup,
    /// enabling unit tests to redirect home-based file lookups.
    #[test]
    #[serial_test::serial(env)]
    fn test_home_override_takes_precedence() {
        let _env = crate::test_env::EnvRestore::home();
        let original = std::env::var("_AH_TEST_HOME").ok();

        let tmp = tempfile::TempDir::new().expect("create temp dir");
        std::env::set_var("_AH_TEST_HOME", tmp.path());

        let result = resolve_real_user_home();

        // Restore
        match original {
            Some(val) => std::env::set_var("_AH_TEST_HOME", val),
            None => std::env::remove_var("_AH_TEST_HOME"),
        }

        assert_eq!(
            result,
            Some(tmp.path().to_path_buf()),
            "_AH_TEST_HOME should override passwd-based resolution"
        );
    }

    /// Verifies that resolve_real_user_home() always returns the passwd pw_dir,
    /// which is stable regardless of $HOME overrides.
    #[test]
    #[serial_test::parallel(env)]
    fn resolve_real_user_home_returns_consistent_path() {
        // Call twice — the result should be deterministic (same uid, same passwd entry).
        let first = resolve_real_user_home();
        let second = resolve_real_user_home();

        assert!(first.is_some(), "resolve_real_user_home should return Some");
        assert_eq!(
            first, second,
            "resolve_real_user_home() should return a deterministic result"
        );

        let home = first.unwrap();

        // The resolved path should be an absolute path.
        assert!(
            home.is_absolute(),
            "resolved home {:?} should be an absolute path",
            home
        );

        // It should be a real existing directory on this system.
        assert!(
            home.is_dir(),
            "resolved home {:?} should be an existing directory",
            home
        );
    }

    // ------------------------------------------------------------------
    // `resolve_effective_user_home` — the write-side resolver.
    //
    // Every test below that sets a variable is `#[serial_test::serial(env)]`
    // and restores what it changed (`crate::test_env::EnvRestore`): a plain
    // `cargo test` runs them all in one process.
    // ------------------------------------------------------------------

    /// Point every home-ish variable this repo knows about at `path`.
    ///
    /// Deliberately does NOT set `_AH_TEST_HOME`; tests that want the explicit
    /// override set it themselves, so the two layers stay distinguishable.
    fn point_ambient_home_env_at(path: &std::path::Path) {
        std::env::remove_var(AH_TEST_HOME_ENV);
        std::env::set_var("HOME", path);
        std::env::set_var("USERPROFILE", path);
        // And the XDG directories, or this redirects only half a home. The
        // suite runner exports `XDG_DATA_HOME`, `XDG_STATE_HOME` and
        // `XDG_CACHE_HOME` for the whole run, and every resolver reads them
        // before `$HOME`, so leaving them set points a caller that asked for
        // an isolated home back out at the run's shared directories.
        // Removed rather than set: what these tests want is the DEFAULT
        // resolution, which is `$HOME/.local/share` and friends under the
        // isolated home. `EnvRestore::home` captures all three, so this is
        // put back when the test ends.
        for key in ["XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"] {
            std::env::remove_var(key);
        }
    }

    /// The load-bearing isolation regression.
    ///
    /// A caller that isolates itself must be able to redirect *every* home this
    /// process writes through. `_AH_TEST_HOME` is that redirect, and it must
    /// beat the ambient environment on every platform.
    ///
    /// This test is what the old `dirs::home_dir()` call sites fail, and it
    /// fails them on BOTH platform families — which is the point, since the
    /// original defect was invisible on Linux:
    ///
    /// * On Windows, `dirs::home_dir()` is `SHGetKnownFolderPath(FOLDERID_Profile)`
    ///   and returns the developer's real `C:\Users\<user>` no matter what
    ///   `HOME`/`USERPROFILE` say — a temp test workspace got recorded in this
    ///   machine's real `~/.claude.json` exactly that way.
    /// * On unix, `dirs::home_dir()` reads `$HOME`, so it returns the *decoy*
    ///   rather than the isolated home.
    ///
    /// The `assert_ne!` against `dirs::home_dir()` is therefore not decoration:
    /// it proves the expectation is not one the old code already satisfied.
    #[test]
    #[serial_test::serial(env)]
    fn effective_user_home_prefers_the_explicit_override_over_ambient_env() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");

        point_ambient_home_env_at(decoy.path());
        std::env::set_var(AH_TEST_HOME_ENV, isolated.path());

        let resolved = resolve_effective_user_home();
        let unredirected = dirs::home_dir();

        assert_eq!(
            resolved,
            Some(isolated.path().to_path_buf()),
            "{AH_TEST_HOME_ENV} must win over the ambient HOME/USERPROFILE"
        );
        assert_ne!(
            unredirected,
            Some(isolated.path().to_path_buf()),
            "the fixture is meaningless unless dirs::home_dir() disagrees — it \
             returned {unredirected:?}, so this test would pass on the buggy code too"
        );

        // The property the resolver exists to guarantee, stated the way the
        // leak manifested: a home-relative agent config lands inside the
        // isolated home and nowhere else.
        let config = resolved.expect("resolved home").join(".claude.json");
        assert!(
            config.starts_with(isolated.path()),
            "an agent config resolved to {} — outside the isolated home {}",
            config.display(),
            isolated.path().display()
        );
    }

    /// With no explicit override, the ambient environment must still be
    /// honored, so a harness that only exports `HOME`/`USERPROFILE` (the
    /// portable way to isolate a *child process*) is isolated too.
    #[test]
    #[serial_test::serial(env)]
    fn effective_user_home_honors_ambient_env_without_the_test_override() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        point_ambient_home_env_at(isolated.path());

        assert_eq!(
            resolve_effective_user_home(),
            Some(isolated.path().to_path_buf()),
            "HOME/USERPROFILE must redirect the write-side home resolver on \
             every platform, not only on unix"
        );
    }

    /// When `HOME` and `USERPROFILE` disagree, `HOME` wins — on every platform.
    ///
    /// This pins the producer/consumer agreement: the recorder's session
    /// watcher reconstructs the AH-managed agent home with
    /// `HOME`-then-`USERPROFILE`
    /// (`ah_agents::session_watchers::recorder_ingest::explicit_child_home`).
    /// If this resolver preferred `USERPROFILE`, a launch that saw the two
    /// disagree would write the agent's state into one directory while the
    /// watcher tailed the other — a silent "no session was ever recorded".
    #[test]
    #[serial_test::serial(env)]
    fn effective_user_home_prefers_home_over_userprofile() {
        let _env = crate::test_env::EnvRestore::home();
        let home = tempfile::TempDir::new().expect("HOME");
        let profile = tempfile::TempDir::new().expect("USERPROFILE");

        std::env::remove_var(AH_TEST_HOME_ENV);
        std::env::set_var("HOME", home.path());
        std::env::set_var("USERPROFILE", profile.path());

        assert_eq!(
            resolve_effective_user_home(),
            Some(home.path().to_path_buf()),
            "HOME must outrank USERPROFILE, matching the recorder's derivation"
        );
    }

    /// The native agent store home is where a user's own agents write: on
    /// Windows `USERPROFILE` even when `HOME` names another directory (MSYS2,
    /// Cygwin, Git Bash), on unix `$HOME`. The write-side resolver keeps its
    /// `HOME`-first order for its own callers.
    #[test]
    #[serial_test::serial(env)]
    fn native_agent_store_home_follows_the_profile_not_home_on_windows() {
        let _env = crate::test_env::EnvRestore::home();
        let home = tempfile::TempDir::new().expect("HOME");
        let profile = tempfile::TempDir::new().expect("USERPROFILE");

        std::env::remove_var(AH_TEST_HOME_ENV);
        std::env::set_var("HOME", home.path());
        std::env::set_var("USERPROFILE", profile.path());

        let expected = if cfg!(windows) {
            profile.path()
        } else {
            home.path()
        };
        assert_eq!(
            resolve_native_agent_store_home(),
            Some(expected.to_path_buf()),
            "the agents' stores are under USERPROFILE on Windows and $HOME on unix"
        );
        assert_eq!(
            resolve_effective_user_home(),
            Some(home.path().to_path_buf()),
            "the write-side resolver still prefers HOME"
        );
    }

    /// `_AH_TEST_HOME` redirects the native agent store home too, on every
    /// platform, and an empty one is unset.
    #[test]
    #[serial_test::serial(env)]
    fn native_agent_store_home_honors_the_test_override() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        let decoy = tempfile::TempDir::new().expect("create decoy home");
        point_ambient_home_env_at(decoy.path());

        std::env::set_var(AH_TEST_HOME_ENV, isolated.path());
        assert_eq!(
            resolve_native_agent_store_home(),
            Some(isolated.path().to_path_buf())
        );

        std::env::set_var(AH_TEST_HOME_ENV, "");
        assert_eq!(
            resolve_native_agent_store_home(),
            Some(decoy.path().to_path_buf()),
            "an empty {AH_TEST_HOME_ENV} must be treated as unset"
        );
    }

    /// An empty variable is not a home. Letting one through would turn every
    /// `home.join(..)` into a cwd-relative path — isolation lost, silently.
    #[test]
    #[serial_test::serial(env)]
    fn effective_user_home_ignores_empty_overrides() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        point_ambient_home_env_at(isolated.path());
        std::env::set_var(AH_TEST_HOME_ENV, "");

        assert_eq!(
            resolve_effective_user_home(),
            Some(isolated.path().to_path_buf()),
            "an empty {AH_TEST_HOME_ENV} must be treated as unset, not as a home"
        );
    }

    /// Characterization test pinning the platform asymmetry documented at the
    /// top of this module.
    ///
    /// It exists so that the false belief this defect grew out of — "on Windows
    /// `dirs::home_dir()` reads `USERPROFILE`" — cannot be re-asserted without
    /// a test failing, and so a future `dirs` upgrade that changes the behavior
    /// is caught here rather than by another polluted `~/.claude.json`.
    #[test]
    #[serial_test::serial(env)]
    fn dirs_home_dir_env_sensitivity_is_platform_asymmetric() {
        let _env = crate::test_env::EnvRestore::home();
        let scratch = tempfile::TempDir::new().expect("create scratch home");
        point_ambient_home_env_at(scratch.path());

        let observed = dirs::home_dir();

        if cfg!(windows) {
            assert_ne!(
                observed,
                Some(scratch.path().to_path_buf()),
                "dirs::home_dir() on Windows is SHGetKnownFolderPath(FOLDERID_Profile) \
                 and must be assumed to ignore HOME/USERPROFILE; it returned {observed:?}. \
                 If this now honors the environment, re-read the module docs before \
                 relying on it — the seam still needs to honor {AH_TEST_HOME_ENV}."
            );
        } else {
            assert_eq!(
                observed,
                Some(scratch.path().to_path_buf()),
                "dirs::home_dir() on unix reads $HOME first (dirs-sys target_unix_not_redox)"
            );
        }
    }

    /// `$AH_HOME` is the isolation lever for AH's own config state.
    ///
    /// Regression. Four call sites open-coded this rule and each ended in
    /// `dirs::config_dir().unwrap_or_else(|| PathBuf::from("/tmp"))`. Two
    /// properties are pinned here: `$AH_HOME` wins outright, and an EMPTY
    /// `$AH_HOME` is treated as unset. The old sites used
    /// `std::env::var("AH_HOME")`, which accepts `""` and would have rooted the
    /// credential vault and the Extras store at the process cwd.
    #[test]
    #[serial_test::serial(env)]
    fn ah_base_config_dir_honors_ah_home_and_rejects_an_empty_one() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        point_ambient_home_env_at(isolated.path());

        std::env::set_var("AH_HOME", isolated.path());
        assert_eq!(
            ah_base_config_dir(),
            Some(isolated.path().to_path_buf()),
            "$AH_HOME must be used verbatim as the base config dir"
        );

        std::env::set_var("AH_HOME", "");
        let resolved = ah_base_config_dir().expect("an isolated home must resolve a config dir");
        assert_ne!(
            resolved,
            PathBuf::new(),
            "an empty $AH_HOME must not resolve to a relative/empty path"
        );
        assert!(
            resolved.is_absolute(),
            "an empty $AH_HOME must fall through to an absolute config dir, got {}",
            resolved.display()
        );
        assert!(
            resolved.ends_with("agent-harbor"),
            "the fallthrough must land under agent-harbor, got {}",
            resolved.display()
        );
    }

    /// Runtime artifacts must not escape an isolated home.
    ///
    /// Regression. The daemon PID file, the daemon control socket and the ACP
    /// socket all derived their directory from `dirs::data_local_dir()` with a
    /// fixed-literal fallback (`C:\tmp` on Windows, `/tmp` elsewhere).
    /// `data_local_dir()` returns `None` when `AppData\Local` is absent beneath
    /// the resolved profile — which is exactly what a freshly-created isolated
    /// home looks like — so an isolated run wrote its PID file and sockets into
    /// a SHARED location instead. The literal is outside the temp home, so this
    /// case fails against that fallback on every platform.
    #[test]
    #[serial_test::serial(env)]
    fn effective_local_data_dir_stays_inside_the_isolated_home() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = tempfile::TempDir::new().expect("create isolated home");
        point_ambient_home_env_at(isolated.path());
        std::env::set_var(AH_TEST_HOME_ENV, isolated.path());

        let resolved =
            resolve_effective_local_data_dir().expect("an isolated home must resolve a data dir");

        assert!(
            resolved.starts_with(isolated.path()),
            "the local data dir must stay under the isolated home, got {} for home {}",
            resolved.display(),
            isolated.path().display()
        );
    }

    /// Regression for the real-home settings leak (see the commit that added
    /// [`is_callers_own_home`]): a `--home-isolation host` launch hands the
    /// launcher the REAL user home while `$HOME` points at a scratch directory.
    /// The launchers used to compare the launch home with `$HOME` only, so the
    /// real home looked like an AH-owned session home and received onboarding
    /// state and snapshot hooks. `_AH_TEST_HOME` stands in for the real home.
    #[test]
    #[serial_test::serial(env)]
    fn the_real_home_is_the_callers_own_even_when_home_is_redirected() {
        let _env = crate::test_env::EnvRestore::home();
        let real = tempfile::TempDir::new().expect("create stand-in real home");
        let redirected = tempfile::TempDir::new().expect("create redirected HOME");
        point_ambient_home_env_at(redirected.path());
        std::env::set_var(AH_TEST_HOME_ENV, real.path());

        assert!(
            is_callers_own_home(real.path()),
            "the real home must never look AH-owned"
        );
        assert!(
            is_callers_own_home(redirected.path()),
            "$HOME is the caller's own home"
        );
    }

    /// The OS account's own home is the caller's even when a test override
    /// names some other directory: no environment setting may make the
    /// developer's real home writable as a session home.
    #[test]
    #[serial_test::serial(env)]
    #[cfg(unix)]
    fn the_passwd_home_is_the_callers_own_under_any_override() {
        let _env = crate::test_env::EnvRestore::home();
        let scratch = tempfile::TempDir::new().expect("create scratch home");
        point_ambient_home_env_at(scratch.path());
        std::env::set_var(AH_TEST_HOME_ENV, scratch.path());
        let passwd_home = resolve_real_user_home_unix().expect("passwd home");

        assert!(is_callers_own_home(&passwd_home));
    }

    /// A directory distinct from every home is an AH-owned session home, and a
    /// symlink to the caller's home is still the caller's home.
    #[test]
    #[serial_test::serial(env)]
    fn a_session_home_is_not_the_callers_but_a_link_to_home_is() {
        let _env = crate::test_env::EnvRestore::home();
        let home = tempfile::TempDir::new().expect("create HOME");
        let session = tempfile::TempDir::new().expect("create session home");
        point_ambient_home_env_at(home.path());
        std::env::set_var(AH_TEST_HOME_ENV, home.path());

        assert!(
            !is_callers_own_home(session.path()),
            "a distinct directory is AH-owned"
        );
        assert!(!is_callers_own_home(&session.path().join("missing")));
        #[cfg(unix)]
        {
            let link = session.path().join("home-link");
            std::os::unix::fs::symlink(home.path(), &link).expect("symlink HOME");
            assert!(is_callers_own_home(&link), "a symlink to HOME is HOME");
        }
    }
}
