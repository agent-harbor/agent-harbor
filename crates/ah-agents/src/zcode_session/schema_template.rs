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
//! it writes outlives the call. It gets the same `.env` guard as a launch:
//! the variables a launch pins ([`crate::zcode::ZcodeAgent`]'s pinned
//! environment), and an empty `.env` of its own in its private working
//! directory, the nearest one, so ZCode reads no `.env` above it — notably
//! not a `/tmp/.env` any local user can create, which used to fail every
//! template build or move its session store.
//!
//! A `zcode` that is the ZCode desktop app is never run: its launcher starts
//! the desktop window for any argument (`crate::zcode_probe`,
//! `specs/3rd-Party-Agents/Zai-ZCode.md` § "Identifying the first-party
//! agent"), so [`schema_template_from_binary`] inspects the executable first,
//! without running it, and refuses one the desktop app's evidence marks.

use std::path::Path;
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
    if let Err(reason) = crate::zcode_probe::check_probe_target(binary) {
        bail!("not building a ZCode schema template: {reason}");
    }
    let scratch = tempfile::tempdir().context("create a scratch home for the ZCode template")?;
    let home = scratch.path().join("home");
    let work = scratch.path().join("work");
    for dir in [&home, &work] {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    // The scratch directory is private (mode 0700, this process's alone),
    // but the directories above it need not be: ZCode would load the nearest
    // `.env` up the tree, `/tmp/.env` for one, which any local user can
    // create. An empty `.env` in the working directory is that nearest one.
    crate::zcode::ZcodeAgent::shield_dotenv_search(&work)
        .with_context(|| format!("create the template run's empty .env in {}", work.display()))?;
    // Output goes to a file, not a pipe nobody reads while the wait below
    // runs (a full pipe would stall the binary until the timeout).
    let output_path = scratch.path().join("output.log");
    let output = std::fs::File::create(&output_path)
        .with_context(|| format!("create {}", output_path.display()))?;
    let mut command = Command::new(binary);
    command
        .args(["--resume", ABSENT_SESSION_ID, "--prompt", "schema template"])
        .args(["--output-format", "json"])
        .env_clear()
        // The variables a launch pins (store, credentials, endpoints), set as
        // a launch sets them, so that no `.env` can fill them either.
        .envs(crate::zcode::ZcodeAgent::pinned_env(&home))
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

    #[cfg(unix)]
    #[test]
    fn a_binary_that_writes_no_store_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = schema_template_from_binary(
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
        let failed = schema_template_from_binary(
            &script(dir.path(), "echo broken >&2; exit 3"),
            SCHEMA_TEMPLATE_TIMEOUT,
        )
        .expect_err("a failed run");
        assert!(format!("{failed:#}").contains("broken"), "{failed:#}");
        let hung = schema_template_from_binary(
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
        let template =
            schema_template_from_binary(&binary, SCHEMA_TEMPLATE_TIMEOUT).expect("a template");
        assert!(template.starts_with(b"SQLite format 3\0"));
    }
}
