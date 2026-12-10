// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The import's per-file state (`specs/Fleet-Session-Archive.md` §3,
//! "Native-file check"): a cache of what each server holds for each native
//! session, so a re-run uploads only grown or rewritten sessions.
//!
//! One directory per server, `$AH_HOME/session-import/<server key>/`
//! (`<server key>` is the first 16 hex digits of the SHA-256 of the server's
//! base URL), holding:
//!
//! - `server.json`: the URL, for a person reading the directory;
//! - `state.jsonl`: a journal of [`JournalLine`]s, one per change, appended and
//!   flushed as each happens, so a run that is killed keeps what it recorded
//!   before. On load the last line for a key wins, and a line that is not a
//!   journal line (a torn write) is ignored. A run that completes rewrites it
//!   compactly (atomically, through a temporary file) when it has grown well
//!   past its entries;
//!   Besides each session's server-side values it holds the sessions a run
//!   excluded after converting them ([`ExcludedState`]), so an unchanged one
//!   is not converted again, and the sessions whose upload failed
//!   ([`JournalLine::Retry`]), which the next run takes in scope whatever its
//!   cutoff;
//! - `run.lock`: held exclusively by the run that writes, so two imports to
//!   the same server never race their registrations;
//! - `converting/`: one marker per session being converted, removed when the
//!   conversion returns. Release builds abort on a panic, so a converter that
//!   panics on one session would end every run at that session. A marker an
//!   earlier run left names the session and how many conversions of it, of
//!   the file as it is now, never returned. One is retried, because a run can
//!   also die of a kill or a reboot while it converts a session it would have
//!   converted; after two, later runs skip the session until its file changes
//!   or `--all` retries it ([`ImportState::conversion_died`]).
//!
//! The cache is never authoritative. Losing it costs a re-check: the next run
//! registers each session again, and the server's stored values decide.
//!
//! A session's entry also says why its recording is not finalized
//! ([`Unfinalized`]; §3 "Finalize of a grown session"): the finalize of a
//! session that only grew waits until its file is quiet, and only the state
//! tells such a session from a first upload a killed run left unfinished.
//! Every value is written before the step it describes (the registration's
//! values and reason before the upload, the deferral after the last append
//! is acknowledged), and an entry that is not finalized keeps its session in
//! every run's scope ([`ImportState::awaits_finalize`]), so a killed run
//! never leaves a recording that no later run finalizes. A line an older
//! `ah` wrote carries no reason: it reads as a first upload, which the next
//! run finalizes at once.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

const STATE_FILE: &str = "state.jsonl";
const SERVER_FILE: &str = "server.json";
const LOCK_FILE: &str = "run.lock";
const CONVERTING_DIR: &str = "converting";

/// Which native session an entry is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct StateKey {
    /// The import's agent name.
    pub(crate) agent: String,
    /// The session file, or the store holding the session.
    pub(crate) path: PathBuf,
    /// The session's id in a store holding many sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) store_session_id: Option<String>,
}

/// The length and modification time (nanoseconds since the Unix epoch, which
/// an `i64` holds until 2262; an `i128` would not survive the journal's
/// internally tagged lines, which serde buffers without 128-bit integers) of a
/// file, and for a SQLite store also of its write-ahead log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Fingerprint(pub(crate) Vec<(u64, i64)>);

impl Fingerprint {
    /// The fingerprint of `path` (and `<path>-wal` when `store`), or `None`
    /// when `path` cannot be read.
    pub(crate) fn of(path: &Path, store: bool) -> Option<Self> {
        let stat = |path: &Path| {
            let metadata = std::fs::metadata(path).ok()?;
            let modified = metadata.modified().ok()?;
            let nanos = match modified.duration_since(std::time::UNIX_EPOCH) {
                Ok(after) => i64::try_from(after.as_nanos()).unwrap_or(i64::MAX),
                Err(before) => -i64::try_from(before.duration().as_nanos()).unwrap_or(i64::MAX),
            };
            Some((metadata.len(), nanos))
        };
        let mut parts = vec![stat(path)?];
        if store {
            let mut wal = path.as_os_str().to_os_string();
            wal.push("-wal");
            if let Some(wal) = stat(Path::new(&wal)) {
                parts.push(wal);
            }
        }
        Some(Self(parts))
    }

    /// The latest modification time it records, as a UTC time.
    pub(crate) fn modified(&self) -> Option<DateTime<Utc>> {
        let nanos = self.0.iter().map(|(_, modified)| *modified).max()?;
        let seconds = nanos.div_euclid(1_000_000_000);
        let subsec = u32::try_from(nanos.rem_euclid(1_000_000_000)).ok()?;
        DateTime::from_timestamp(seconds, subsec)
    }
}

/// Why a recording the per-file state records as not finalized is not
/// (`specs/Fleet-Session-Archive.md` §3, "Finalize of a grown session").
///
/// A [`FileState`] that is not finalized and has none is a first upload
/// (`created`) or a re-import whose finalize is still due: the next run
/// finalizes it whatever the file's age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub(crate) enum Unfinalized {
    /// A registration reopened (`append`) or resumed (`unchanged`) the
    /// recording of a session an earlier upload finalized, or whose finalize
    /// an earlier run deferred; its frames are being uploaded.
    Growing,
    /// Every frame of the growth is acknowledged, up to `acknowledged_seq`;
    /// the finalize waits until the native file has been quiet for
    /// [`super::GROWTH_FINALIZE_QUIET_PERIOD`].
    Deferred { acknowledged_seq: u64 },
}

/// What the server holds for one native session, as the import last saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FileState {
    pub(crate) session_id: String,
    pub(crate) native_session_id: String,
    pub(crate) converter_version: u32,
    /// The stored length and hash of the covered bytes.
    pub(crate) native_len: u64,
    pub(crate) native_sha256: String,
    /// The recording was finalized after its last upload.
    pub(crate) finalized: bool,
    /// Why it is not, when it is not ([`Unfinalized`]); `None` when it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) unfinalized: Option<Unfinalized>,
    /// The native file as it was when the values above were stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fingerprint: Option<Fingerprint>,
    /// Whether an unchanged fingerprint proves an unchanged session: a file
    /// of its own or a SQLite store, but not an OpenCode `storage/` session,
    /// whose message and part files change beside it.
    #[serde(default)]
    pub(crate) fingerprint_proves_unchanged: bool,
    pub(crate) updated_at: DateTime<Utc>,
}

impl FileState {
    /// Whether an earlier upload of this session was finalized, or its
    /// finalize deferred after a growth: a growth registered now is then a
    /// growth of a finalized session, whose finalize may wait for the file to
    /// be quiet. A first upload that was never finalized is not.
    pub(crate) fn finalized_before(&self) -> bool {
        self.finalized || self.unfinalized.is_some()
    }

    /// The server's high-water mark when every frame of a growth was
    /// acknowledged and its finalize deferred; `None` otherwise.
    pub(crate) fn deferred_at(&self) -> Option<u64> {
        match self.unfinalized {
            Some(Unfinalized::Deferred { acknowledged_seq }) if !self.finalized => {
                Some(acknowledged_seq)
            }
            _ => None,
        }
    }
}

/// A session a run left out after converting it
/// (`specs/Fleet-Session-Archive.md` §3, "Excluded sessions are remembered"):
/// the verdict holds while the file is as `fingerprint` says and the
/// converter is `converter_version`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExcludedState {
    /// The exclusion reason the report gives (`empty`,
    /// `test-pollution:<kind>`, `recorded-by-agent-harbor`).
    pub(crate) reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) native_session_id: Option<String>,
    pub(crate) converter_version: u32,
    /// The native file as it was when the session was judged.
    pub(crate) fingerprint: Fingerprint,
    pub(crate) updated_at: DateTime<Utc>,
}

/// One line of the journal.
///
/// An `ah` that predates a kind reads its line as a torn one and ignores it,
/// so a newer kind costs an older reader only the work it saves.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum JournalLine {
    /// The state of one session.
    Session { key: StateKey, state: FileState },
    /// A session excluded after conversion ([`ExcludedState`]).
    Excluded { key: StateKey, state: ExcludedState },
    /// A session the next run takes in scope whatever its cutoff: its upload
    /// failed, or its conversion was abandoned. A later `Session` line for
    /// the key clears it.
    Retry { key: StateKey },
    /// A run that started at `started_at` finished. Its failed sessions are
    /// `Retry` lines, so the next run's cutoff can follow this one.
    RunCompleted { started_at: DateTime<Utc> },
}

/// Conversions of one file that never returned, after which later runs skip
/// it ([`ImportState::conversion_died`]).
const DIED_CONVERSIONS_BEFORE_SKIPPING: u32 = 2;

/// A conversion in progress, as its marker records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ConversionMarker {
    key: StateKey,
    fingerprint: Option<Fingerprint>,
    /// Conversions of the file as `fingerprint` says it is that started,
    /// this one included (a marker without it is an older run's: one).
    #[serde(default = "one")]
    attempts: u32,
}

fn one() -> u32 {
    1
}

/// The per-file state of one server.
#[derive(Debug)]
pub(crate) struct ImportState {
    dir: PathBuf,
    entries: HashMap<StateKey, FileState>,
    /// Sessions excluded after conversion.
    excluded: HashMap<StateKey, ExcludedState>,
    /// Sessions the next run retries whatever its cutoff.
    retry: std::collections::HashSet<StateKey>,
    /// Conversions an earlier run started and never finished: the file as it
    /// was, and how many times.
    died: HashMap<StateKey, (Option<Fingerprint>, u32)>,
    last_completed_run: Option<DateTime<Utc>>,
    lines: u64,
    /// The journal open for appending and the run lock, when writable.
    writer: Option<(File, File)>,
}

/// The state directory of `server_url` under `root`
/// (`$AH_HOME/session-import`).
pub(crate) fn server_state_dir(root: &Path, server_url: &str) -> PathBuf {
    let normalized = server_url.trim_end_matches('/');
    let digest = hex::encode(Sha256::digest(normalized.as_bytes()));
    root.join(&digest[..16])
}

impl ImportState {
    /// Load the state of `server_url` under `root` for writing: take the run
    /// lock (refusing when another run holds it) and open the journal.
    pub(crate) fn open(root: &Path, server_url: &str) -> Result<Self> {
        let dir = server_state_dir(root, server_url);
        create_private_dir(&dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join(LOCK_FILE))
            .with_context(|| format!("opening {}", dir.join(LOCK_FILE).display()))?;
        if lock.try_lock_exclusive().is_err() {
            bail!(
                "another `ah session import --upload` to {server_url} is running (it holds {})",
                dir.join(LOCK_FILE).display()
            );
        }
        let server = serde_json::json!({ "server": server_url.trim_end_matches('/') });
        std::fs::write(dir.join(SERVER_FILE), format!("{server}\n"))
            .with_context(|| format!("writing {}", dir.join(SERVER_FILE).display()))?;
        let mut state = Self::load(dir)?;
        let path = state.dir.join(STATE_FILE);
        let mut journal = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        // A run killed mid-line left a torn last line: end it, or the next
        // line would be glued to it and lost with it.
        if ends_torn(&path).with_context(|| format!("reading {}", path.display()))? {
            journal
                .write_all(b"\n")
                .and_then(|()| journal.sync_data())
                .with_context(|| format!("writing {}", path.display()))?;
            state.lines += 1;
        }
        state.writer = Some((journal, lock));
        Ok(state)
    }

    /// Load the state of `server_url` under `root` without writing anything
    /// (`--dry-run`); an absent state is empty.
    pub(crate) fn read_only(root: &Path, server_url: &str) -> Result<Self> {
        Self::load(server_state_dir(root, server_url))
    }

    fn load(dir: PathBuf) -> Result<Self> {
        let mut state = Self {
            dir,
            entries: HashMap::new(),
            excluded: HashMap::new(),
            retry: std::collections::HashSet::new(),
            died: HashMap::new(),
            last_completed_run: None,
            lines: 0,
            writer: None,
        };
        if let Ok(markers) = std::fs::read_dir(state.dir.join(CONVERTING_DIR)) {
            for marker in markers.flatten() {
                let Ok(text) = std::fs::read(marker.path()) else {
                    continue;
                };
                if let Ok(marker) = serde_json::from_slice::<ConversionMarker>(&text) {
                    state.died.insert(marker.key, (marker.fingerprint, marker.attempts));
                }
            }
        }
        let path = state.dir.join(STATE_FILE);
        let file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(state),
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", path.display()));
            }
        };
        for line in std::io::BufReader::new(file).lines() {
            let line = line.with_context(|| format!("reading {}", path.display()))?;
            state.lines += 1;
            match serde_json::from_str::<JournalLine>(&line) {
                Ok(JournalLine::Session { key, state: entry }) => {
                    state.excluded.remove(&key);
                    state.retry.remove(&key);
                    state.entries.insert(key, entry);
                }
                Ok(JournalLine::Excluded {
                    key,
                    state: verdict,
                }) => {
                    state.retry.remove(&key);
                    state.excluded.insert(key, verdict);
                }
                Ok(JournalLine::Retry { key }) => {
                    state.retry.insert(key);
                }
                Ok(JournalLine::RunCompleted { started_at }) => {
                    state.last_completed_run = Some(started_at);
                }
                // A torn line of a killed run: what it would have said is
                // re-checked with the server.
                Err(_) => {}
            }
        }
        Ok(state)
    }

    pub(crate) fn get(&self, key: &StateKey) -> Option<&FileState> {
        self.entries.get(key)
    }

    /// The verdict of an earlier run that excluded `key` after converting it.
    pub(crate) fn excluded(&self, key: &StateKey) -> Option<&ExcludedState> {
        self.excluded.get(key)
    }

    /// Whether the next run must take `key` in scope whatever its cutoff.
    pub(crate) fn needs_retry(&self, key: &StateKey) -> bool {
        self.retry.contains(key)
    }

    /// Whether the state records `key`'s recording as not finalized: an
    /// unfinished upload or a deferred finalize. Such a session is in every
    /// run's scope whatever its cutoff until it is finalized, since a
    /// deferred one is finalized only after its file has been quiet for
    /// hours, long past any cutoff.
    pub(crate) fn awaits_finalize(&self, key: &StateKey) -> bool {
        self.entries.get(key).is_some_and(|entry| !entry.finalized)
    }

    /// Record that a run excluded `key` after converting it, durably.
    pub(crate) fn put_excluded(&mut self, key: StateKey, verdict: ExcludedState) -> Result<()> {
        self.append(&JournalLine::Excluded {
            key: key.clone(),
            state: verdict.clone(),
        })?;
        self.retry.remove(&key);
        self.excluded.insert(key, verdict);
        Ok(())
    }

    /// Record that the next run must retry `key` whatever its cutoff.
    pub(crate) fn put_retry(&mut self, key: StateKey) -> Result<()> {
        if self.retry.contains(&key) {
            return Ok(());
        }
        self.append(&JournalLine::Retry { key: key.clone() })?;
        self.retry.insert(key);
        Ok(())
    }

    /// Whether earlier runs started converting `key` as it is now
    /// (`fingerprint`) twice and never finished: the converter crashes on it.
    /// Once is retried: the run may have been killed while it converted.
    pub(crate) fn conversion_died(
        &self,
        key: &StateKey,
        fingerprint: &Option<Fingerprint>,
    ) -> bool {
        self.died.get(key).is_some_and(|(died, attempts)| {
            died == fingerprint && *attempts >= DIED_CONVERSIONS_BEFORE_SKIPPING
        })
    }

    /// The marker path of `key`'s conversion.
    fn marker_path(&self, key: &StateKey) -> PathBuf {
        let encoded = serde_json::to_vec(key).unwrap_or_default();
        let digest = hex::encode(Sha256::digest(&encoded));
        self.dir.join(CONVERTING_DIR).join(&digest[..32])
    }

    /// Mark `key` (as it is now) as being converted, until
    /// [`Self::end_conversion`]. Nothing is written for a read-only state.
    pub(crate) fn begin_conversion(&self, key: &StateKey, fingerprint: &Option<Fingerprint>) {
        if self.writer.is_none() {
            return;
        }
        let attempts = match self.died.get(key) {
            Some((died, attempts)) if died == fingerprint => attempts.saturating_add(1),
            _ => 1,
        };
        let marker = ConversionMarker {
            key: key.clone(),
            fingerprint: fingerprint.clone(),
            attempts,
        };
        let path = self.marker_path(key);
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&path, serde_json::to_vec(&marker).unwrap_or_default()));
        if let Err(error) = written {
            tracing::debug!("could not mark a conversion in progress: {error}");
        }
    }

    /// The conversion of `key` returned (whatever its result).
    pub(crate) fn end_conversion(&self, key: &StateKey) {
        if self.writer.is_some() {
            let _ = std::fs::remove_file(self.marker_path(key));
        }
    }

    /// When the last run that completed without an upload failure started.
    pub(crate) fn last_completed_run(&self) -> Option<DateTime<Utc>> {
        self.last_completed_run
    }

    /// Record `state` for `key`, durably before returning.
    pub(crate) fn put(&mut self, key: StateKey, state: FileState) -> Result<()> {
        self.append(&JournalLine::Session {
            key: key.clone(),
            state: state.clone(),
        })?;
        self.excluded.remove(&key);
        self.retry.remove(&key);
        self.entries.insert(key, state);
        Ok(())
    }

    /// Record that the run that started at `started_at` completed, and compact
    /// the journal when it has grown well past its entries.
    pub(crate) fn complete_run(&mut self, started_at: DateTime<Utc>) -> Result<()> {
        self.append(&JournalLine::RunCompleted { started_at })?;
        self.last_completed_run = Some(started_at);
        let kept = self.entries.len() + self.excluded.len() + self.retry.len();
        if self.lines > 2 * kept as u64 + 64 {
            self.compact()?;
        }
        Ok(())
    }

    fn append(&mut self, line: &JournalLine) -> Result<()> {
        let Some((journal, _)) = self.writer.as_mut() else {
            bail!("the import state is open read-only");
        };
        let mut bytes = serde_json::to_vec(line).context("encoding an import state line")?;
        bytes.push(b'\n');
        journal
            .write_all(&bytes)
            .and_then(|()| journal.sync_data())
            .context("writing the import state")?;
        self.lines += 1;
        Ok(())
    }

    /// Rewrite the journal as one line per entry and the last completed run.
    fn compact(&mut self) -> Result<()> {
        let mut lines: Vec<JournalLine> = self
            .entries
            .iter()
            .map(|(key, state)| JournalLine::Session {
                key: key.clone(),
                state: state.clone(),
            })
            .collect();
        lines.extend(
            self.excluded.iter().map(|(key, verdict)| JournalLine::Excluded {
                key: key.clone(),
                state: verdict.clone(),
            }),
        );
        lines.extend(self.retry.iter().map(|key| JournalLine::Retry { key: key.clone() }));
        if let Some(started_at) = self.last_completed_run {
            lines.push(JournalLine::RunCompleted { started_at });
        }
        let mut temp = tempfile::NamedTempFile::new_in(&self.dir)
            .context("creating the compacted import state")?;
        for line in &lines {
            serde_json::to_writer(&mut temp, line).context("encoding an import state line")?;
            temp.write_all(b"\n").context("writing the compacted import state")?;
        }
        temp.as_file().sync_all().context("writing the compacted import state")?;
        let path = self.dir.join(STATE_FILE);
        temp.persist(&path).with_context(|| format!("replacing {}", path.display()))?;
        let journal = OpenOptions::new()
            .append(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        if let Some((current, _)) = self.writer.as_mut() {
            *current = journal;
        }
        self.lines = lines.len() as u64;
        Ok(())
    }
}

/// Whether the file at `path` is non-empty and does not end with a newline.
fn ends_torn(path: &Path) -> std::io::Result<bool> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = File::open(path)?;
    if file.metadata()?.len() == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0u8; 1];
    file.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Create `dir` (and its parents), owner-only on Unix: the state names
/// session files.
fn create_private_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting {}", dir.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u32) -> StateKey {
        StateKey {
            agent: "claude-code".to_string(),
            path: PathBuf::from(format!("/home/u/.claude/projects/p/{n}.jsonl")),
            store_session_id: None,
        }
    }

    fn entry(len: u64) -> FileState {
        FileState {
            session_id: "s".to_string(),
            native_session_id: "n".to_string(),
            converter_version: 1,
            native_len: len,
            native_sha256: "0".repeat(64),
            finalized: true,
            unfinalized: None,
            fingerprint: Some(Fingerprint(vec![(len, 5)])),
            fingerprint_proves_unchanged: true,
            updated_at: Utc::now(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_last_line_wins_and_a_torn_line_is_ignored() {
        let root = tempfile::tempdir().unwrap();
        {
            let mut state = ImportState::open(root.path(), "http://hub/").unwrap();
            state.put(key(1), entry(10)).unwrap();
            state.put(key(1), entry(20)).unwrap();
            state.put(key(2), entry(30)).unwrap();
        }
        let journal = server_state_dir(root.path(), "http://hub").join(STATE_FILE);
        let mut file = OpenOptions::new().append(true).open(&journal).unwrap();
        file.write_all(b"{\"kind\":\"session\",\"key\":{\"agent\":").unwrap();
        drop(file);
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert_eq!(state.get(&key(1)).unwrap().native_len, 20);
        assert_eq!(state.get(&key(2)).unwrap().native_len, 30);
        assert_eq!(state.last_completed_run(), None);

        // The next run ends the torn line before it appends, so what it
        // records is kept.
        {
            let mut state = ImportState::open(root.path(), "http://hub").unwrap();
            state.put(key(3), entry(40)).unwrap();
        }
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert_eq!(state.get(&key(3)).map(|entry| entry.native_len), Some(40));
        assert_eq!(state.get(&key(1)).unwrap().native_len, 20);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_second_writer_is_refused_while_the_first_runs() {
        let root = tempfile::tempdir().unwrap();
        let _first = ImportState::open(root.path(), "http://hub").unwrap();
        let second = ImportState::open(root.path(), "http://hub").unwrap_err();
        assert!(format!("{second:#}").contains("is running"), "{second:#}");
        // Another server has a state of its own.
        ImportState::open(root.path(), "http://other").unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_completed_run_compacts_the_journal_and_keeps_every_entry() {
        let root = tempfile::tempdir().unwrap();
        let started = Utc::now();
        {
            let mut state = ImportState::open(root.path(), "http://hub").unwrap();
            for round in 0..100 {
                state.put(key(round % 3), entry(u64::from(round))).unwrap();
            }
            state.complete_run(started).unwrap();
            state.put(key(7), entry(7)).unwrap();
        }
        let journal = server_state_dir(root.path(), "http://hub").join(STATE_FILE);
        let lines = std::fs::read_to_string(&journal).unwrap().lines().count();
        assert_eq!(lines, 5, "three entries, the run and the entry after it");
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert_eq!(state.get(&key(0)).unwrap().native_len, 99);
        assert_eq!(state.get(&key(1)).unwrap().native_len, 97);
        assert_eq!(state.get(&key(7)).unwrap().native_len, 7);
        assert_eq!(state.last_completed_run(), Some(started));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_conversion_that_never_returned_is_remembered_until_its_file_changes() {
        let root = tempfile::tempdir().unwrap();
        let fingerprint = Some(Fingerprint(vec![(10, 1)]));
        {
            let state = ImportState::open(root.path(), "http://hub").unwrap();
            state.begin_conversion(&key(1), &fingerprint);
            state.begin_conversion(&key(2), &fingerprint);
            state.end_conversion(&key(2));
            // The run dies here, with key 1 still converting.
        }
        // Once may be a killed run: the next run converts it again.
        {
            let state = ImportState::open(root.path(), "http://hub").unwrap();
            assert!(!state.conversion_died(&key(1), &fingerprint));
            state.begin_conversion(&key(1), &fingerprint);
            // ... and dies on it again.
        }
        let state = ImportState::open(root.path(), "http://hub").unwrap();
        assert!(state.conversion_died(&key(1), &fingerprint));
        assert!(!state.conversion_died(&key(1), &Some(Fingerprint(vec![(11, 2)]))));
        assert!(!state.conversion_died(&key(2), &fingerprint));
        // A retry that returns clears it for the next run.
        state.begin_conversion(&key(1), &fingerprint);
        state.end_conversion(&key(1));
        drop(state);
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert!(!state.conversion_died(&key(1), &fingerprint));
    }

    fn verdict(reason: &str, len: u64) -> ExcludedState {
        ExcludedState {
            reason: reason.to_string(),
            native_session_id: Some("n".to_string()),
            converter_version: 1,
            fingerprint: Fingerprint(vec![(len, 5)]),
            updated_at: Utc::now(),
        }
    }

    /// Fleet-Session-Archive.md §3, "Excluded sessions are remembered": a
    /// verdict is kept across loads and compaction, an upload of the same
    /// session replaces it, and an older journal line format reads as before.
    #[test]
    #[serial_test::parallel(env)]
    fn an_exclusion_is_remembered_until_an_upload_replaces_it() {
        let root = tempfile::tempdir().unwrap();
        let started = Utc::now();
        {
            let mut state = ImportState::open(root.path(), "http://hub").unwrap();
            state.put_excluded(key(1), verdict("test-pollution:temporary-cwd", 10)).unwrap();
            state.put_excluded(key(2), verdict("empty", 20)).unwrap();
            state.put(key(3), entry(30)).unwrap();
            // Key 2 later got a prompt and was uploaded.
            state.put(key(2), entry(21)).unwrap();
        }
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert_eq!(
            state.excluded(&key(1)).map(|verdict| verdict.reason.as_str()),
            Some("test-pollution:temporary-cwd")
        );
        assert!(
            state.excluded(&key(2)).is_none(),
            "the upload replaced the verdict"
        );
        assert_eq!(state.get(&key(2)).unwrap().native_len, 21);
        assert!(state.excluded(&key(3)).is_none());
        drop(state);

        // Compaction keeps every verdict and entry.
        {
            let mut state = ImportState::open(root.path(), "http://hub").unwrap();
            for round in 0..100 {
                state
                    .put_excluded(key(10 + round % 3), verdict("empty", u64::from(round)))
                    .unwrap();
            }
            state.complete_run(started).unwrap();
        }
        let journal = server_state_dir(root.path(), "http://hub").join(STATE_FILE);
        let lines = std::fs::read_to_string(&journal).unwrap().lines().count();
        assert_eq!(lines, 7, "two entries, four verdicts and the run");
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert_eq!(
            state.excluded(&key(10)).unwrap().fingerprint,
            Fingerprint(vec![(99, 5)])
        );
        assert!(state.excluded(&key(1)).is_some());
        assert_eq!(state.get(&key(3)).unwrap().native_len, 30);
        assert_eq!(state.last_completed_run(), Some(started));
    }

    /// A failed session is retried by the next run until an upload of it is
    /// recorded, and survives compaction.
    #[test]
    #[serial_test::parallel(env)]
    fn a_retry_lasts_until_the_session_is_recorded() {
        let root = tempfile::tempdir().unwrap();
        {
            let mut state = ImportState::open(root.path(), "http://hub").unwrap();
            state.put_retry(key(1)).unwrap();
            state.put_retry(key(2)).unwrap();
            state.put_retry(key(2)).unwrap();
            state.put(key(2), entry(2)).unwrap();
            for round in 0..100 {
                state.put(key(10), entry(round)).unwrap();
            }
            state.complete_run(Utc::now()).unwrap();
        }
        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert!(state.needs_retry(&key(1)));
        assert!(!state.needs_retry(&key(2)), "its upload was recorded");
        assert!(state.last_completed_run().is_some());
    }

    /// Fleet-Session-Archive.md §3 "Finalize of a grown session": why a
    /// recording is not finalized survives a reload and compaction, an older
    /// line without it reads as a first upload, and a session not finalized
    /// awaits its finalize.
    #[test]
    #[serial_test::parallel(env)]
    fn the_reason_a_recording_is_not_finalized_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let deferred = FileState {
            finalized: false,
            unfinalized: Some(Unfinalized::Deferred {
                acknowledged_seq: 42,
            }),
            ..entry(10)
        };
        let growing = FileState {
            finalized: false,
            unfinalized: Some(Unfinalized::Growing),
            ..entry(20)
        };
        {
            let mut state = ImportState::open(root.path(), "http://hub").unwrap();
            state.put(key(1), deferred.clone()).unwrap();
            state.put(key(2), growing.clone()).unwrap();
            state.put(key(3), entry(30)).unwrap();
            for round in 0..100 {
                state.put(key(9), entry(round)).unwrap();
            }
            state.complete_run(Utc::now()).unwrap();
        }
        // A line an older `ah` wrote for a first upload a killed run left.
        let journal = server_state_dir(root.path(), "http://hub").join(STATE_FILE);
        let mut older = serde_json::to_value(JournalLine::Session {
            key: key(4),
            state: FileState {
                finalized: false,
                ..entry(40)
            },
        })
        .unwrap();
        older["state"].as_object_mut().unwrap().remove("unfinalized");
        let mut file = OpenOptions::new().append(true).open(&journal).unwrap();
        writeln!(file, "{older}").unwrap();
        drop(file);

        let state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert_eq!(state.get(&key(1)), Some(&deferred));
        assert_eq!(state.get(&key(1)).unwrap().deferred_at(), Some(42));
        assert!(state.get(&key(1)).unwrap().finalized_before());
        assert_eq!(state.get(&key(2)), Some(&growing));
        assert_eq!(state.get(&key(2)).unwrap().deferred_at(), None);
        assert!(state.get(&key(2)).unwrap().finalized_before());
        let first_upload = state.get(&key(4)).unwrap();
        assert_eq!(first_upload.unfinalized, None);
        assert!(!first_upload.finalized_before());
        for (n, awaits) in [(1, true), (2, true), (3, false), (4, true), (5, false)] {
            assert_eq!(state.awaits_finalize(&key(n)), awaits, "key {n}");
        }
        // A finalized entry serializes as before, without the field.
        let line = serde_json::to_string(&entry(1)).unwrap();
        assert!(!line.contains("unfinalized"), "{line}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_read_only_state_writes_nothing() {
        let root = tempfile::tempdir().unwrap();
        let mut state = ImportState::read_only(root.path(), "http://hub").unwrap();
        assert!(state.put(key(1), entry(1)).is_err());
        assert!(state.put_excluded(key(1), verdict("empty", 1)).is_err());
        assert!(!server_state_dir(root.path(), "http://hub").exists());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn fingerprints_track_length_and_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.jsonl");
        std::fs::write(&path, "a\n").unwrap();
        let first = Fingerprint::of(&path, false).unwrap();
        assert_eq!(first.0[0].0, 2);
        assert!(first.modified().is_some());
        std::fs::write(&path, "ab\n").unwrap();
        assert_ne!(Fingerprint::of(&path, false).unwrap(), first);
        assert!(Fingerprint::of(&dir.path().join("missing"), false).is_none());
    }
}
