// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The schema template of an installed OpenCode binary: the empty, migrated
//! `opencode.db` that exact binary creates, which
//! [`super::OpenCodeSessionWriter::with_schema_template`] fills with a session
//! the binary can resume.
//!
//! OpenCode keeps every session in one SQLite store whose migration
//! bookkeeping and auxiliary tables differ between releases (the writer's
//! module documentation lists them), so a resumable store is made by the
//! binary that will resume it. Any OpenCode command migrates the store on
//! start ("Performing one time database migration") and records its
//! project; `opencode session list` does so and exits without contacting a
//! model provider, so the template is read offline.
//!
//! The binary runs in a scratch home with a cleared environment: no
//! credential, configuration or session of the caller reaches it, and
//! nothing it writes outlives the call.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use rusqlite::Connection;

/// How long `opencode session list` may take to migrate an empty store. A
/// first migration of 1.14.x took under a second on the dev shell
/// (2026-11-14); the bound only stops a binary that hangs.
pub const SCHEMA_TEMPLATE_TIMEOUT: Duration = Duration::from_secs(60);

/// The tables [`super::OpenCodeSessionWriter`] inserts a session into.
const WRITTEN_TABLES: [&str; 4] = ["project", "session", "message", "part"];

/// Build the schema template of the OpenCode binary at `binary`: run
/// `opencode session list` in a scratch home, then read the store it
/// migrated, with its write-ahead log folded in.
///
/// `OPENCODE_DISABLE_CHANNEL_DB=1` makes the binary name its store
/// `opencode.db`, as the production launcher (`OpenCode::prepare_launch`) and
/// the writer do; without it OpenCode >= 1.16 names the store after its
/// release channel.
///
/// # Errors
///
/// The binary cannot be run, does not exit within `timeout` (it is then
/// killed), exits with a failure, or leaves no store holding the tables the
/// writer fills and a project row.
pub fn schema_template_from_binary(binary: &Path, timeout: Duration) -> Result<Vec<u8>> {
    let scratch = tempfile::tempdir().context("create a scratch home for the OpenCode template")?;
    let home = scratch.path().join("home");
    let data = home.join(".local/share");
    let project = scratch.path().join("project");
    for dir in [&home, &data, &project] {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    // The binary's diagnostics go to a file, not a pipe: a pipe nobody reads
    // while the loop below waits would stall a binary that writes more than
    // the pipe holds until the timeout.
    let stderr_path = scratch.path().join("stderr.log");
    let stderr_file = std::fs::File::create(&stderr_path)
        .with_context(|| format!("create {}", stderr_path.display()))?;
    let mut command = Command::new(binary);
    command
        .args(["session", "list"])
        .env_clear()
        .env("HOME", &home)
        .env("XDG_DATA_HOME", &data)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("OPENCODE_DISABLE_CHANNEL_DB", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file));
    // cwd and `$PWD`: OpenCode resolves its instance from both
    // (`ah_core::child_working_dir`).
    ah_core::child_working_dir::set_child_working_dir(&mut command, &project);
    if let Some(path) = std::env::var_os("PATH") {
        // The binary may be a wrapper script that finds its runtime on PATH.
        command.env("PATH", path);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("run `{} session list`", binary.display()))?;
    let Some(status) =
        wait_with_deadline(&mut child, timeout).context("wait for `opencode session list`")?
    else {
        bail!(
            "`{} session list` did not exit within {timeout:?} while building the schema \
             template",
            binary.display()
        );
    };
    if !status.success() {
        let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
        bail!(
            "`{} session list` failed ({status}) while building the schema template: {}",
            binary.display(),
            stderr.trim()
        );
    }
    let store = data.join("opencode").join("opencode.db");
    if !store.is_file() {
        bail!(
            "`{} session list` left no store at {}",
            binary.display(),
            store.display()
        );
    }
    let connection = Connection::open(&store)
        .with_context(|| format!("open the migrated store {}", store.display()))?;
    for table in WRITTEN_TABLES {
        connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            })
            .with_context(|| format!("{} has no `{table}` table", store.display()))?;
    }
    let projects: i64 = connection
        .query_row("SELECT count(*) FROM project", [], |row| row.get(0))
        .context("count the template's projects")?;
    if projects == 0 {
        bail!(
            "{} holds no project row; the writer reuses the binary's own",
            store.display()
        );
    }
    // Fold the write-ahead log into the store, so its bytes alone are the
    // template.
    connection
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .context("checkpoint the template's write-ahead log")?;
    drop(connection);
    std::fs::read(&store).with_context(|| format!("read {}", store.display()))
}

/// Wait for `child` to exit, killing it once `timeout` passes. Returns its
/// exit status, or `None` when it was killed for running too long. Only the
/// child this process spawned is signalled.
pub(crate) fn wait_with_deadline(
    child: &mut std::process::Child,
    timeout: Duration,
) -> std::io::Result<Option<std::process::ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    //! The template is refused unless the binary leaves a migrated store. The
    //! stand-in binaries are shell scripts, because the point is what this
    //! code does with a binary that misbehaves; a real opencode producing a
    //! template that it then resumes is proven by the native resume history
    //! matrix (`tests/e2e-tests/acp-client-runs-scenario`).
    use super::*;

    #[test]
    fn a_missing_binary_is_refused() {
        let error =
            schema_template_from_binary(Path::new("/nonexistent/opencode"), Duration::from_secs(5))
                .expect_err("no binary, no template");
        assert!(format!("{error:#}").contains("session list"), "{error:#}");
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("opencode");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write the stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
        path
    }

    #[cfg(unix)]
    #[test]
    fn a_binary_that_writes_no_store_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error =
            schema_template_from_binary(&script(dir.path(), "exit 0"), SCHEMA_TEMPLATE_TIMEOUT)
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
}
