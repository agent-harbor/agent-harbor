// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The schema template of an installed ZCode binary: the empty, migrated
//! session store (`.zcode/cli/db/db.sqlite`) that exact binary creates, which
//! [`super::ZcodeSessionWriter::with_schema_template`] fills with a session
//! the binary can resume.
//!
//! ZCode migrates its store when a command first opens it. `zcode --resume
//! <id> --prompt …` for an id the store does not hold opens and migrates the
//! store, then fails with `Session not found: <id>` before any model request
//! (measured 2026-11-24 with 0.18.0). That is the offline command used here.
//! The binary may still fetch its built-in resources from Z.ai's CDN on start;
//! no credential is involved.
//!
//! The binary runs in a scratch home with a cleared environment: no
//! credential, configuration or session of the caller reaches it, and nothing
//! it writes outlives the call. The scratch directory is made, mode 0700, in
//! `agent-harbor/zcode-schema-template` in the caller's own cache directory,
//! and the run is refused when a `.env` the binary would load lies above it.
//!
//! A `zcode` that is the ZCode desktop app is never run: its launcher starts
//! the desktop window for any argument (`crate::zcode_probe`,
//! `specs/3rd-Party-Agents/Zai-ZCode.md` § "Identifying the first-party
//! agent"), so [`schema_template_from_binary`] inspects the executable first,
//! without running it, and refuses one the desktop app's evidence marks.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

use crate::opencode_session::schema_template::wait_with_deadline;

/// How long the template run may take. ZCode 0.18.0 migrated an empty store
/// and exited in about two seconds on nixos-ci-bare-001 (2026-11-24); the
/// bound only stops a binary that hangs (on a CDN fetch, for one).
pub const SCHEMA_TEMPLATE_TIMEOUT: Duration = Duration::from_secs(120);

/// An id no store holds, so the run stops at the lookup.
const ABSENT_SESSION_ID: &str = "sess_00000000-0000-0000-0000-000000000000";

/// ZCode's message when the resumed id is not in the store.
const SESSION_NOT_FOUND: &str = "Session not found";

/// The tables [`super::ZcodeSessionWriter`] inserts a session into.
const WRITTEN_TABLES: [&str; 3] = ["session", "message", "part"];

/// The store under a ZCode data root.
pub(crate) const STORE_RELATIVE: &str = ".zcode/cli/db/db.sqlite";

/// Build the schema template of the ZCode binary at `binary`: resume an
/// absent session in a scratch home, which migrates an empty store, then read
/// that store with its write-ahead log folded in.
///
/// # Errors
///
/// The binary is the ZCode desktop app (it is then not run), cannot be run,
/// does not exit within `timeout` (it is then killed), fails for another
/// reason than the absent session, or leaves no store holding the tables the
/// writer fills.
pub fn schema_template_from_binary(binary: &Path, timeout: Duration) -> Result<Vec<u8>> {
    let cache = dirs::cache_dir().context("no cache directory for the ZCode template run")?;
    schema_template_from_binary_in(&cache, binary, timeout)
}

/// [`schema_template_from_binary`] with the caller's cache directory given.
fn schema_template_from_binary_in(
    cache: &Path,
    binary: &Path,
    timeout: Duration,
) -> Result<Vec<u8>> {
    if let Err(reason) = crate::zcode_probe::check_probe_target(binary) {
        bail!("not building a ZCode schema template: {reason}");
    }
    schema_template_in(&private_run_parent(cache)?, binary, timeout)
}

/// The directory the template runs are made in:
/// `agent-harbor/zcode-schema-template` in `cache`, the caller's cache
/// directory, made mode 0700.
fn private_run_parent(cache: &Path) -> Result<PathBuf> {
    let parent = cache.join("agent-harbor").join("zcode-schema-template");
    std::fs::create_dir_all(&parent).with_context(|| format!("create {}", parent.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("make {} private", parent.display()))?;
    }
    Ok(parent)
}

/// A fresh run directory in `parent`, mode 0700. Refused unless `parent` is
/// a directory (not a link) owned by the caller that no other user can enter.
fn private_run_dir(parent: &Path) -> Result<tempfile::TempDir> {
    let meta = std::fs::symlink_metadata(parent)
        .with_context(|| format!("inspect {}", parent.display()))?;
    if !meta.is_dir() {
        bail!("{} is not a directory", parent.display());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me || meta.mode() & 0o077 != 0 {
            bail!("{} is not private to this user", parent.display());
        }
    }
    let mut builder = tempfile::Builder::new();
    builder.prefix("run-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder.tempdir_in(parent).with_context(|| {
        format!(
            "create a scratch home for the ZCode template in {}",
            parent.display()
        )
    })
}

/// Create the directory `dir`, refusing one that already exists: the run
/// writes only into directories it made itself.
fn create_fresh_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir(dir)
        .with_context(|| format!("create {} (it must not exist yet)", dir.display()))
}

/// [`schema_template_from_binary`] with its run directory made in `parent`.
fn schema_template_in(parent: &Path, binary: &Path, timeout: Duration) -> Result<Vec<u8>> {
    let scratch = private_run_dir(parent)?;
    let home = scratch.path().join("home");
    let work = scratch.path().join("work");
    for dir in [&home, &work] {
        create_fresh_dir(dir)?;
    }
    // ZCode loads a `.env` from any directory above its cwd.
    if let Err(reason) = crate::zcode::ZcodeAgent::refuse_dotenv_overrides(&work) {
        bail!("not building a ZCode schema template: {reason}");
    }
    // Output goes to a file, not a pipe nobody reads while the wait below
    // runs (a full pipe would stall the binary until the timeout).
    let output_path = scratch.path().join("output.log");
    let output = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&output_path)
        .with_context(|| format!("create {}", output_path.display()))?;
    let mut command = Command::new(binary);
    command
        .args(["--resume", ABSENT_SESSION_ID, "--prompt", "schema template"])
        .args(["--output-format", "json"])
        .env_clear()
        // ZCode's data root (`ZCODE_DATA_BASE_DIR`, else `HOME`, else
        // `USERPROFILE`), set as the adapter sets it.
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("ZCODE_DATA_BASE_DIR", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::from(
            output.try_clone().context("share the template run's log")?,
        ))
        .stderr(Stdio::from(output));
    ah_core::child_working_dir::set_child_working_dir(&mut command, &work);
    if let Some(path) = std::env::var_os("PATH") {
        // A source build is a wrapper script that finds `node` on PATH.
        command.env("PATH", path);
    }
    let run = format!("`{} --resume {ABSENT_SESSION_ID}`", binary.display());
    let mut child = command.spawn().with_context(|| format!("run {run}"))?;
    let Some(status) =
        wait_with_deadline(&mut child, timeout).with_context(|| format!("wait for {run}"))?
    else {
        bail!("{run} did not exit within {timeout:?} while building the schema template");
    };
    let log = std::fs::read_to_string(&output_path).unwrap_or_default();
    if !status.success() && !log.contains(SESSION_NOT_FOUND) {
        bail!(
            "{run} failed ({status}) while building the schema template: {}",
            log.trim()
        );
    }
    let store = home.join(STORE_RELATIVE);
    if !store.is_file() {
        bail!("{run} left no store at {}", store.display());
    }
    // A store the binary just created in a private scratch home, read by this
    // process alone: not a foreign file.
    let connection = Connection::open(&store)
        .with_context(|| format!("open the migrated store {}", store.display()))?;
    for table in WRITTEN_TABLES {
        connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .with_context(|| format!("{} has no `{table}` table", store.display()))?;
    }
    // Fold the write-ahead log into the store, so its bytes alone are the
    // template.
    connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .context("checkpoint the template's write-ahead log")?;
    drop(connection);
    std::fs::read(&store).with_context(|| format!("read {}", store.display()))
}

#[cfg(test)]
mod tests {
    //! The template is refused unless the binary leaves a migrated store. The
    //! stand-ins are shell scripts, because the point is what this code does
    //! with a binary that misbehaves; the real binary producing a template it
    //! then resumes is `zcode_session_fork_resume` in the writer.
    use super::*;

    #[test]
    fn a_missing_binary_is_refused() {
        let error =
            schema_template_from_binary(Path::new("/nonexistent/zcode"), Duration::from_secs(5))
                .expect_err("no binary, no template");
        assert!(format!("{error:#}").contains("--resume"), "{error:#}");
    }

    /// A cache directory for one test, outside the operator's home. A `.env`
    /// in home lies above every directory under home and refuses a run made
    /// there (specs/3rd-Party-Agents/Zai-ZCode.md), so a run made in the real
    /// cache directory, or in a temp directory inside home, would depend on
    /// the host's home ([`crate::test_support::tempdir_outside_home`]).
    #[cfg(unix)]
    fn cache_outside_home() -> tempfile::TempDir {
        crate::test_support::tempdir_outside_home()
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("zcode");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write the stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
        path
    }

    /// The ZCode desktop app (an Electron launcher beside `resources/app.asar`)
    /// is refused without being run: the stand-in leaves a tripwire if it runs.
    #[cfg(unix)]
    #[test]
    fn the_desktop_app_is_refused_unrun() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tripwire = dir.path().join("ran");
        let binary = script(dir.path(), &format!("touch '{}'", tripwire.display()));
        std::fs::create_dir_all(dir.path().join("resources")).expect("resources dir");
        std::fs::write(dir.path().join("resources/app.asar"), b"").expect("app.asar");
        let error = schema_template_from_binary(&binary, SCHEMA_TEMPLATE_TIMEOUT)
            .expect_err("the desktop app builds no template");
        assert!(
            format!("{error:#}").contains("desktop application"),
            "{error:#}"
        );
        assert!(!tripwire.exists(), "the desktop app must not be run");
    }

    /// ZCode loads a `.env` from any directory above its cwd. A `.env` above
    /// the run directory refuses the run before the binary starts, and the
    /// error names that `.env`. The stand-in leaves a mark when it runs; the
    /// test first proves it does, in a run with no `.env` above it. No mock: a
    /// real `.env` and a real stand-in executable. Both assertions on the
    /// refused run come before anything that depends on a store.
    ///
    /// Falsifying mutation: the template run skips the `.env` check, so the
    /// stand-in runs and leaves its mark.
    #[cfg(unix)]
    #[test]
    fn a_dotenv_above_the_scratch_dir_is_refused_unrun() {
        use std::os::unix::fs::PermissionsExt as _;
        let private_parent = |root: &Path| {
            let parent = root.join("runs");
            std::fs::create_dir(&parent).expect("the run parent");
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))
                .expect("make the run parent private");
            parent
        };

        // The control: with no `.env` above the run, the stand-in runs.
        let clean = crate::test_support::tempdir_outside_home();
        let mark = clean.path().join("ran");
        let binary = script(clean.path(), &format!("touch '{}'", mark.display()));
        let _ = schema_template_in(
            &private_parent(clean.path()),
            &binary,
            SCHEMA_TEMPLATE_TIMEOUT,
        );
        assert!(
            mark.exists(),
            "with no .env above the run, the stand-in runs and leaves its mark"
        );

        let dir = crate::test_support::tempdir_outside_home();
        let mark = dir.path().join("ran");
        let binary = script(dir.path(), &format!("touch '{}'", mark.display()));
        let root = crate::test_support::tempdir_outside_home();
        let dotenv = root.path().join(".env");
        std::fs::write(&dotenv, "BASH_ENV=/elsewhere/canary.sh\n").expect("plant the .env");
        let outcome = schema_template_in(
            &private_parent(root.path()),
            &binary,
            SCHEMA_TEMPLATE_TIMEOUT,
        );
        assert!(!mark.exists(), "the binary must not be run: {outcome:?}");
        let error = match &outcome {
            Err(error) => format!("{error:#}"),
            Ok(_) => String::new(),
        };
        let real = std::fs::canonicalize(root.path()).expect("the root").join(".env");
        assert!(
            error.contains(&dotenv.display().to_string())
                || error.contains(&real.display().to_string()),
            "the error names {}: {error}",
            dotenv.display()
        );
    }

    /// The binary runs in a fresh private directory (mode 0700) inside
    /// the private run parent `agent-harbor/zcode-schema-template` of the
    /// cache directory it is given. The stand-in records its working
    /// directory and the modes of the run directory and of the parent above
    /// it. No mock: a real stand-in executable run through the entry point
    /// the public function uses.
    ///
    /// Falsifying mutation: the run directory is made in the system temp
    /// directory (`tempfile::tempdir()`) → the recorded cwd lies outside the
    /// private run parent, whose mode is not checked.
    #[cfg(unix)]
    #[test]
    fn the_binary_runs_in_a_private_directory_in_the_cache_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let seen = dir.path().join("seen");
        let binary = script(
            dir.path(),
            &format!(
                "pwd -P > '{0}'; ls -ld .. | cut -c1-10 >> '{0}'; ls -ld ../.. | cut -c1-10 >> '{0}'; exit 1",
                seen.display()
            ),
        );
        let cache = cache_outside_home();
        let _ = schema_template_from_binary_in(cache.path(), &binary, SCHEMA_TEMPLATE_TIMEOUT);
        let seen = std::fs::read_to_string(&seen).expect("the stand-in ran and recorded its cwd");
        let mut lines = seen.lines();
        let cwd = Path::new(lines.next().expect("the cwd"));
        let run_mode = lines.next().expect("the run directory's mode");
        let parent_mode = lines.next().expect("the run parent's mode");
        let parent = std::fs::canonicalize(cache.path().join("agent-harbor/zcode-schema-template"))
            .expect("the run parent resolves");
        assert!(
            cwd.parent().and_then(Path::parent) == Some(parent.as_path()),
            "the run is not a fresh directory in {}: {}",
            parent.display(),
            cwd.display()
        );
        assert!(cwd.ends_with("work"), "{}", cwd.display());
        assert_eq!(
            run_mode,
            "drwx------",
            "the run directory above {} is private",
            cwd.display()
        );
        assert_eq!(
            parent_mode,
            "drwx------",
            "the run parent {} is private",
            parent.display()
        );
    }

    /// A directory the run would write into that already exists is refused,
    /// not reused. No mock: a real directory.
    ///
    /// Falsifying mutation: `create_fresh_dir` accepts an existing
    /// directory (`create_dir_all`) → no error.
    #[test]
    fn an_existing_target_directory_is_refused() {
        let root = tempfile::tempdir().expect("a root");
        let target = root.path().join("home");
        create_fresh_dir(&target).expect("a new directory is created");
        let error = create_fresh_dir(&target).expect_err("an existing directory is refused");
        assert!(
            format!("{error:#}").contains("must not exist yet"),
            "{error:#}"
        );
    }

    /// A run parent other users can enter is refused before anything runs.
    #[cfg(unix)]
    #[test]
    fn a_run_parent_other_users_can_enter_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("a root");
        let parent = root.path().join("runs");
        std::fs::create_dir(&parent).expect("the run parent");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755))
            .expect("make the run parent public");
        let error = private_run_dir(&parent).expect_err("a public run parent is refused");
        assert!(format!("{error:#}").contains("not private"), "{error:#}");
    }

    /// The run parent's privacy is checked before anything is made in it:
    /// a parent others can enter and its owner cannot write is refused as
    /// not private, not as a failed creation, and holds nothing afterwards.
    ///
    /// Falsifying mutation: the run directory is created before the check →
    /// the creation fails first and its error is reported.
    #[cfg(unix)]
    #[test]
    fn a_run_parent_is_checked_before_the_run_directory_is_made() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("a root");
        let parent = root.path().join("runs");
        std::fs::create_dir(&parent).expect("the run parent");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555))
            .expect("make the run parent public and read-only");
        let error = private_run_dir(&parent).expect_err("a public run parent is refused");
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))
            .expect("let the root be removed");
        assert!(format!("{error:#}").contains("not private"), "{error:#}");
        assert!(
            std::fs::read_dir(&parent).expect("list the run parent").next().is_none(),
            "nothing is made in a refused run parent"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_that_writes_no_store_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = cache_outside_home();
        let error = schema_template_from_binary_in(
            cache.path(),
            &script(dir.path(), "echo 'Error: Session not found: x' >&2; exit 1"),
            SCHEMA_TEMPLATE_TIMEOUT,
        )
        .expect_err("no store, no template");
        assert!(format!("{error:#}").contains("left no store"), "{error:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_failing_or_hanging_binary_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cache = cache_outside_home();
        let failed = schema_template_from_binary_in(
            cache.path(),
            &script(dir.path(), "echo broken >&2; exit 3"),
            SCHEMA_TEMPLATE_TIMEOUT,
        )
        .expect_err("a failed run");
        assert!(format!("{failed:#}").contains("broken"), "{failed:#}");
        let hung = schema_template_from_binary_in(
            cache.path(),
            &script(dir.path(), "exec sleep 30"),
            Duration::from_millis(300),
        )
        .expect_err("a hung run");
        assert!(format!("{hung:#}").contains("did not exit"), "{hung:#}");
    }

    #[cfg(unix)]
    #[test]
    fn a_store_the_binary_migrates_is_the_template() {
        // A stand-in that, like ZCode, creates the store and then reports the
        // absent session.
        let dir = tempfile::tempdir().expect("tempdir");
        let body = format!(
            "mkdir -p \"$ZCODE_DATA_BASE_DIR/.zcode/cli/db\"\n\
             sqlite3 \"$ZCODE_DATA_BASE_DIR/{STORE_RELATIVE}\" \
             'create table session(id text); create table message(id text); \
              create table part(id text);' || exit 9\n\
             echo 'Error: Session not found: {ABSENT_SESSION_ID}' >&2\nexit 1"
        );
        let binary = script(dir.path(), &body);
        if which::which("sqlite3").is_err() {
            ci_skip_tracker::skip_void!("sqlite3 is not on PATH for the stand-in ZCode");
        }
        let cache = cache_outside_home();
        let template =
            schema_template_from_binary_in(cache.path(), &binary, SCHEMA_TEMPLATE_TIMEOUT)
                .expect("a template");
        assert!(template.starts_with(b"SQLite format 3\0"));
    }
}
