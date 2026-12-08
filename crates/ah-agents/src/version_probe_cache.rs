// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The answers of `<agent> --version`, kept once per process and once per host
//! (`specs/Auto-Daemonization.md` § "Work that runs once per host", R8;
//! RA-M8 of the Single-Instance Work plan).
//!
//! One `ah claude` launch used to ask Claude Code for its version three to
//! five times (the recording's metadata, the notification hook, the
//! credential shim, the status line's cache report, the settings it writes),
//! about 140 ms of wall time and 40 ms of CPU each, and every launch on the
//! host asked again. The answer depends only on the binary, so it is kept:
//!
//! - in this process, so a launch probes at most once per binary;
//! - in a file under the user's cache directory
//!   (`$XDG_CACHE_HOME/agent-harbor/version-probes/`, else
//!   `~/.cache/agent-harbor/…` on Linux; `~/Library/Caches/agent-harbor/…` on
//!   macOS), so the host probes once per installed binary. It is the user's
//!   cache directory rather than the Agent Harbor state base on purpose: a
//!   launch's processes do not share one state base (the agent's environment,
//!   and the runner `ah` re-executed inside it, has no `AH_HOME`), and they
//!   do share the home. A test that isolates the home isolates the cache.
//!
//! **What names an answer.** The probe's program and each argument that names
//! a file are identified by their canonical path, device, inode, modification
//! time and size; other arguments, the working directory and the variables
//! set on the command by their text. An update that installs a new file, or
//! re-points a symlink (Claude Code's own updater), is a new key and is probed
//! afresh. Only a digest of the key is stored, never its text: a variable set
//! on a probe can be a credential.
//!
//! **What is not kept.** A probe that fails, times out or exits non-zero, or
//! whose output is not text, is not stored, so the next caller asks again. A
//! stored answer older than [`MAX_AGE`] is asked again too, for a launcher
//! script whose answer can change while the file does not (`npx claude@latest`).
//! `AH_VERSION_PROBE_CACHE=0` (or `off`, `false`) turns the cache off.
//!
//! Two probes of one binary that start together in one process may both run;
//! a launch probes in sequence, so that costs nothing in practice.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// The environment variable that turns the cache off.
pub const CACHE_ENV: &str = "AH_VERSION_PROBE_CACHE";

/// How long a stored answer is trusted without asking again.
pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// The cache format; a file of another version is ignored.
const FORMAT: u32 = 1;

/// One stored answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    format: u32,
    /// The digest of the key it answers (its file name says the same; kept
    /// so a renamed file cannot answer for another key).
    key: String,
    stdout: String,
    stderr: String,
    /// Unix seconds when it was probed.
    probed_at: u64,
}

/// The answers this process has, by key digest.
static IN_PROCESS: Mutex<Option<HashMap<String, Entry>>> = Mutex::new(None);

/// Where the host's answers are kept, or `None` without a cache directory.
#[must_use]
pub fn default_cache_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("agent-harbor").join("version-probes"))
}

/// Whether the environment turned the cache off.
fn disabled(value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "0" | "off" | "false" | "no"
        )
    })
}

/// `command`'s answer: a kept one when there is one, else what `probe`
/// answers for it, kept when it succeeded. See the module documentation.
pub(crate) async fn cached_output<E, F>(
    command: tokio::process::Command,
    probe: impl FnOnce(tokio::process::Command) -> F,
) -> Result<std::process::Output, E>
where
    F: std::future::Future<Output = Result<std::process::Output, E>>,
{
    if disabled(std::env::var(CACHE_ENV).ok().as_deref()) {
        return probe(command).await;
    }
    cached_output_in(default_cache_dir().as_deref(), command, probe).await
}

/// [`cached_output`] with the host's cache in `dir` (`None`: this process
/// only).
pub(crate) async fn cached_output_in<E, F>(
    dir: Option<&Path>,
    command: tokio::process::Command,
    probe: impl FnOnce(tokio::process::Command) -> F,
) -> Result<std::process::Output, E>
where
    F: std::future::Future<Output = Result<std::process::Output, E>>,
{
    let Some(key) = key_digest(&command) else {
        // A program that cannot be resolved to a file has no identity.
        return probe(command).await;
    };
    if let Some(entry) = remembered(&key).or_else(|| dir.and_then(|dir| stored(dir, &key))) {
        remember(&entry);
        return Ok(output_of(&entry));
    }
    {
        // What a miss keyed on, without the values of the variables (a
        // credential can be one).
        let std = command.as_std();
        let envs: Vec<String> =
            std.get_envs().map(|(name, _)| name.to_string_lossy().into_owned()).collect();
        tracing::debug!(
            component = "ah-agents",
            operation = "version_probe_cache",
            key = %key,
            program = %std.get_program().to_string_lossy(),
            args = ?std.get_args().collect::<Vec<_>>(),
            current_dir = ?std.get_current_dir(),
            envs = ?envs,
            "no kept answer for this version probe; probing"
        );
    }
    let output = probe(command).await?;
    if let Some(entry) = entry_for(&key, &output) {
        remember(&entry);
        if let Some(dir) = dir {
            if let Err(error) = store(dir, &entry) {
                tracing::debug!(
                    component = "ah-agents",
                    operation = "version_probe_cache",
                    dir = %dir.display(),
                    "could not keep the version probe's answer for the host: {error}"
                );
            }
        }
    }
    Ok(output)
}

/// The answer this process has for `key`.
fn remembered(key: &str) -> Option<Entry> {
    let guard = IN_PROCESS.lock().unwrap_or_else(|poison| poison.into_inner());
    guard.as_ref()?.get(key).cloned()
}

fn remember(entry: &Entry) {
    let mut guard = IN_PROCESS.lock().unwrap_or_else(|poison| poison.into_inner());
    guard.get_or_insert_with(HashMap::new).insert(entry.key.clone(), entry.clone());
}

/// Forget this process's answers (tests: a new process).
#[cfg(all(test, unix))]
fn forget_in_process() {
    *IN_PROCESS.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
}

/// The host's answer for `key` in `dir`, when it is readable, current and
/// recent enough.
fn stored(dir: &Path, key: &str) -> Option<Entry> {
    let text = std::fs::read_to_string(dir.join(format!("{key}.json"))).ok()?;
    let entry: Entry = serde_json::from_str(&text).ok()?;
    if entry.format != FORMAT || entry.key != key {
        return None;
    }
    let probed = UNIX_EPOCH + Duration::from_secs(entry.probed_at);
    // A date in the future (a clock set back) is not trusted either.
    let age = SystemTime::now().duration_since(probed).ok()?;
    (age < MAX_AGE).then_some(entry)
}

/// Keep `entry` for the host: written to a temporary file in `dir` and renamed
/// into place, so a reader never sees half of it.
fn store(dir: &Path, entry: &Entry) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let text = serde_json::to_vec(entry).map_err(std::io::Error::other)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    std::io::Write::write_all(&mut file, &text)?;
    file.persist(dir.join(format!("{}.json", entry.key)))
        .map_err(|error| error.error)?;
    Ok(())
}

/// The entry that keeps `output` for `key`: `None` for an answer that is
/// not kept (a non-zero exit, output that is not text).
fn entry_for(key: &str, output: &std::process::Output) -> Option<Entry> {
    if !output.status.success() {
        return None;
    }
    Some(Entry {
        format: FORMAT,
        key: key.to_string(),
        stdout: String::from_utf8(output.stdout.clone()).ok()?,
        stderr: String::from_utf8(output.stderr.clone()).ok()?,
        probed_at: SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs(),
    })
}

/// The process output a kept answer stands for: it exited 0.
fn output_of(entry: &Entry) -> std::process::Output {
    #[cfg(unix)]
    let status = std::os::unix::process::ExitStatusExt::from_raw(0);
    #[cfg(windows)]
    let status = std::os::windows::process::ExitStatusExt::from_raw(0);
    std::process::Output {
        status,
        stdout: entry.stdout.clone().into_bytes(),
        stderr: entry.stderr.clone().into_bytes(),
    }
}

/// The digest of `command`'s key (see the module documentation), or `None`
/// when its program does not resolve to a file.
fn key_digest(command: &tokio::process::Command) -> Option<String> {
    let command = command.as_std();
    let program = resolve_program(Path::new(command.get_program()))?;
    let mut key = Sha256::new();
    let mut part = |label: &str, value: &[u8]| {
        key.update(label.as_bytes());
        key.update((value.len() as u64).to_le_bytes());
        key.update(value);
    };
    part("format", &FORMAT.to_le_bytes());
    part("program", file_identity(&program)?.as_bytes());
    for argument in command.get_args() {
        let path = Path::new(argument);
        match file_identity(path) {
            Some(identity) if path.is_absolute() || path.exists() => {
                part("file-argument", identity.as_bytes());
            }
            _ => part("argument", argument.as_encoded_bytes()),
        }
    }
    if let Some(dir) = command.get_current_dir() {
        part("current-dir", dir.as_os_str().as_encoded_bytes());
    }
    let mut envs: Vec<_> = command.get_envs().collect();
    envs.sort();
    for (name, value) in envs {
        part("env", name.as_encoded_bytes());
        match value {
            Some(value) => part("env-value", value.as_encoded_bytes()),
            None => part("env-removed", b""),
        }
    }
    Some(format!("{:x}", key.finalize()))
}

/// `program` as a file: itself when it names a path, else the first match on
/// `PATH`.
fn resolve_program(program: &Path) -> Option<PathBuf> {
    if program.components().count() > 1 || program.is_absolute() {
        return Some(program.to_path_buf());
    }
    which::which(program).ok()
}

/// What identifies the file at `path`: its canonical path (symlinks followed),
/// device, inode, modification time and size. `None` when it is not a file.
fn file_identity(path: &Path) -> Option<String> {
    let canonical = std::fs::canonicalize(path).ok()?;
    let metadata = std::fs::metadata(&canonical).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |since| since.as_nanos());
    #[cfg(unix)]
    let (device, inode) = {
        use std::os::unix::fs::MetadataExt as _;
        (metadata.dev(), metadata.ino())
    };
    #[cfg(not(unix))]
    let (device, inode) = (0u64, 0u64);
    Some(format!(
        "{}\0{device}\0{inode}\0{modified}\0{}",
        canonical.display(),
        metadata.len()
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    /// A stand-in agent: a script that answers `--version` and counts its
    /// runs in `runs`.
    fn stand_in(dir: &Path, name: &str, version: &str, exit: i32) -> (PathBuf, PathBuf) {
        let runs = dir.join(format!("{name}.runs"));
        let script = dir.join(name);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\necho run >> '{}'\necho '{version} (Claude Code)'\nexit {exit}\n",
                runs.display()
            ),
        )
        .expect("write the stand-in");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        (script, runs)
    }

    fn runs(path: &Path) -> usize {
        std::fs::read_to_string(path).map(|text| text.lines().count()).unwrap_or(0)
    }

    /// Run `<script> --version` through the cache in `cache`.
    async fn probe(cache: &Path, script: &Path) -> std::process::Output {
        let mut command = tokio::process::Command::new(script);
        command.arg("--version");
        cached_output_in(Some(cache), command, |mut command| async move {
            command.output().await
        })
        .await
        .expect("the probe runs")
    }

    /// One launch asks once; a second process on the host asks not at all;
    /// a reinstalled binary (a new file in place) is asked again; a failing
    /// probe is never kept.
    #[tokio::test]
    #[serial_test::serial(version_probe_cache)]
    async fn the_version_is_probed_once_per_binary_on_the_host() {
        let dir = tempfile::tempdir().expect("scratch");
        let cache = dir.path().join("cache");
        let (script, count) = stand_in(dir.path(), "claude", "2.1.300", 0);
        forget_in_process();

        for _ in 0..5 {
            let output = probe(&cache, &script).await;
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                "2.1.300 (Claude Code)\n"
            );
        }
        assert_eq!(runs(&count), 1, "a launch probes once");

        forget_in_process();
        let output = probe(&cache, &script).await;
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "2.1.300 (Claude Code)\n"
        );
        assert_eq!(
            runs(&count),
            1,
            "another process on the host reads the kept answer"
        );

        // An update: a new file renamed over the old one.
        let staged = dir.path().join("claude.new");
        std::fs::copy(&script, &staged).expect("stage");
        std::fs::write(
            &staged,
            std::fs::read_to_string(&script).expect("read").replace("2.1.300", "2.1.301"),
        )
        .expect("rewrite");
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        std::fs::rename(&staged, &script).expect("install");
        forget_in_process();
        let output = probe(&cache, &script).await;
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "2.1.301 (Claude Code)\n"
        );
        assert_eq!(runs(&count), 2, "an updated binary is probed again");

        let (failing, failing_count) = stand_in(dir.path(), "broken", "0.0.1", 3);
        for _ in 0..2 {
            assert!(!probe(&cache, &failing).await.status.success());
        }
        assert_eq!(runs(&failing_count), 2, "a failed probe is not kept");
    }

    /// A variable set on the probe is part of its key but never written to
    /// the host's cache; a stored answer past [`MAX_AGE`] is asked again.
    #[tokio::test]
    #[serial_test::serial(version_probe_cache)]
    async fn the_kept_answer_holds_no_secret_and_ages_out() {
        let dir = tempfile::tempdir().expect("scratch");
        let cache = dir.path().join("cache");
        let (script, count) = stand_in(dir.path(), "claude", "2.1.300", 0);
        forget_in_process();

        let with_secret = |secret: &'static str| {
            let mut command = tokio::process::Command::new(&script);
            command.arg("--version").env("ANTHROPIC_API_KEY", secret);
            command
        };
        let run = |command| {
            cached_output_in(
                Some(&cache),
                command,
                |mut command: tokio::process::Command| async move { command.output().await },
            )
        };
        run(with_secret("sk-secret-one")).await.expect("probe");
        run(with_secret("sk-secret-two")).await.expect("probe");
        assert_eq!(runs(&count), 2, "another environment is another key");
        for file in std::fs::read_dir(&cache).expect("the cache").flatten() {
            let text = std::fs::read_to_string(file.path()).expect("read");
            assert!(!text.contains("sk-secret"), "{text}");
        }

        // Age every stored answer past the limit.
        for file in std::fs::read_dir(&cache).expect("the cache").flatten() {
            let mut entry: Entry =
                serde_json::from_str(&std::fs::read_to_string(file.path()).expect("read"))
                    .expect("an entry");
            entry.probed_at -= MAX_AGE.as_secs() + 1;
            std::fs::write(file.path(), serde_json::to_vec(&entry).expect("encode"))
                .expect("write");
        }
        forget_in_process();
        run(with_secret("sk-secret-one")).await.expect("probe");
        assert_eq!(runs(&count), 3, "an answer past its age is asked again");
    }

    #[test]
    fn the_environment_can_turn_the_cache_off() {
        for value in ["0", "off", "FALSE", " no "] {
            assert!(disabled(Some(value)), "{value}");
        }
        for value in [None, Some(""), Some("1"), Some("on")] {
            assert!(!disabled(value), "{value:?}");
        }
    }
}
