// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder process a daemon attested for a session, and whether it
//! still runs.
//!
//! A daemon accepts a session's recorder-control registration only from a
//! process the kernel attests ([`crate::recorder_control`]), and records that
//! process twice:
//!
//! * in the session's recording directory
//!   (`<recordings>/<session>/`[`RECORDER_PROCESS_FILE`]), read by the next
//!   daemon's startup reconciliation and the recorder-disconnect marker
//!   (`specs/Live-Upgrades.md` § Daemon replacement: a restart stops only a
//!   session whose runner is gone);
//! * as an entry of the live-recorder index beside the recordings directory
//!   ([`live_recorder_index`]), which a reader enumerates without reading
//!   every recording directory: the session view's table of running recorders
//!   (`specs/Session-Activity-States.md`, "A session whose recorder process
//!   ... still runs reads `running`"). An `ah claude` launch records
//!   in-process, so its command line names no session; this record is what
//!   names its recorder.
//!
//! Both carry the process's start time where it can be read (Linux), so a
//! pid the system reuses after the recorder exits is not taken for it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// The file in a session's recording directory naming the process of its
/// attested recorder ([`record_recorder_process`]).
pub const RECORDER_PROCESS_FILE: &str = "recorder-process.json";

/// The suffix of the live-recorder index directory's name: the index of
/// `<parent>/recordings` is `<parent>/recordings.live-recorders`. It sits
/// beside the recordings directory, not in it, because every reader that
/// lists the recordings directory takes each subdirectory for a session.
const LIVE_RECORDER_INDEX_SUFFIX: &str = ".live-recorders";

/// The recorder process a daemon saw register a session's control link: its
/// pid, and on Linux its start time, so a reused pid is not mistaken for it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecorderProcess {
    pub pid: u32,
    /// `/proc/<pid>/stat` field 22 (start time in clock ticks since boot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ticks: Option<u64>,
}

impl RecorderProcess {
    /// The process `pid` as it is now.
    pub fn of(pid: u32) -> Self {
        Self {
            pid,
            start_ticks: process_start_ticks(pid),
        }
    }

    /// Whether this process still runs: the pid is alive and, where the
    /// start time was recorded, started at that time.
    pub fn alive(&self) -> bool {
        self.pid != 0
            && crate::server_lifecycle::is_process_running(self.pid)
            && match self.start_ticks {
                Some(recorded) => process_start_ticks(self.pid) == Some(recorded),
                None => true,
            }
    }

    /// The name of this process's entry for `session_id` in the live-recorder
    /// index: `<session>@<pid>` or `<session>@<pid>-<start ticks>`. The name
    /// alone identifies the process, so removing a dead entry by its name
    /// never removes a newer registration of the same session.
    fn index_entry_name(&self, session_id: &str) -> String {
        match self.start_ticks {
            Some(ticks) => format!("{session_id}@{}-{ticks}", self.pid),
            None => format!("{session_id}@{}", self.pid),
        }
    }

    /// The session and process an index entry's name records (the inverse of
    /// [`Self::index_entry_name`]). Session ids may hold `@`; the pid and
    /// start time never do, so the name splits at its last `@`.
    fn from_index_entry_name(name: &str) -> Option<(String, Self)> {
        let (session_id, process) = name.rsplit_once('@')?;
        if !is_session_id_component(session_id) {
            return None;
        }
        let (pid, start_ticks) = match process.split_once('-') {
            Some((pid, ticks)) => (pid, Some(ticks.parse().ok()?)),
            None => (process, None),
        };
        Some((
            session_id.to_string(),
            Self {
                pid: pid.parse().ok()?,
                start_ticks,
            },
        ))
    }
}

/// `/proc/<pid>/stat` field 22: when `pid` started, in clock ticks since boot.
#[cfg(target_os = "linux")]
pub fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) is parenthesized and may contain spaces and
    // parentheses, so fields are counted from the last `)`: field 3 is the
    // first after it, and the start time is field 22.
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(22 - 3)?.parse().ok()
}

/// The start time is read on Linux only; elsewhere a live pid is taken as
/// the recorded process.
#[cfg(not(target_os = "linux"))]
pub fn process_start_ticks(_pid: u32) -> Option<u64> {
    None
}

/// Whether `session_id` is a single, ordinary path component, so it can name
/// a directory under the recordings directory and an index entry. The same
/// rule as `ah_rest_server::ahr_events::is_safe_session_id_component`, which
/// this crate cannot depend on.
fn is_session_id_component(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains(['/', '\\', '\0'])
        && matches!(
            Path::new(session_id).components().collect::<Vec<_>>().as_slice(),
            [std::path::Component::Normal(_)]
        )
}

/// The live-recorder index of `recordings_dir`: a directory beside it (see
/// [`LIVE_RECORDER_INDEX_SUFFIX`]). `None` for a path with no final
/// component.
pub fn live_recorder_index(recordings_dir: &Path) -> Option<PathBuf> {
    let name = recordings_dir.file_name()?;
    let mut index = name.to_os_string();
    index.push(LIVE_RECORDER_INDEX_SUFFIX);
    Some(recordings_dir.with_file_name(index))
}

/// Record that the recorder of `session_id` is the process `pid`: its
/// [`RECORDER_PROCESS_FILE`] and its live-recorder index entry. Written when
/// an attested recorder registers its control link.
pub fn record_recorder_process(recordings_dir: &Path, session_id: &str, pid: u32) -> Result<()> {
    if !is_session_id_component(session_id) {
        anyhow::bail!("session id {session_id:?} is not a safe path component");
    }
    let process = RecorderProcess::of(pid);
    let dir = recordings_dir.join(session_id);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    if std::fs::symlink_metadata(&dir).is_ok_and(|metadata| !metadata.is_dir()) {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    let path = dir.join(RECORDER_PROCESS_FILE);
    // A fresh name opened with `create_new` (`O_EXCL`), so neither a planted
    // symlink nor a concurrent registration of the same session redirects or
    // interleaves the write; the rename replaces the record atomically.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let tmp = dir.join(format!(
        "{RECORDER_PROCESS_FILE}.{}.{nanos}.tmp",
        std::process::id()
    ));
    let write = || -> std::io::Result<()> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(&serde_json::to_vec(&process)?)?;
        std::fs::rename(&tmp, &path)
    };
    if let Err(error) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("writing {}", path.display()));
    }
    let index = live_recorder_index(recordings_dir)
        .with_context(|| format!("{} has no live-recorder index", recordings_dir.display()))?;
    std::fs::create_dir_all(&index).with_context(|| format!("creating {}", index.display()))?;
    let entry = index.join(process.index_entry_name(session_id));
    // An empty file: its name is the record. `create_new`, so a planted
    // symlink is never followed; an entry that exists already is this same
    // process registering again (a reconnecting control link).
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&entry) {
        Ok(_) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).with_context(|| format!("creating {}", entry.display())),
    }
}

/// The recorder last recorded for `session_id`, whether or not it still
/// runs. No record, an unreadable one, or an unsafe id: `None`.
pub fn recorded_recorder(recordings_dir: &Path, session_id: &str) -> Option<RecorderProcess> {
    if !is_session_id_component(session_id) {
        return None;
    }
    let path = recordings_dir.join(session_id).join(RECORDER_PROCESS_FILE);
    if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        return None;
    }
    std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

/// Whether the recorder last recorded for `session_id` still runs.
pub fn recorded_recorder_alive(recordings_dir: &Path, session_id: &str) -> bool {
    recorded_recorder(recordings_dir, session_id).is_some_and(|process| process.alive())
}

/// The sessions of `recordings_dir` whose recorded recorders run now, with
/// their pids, from its live-recorder index. The entries of recorders that
/// no longer run are removed, so the index holds about as many entries as
/// there are live recorders. No index yet: none.
pub fn live_recorded_recorders(recordings_dir: &Path) -> Vec<(String, u32)> {
    let Some(index) = live_recorder_index(recordings_dir) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(&index) else {
        return Vec::new();
    };
    let mut live = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((session_id, process)) =
            name.to_str().and_then(RecorderProcess::from_index_entry_name)
        else {
            continue;
        };
        if process.alive() {
            live.push((session_id, process.pid));
        } else {
            // Named for this one process: a newer registration of the session
            // has another name and is not touched.
            let _ = std::fs::remove_file(entry.path());
        }
    }
    live
}

#[cfg(test)]
mod tests {
    use super::*;

    struct KillOnDrop(std::process::Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn exited_pid() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        pid
    }

    #[test]
    fn the_index_lists_a_live_recorder_and_drops_one_that_exited() {
        let tmp = tempfile::tempdir().unwrap();
        let recordings = tmp.path().join("recordings");
        let live = KillOnDrop(std::process::Command::new("sleep").arg("60").spawn().unwrap());
        record_recorder_process(&recordings, "sess-live", live.0.id()).unwrap();
        // Recording the same process again (a reconnect) is no error.
        record_recorder_process(&recordings, "sess-live", live.0.id()).unwrap();
        record_recorder_process(&recordings, "sess-gone", exited_pid()).unwrap();

        assert_eq!(
            live_recorded_recorders(&recordings),
            vec![("sess-live".to_string(), live.0.id())]
        );
        assert!(recorded_recorder_alive(&recordings, "sess-live"));
        assert!(!recorded_recorder_alive(&recordings, "sess-gone"));
        // The index is beside the recordings, which hold only the sessions.
        let index = live_recorder_index(&recordings).unwrap();
        assert_eq!(index, tmp.path().join("recordings.live-recorders"));
        let left = std::fs::read_dir(&index).unwrap().count();
        assert_eq!(left, 1, "the exited recorder's entry is removed");
        let sessions = std::fs::read_dir(&recordings)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            sessions,
            ["sess-gone", "sess-live"].map(String::from).into()
        );
    }

    /// A pid the system reused for another process is not the recorder.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_reused_pid_with_another_start_time_is_not_the_recorder() {
        let tmp = tempfile::tempdir().unwrap();
        let recordings = tmp.path().join("recordings");
        let other = KillOnDrop(std::process::Command::new("sleep").arg("60").spawn().unwrap());
        let ticks = process_start_ticks(other.0.id()).unwrap();
        let stale = RecorderProcess {
            pid: other.0.id(),
            start_ticks: Some(ticks.wrapping_sub(1)),
        };
        let index = live_recorder_index(&recordings).unwrap();
        std::fs::create_dir_all(&index).unwrap();
        std::fs::write(index.join(stale.index_entry_name("sess-reused")), b"").unwrap();
        assert!(live_recorded_recorders(&recordings).is_empty());
        assert_eq!(std::fs::read_dir(&index).unwrap().count(), 0);
    }

    #[test]
    fn index_entry_names_round_trip_and_reject_unsafe_sessions() {
        let process = RecorderProcess {
            pid: 42,
            start_ticks: Some(7),
        };
        let name = process.index_entry_name("mux:a@b:1");
        assert_eq!(
            RecorderProcess::from_index_entry_name(&name),
            Some(("mux:a@b:1".to_string(), process))
        );
        let no_ticks = RecorderProcess {
            pid: 42,
            start_ticks: None,
        };
        assert_eq!(
            RecorderProcess::from_index_entry_name("s@42"),
            Some(("s".to_string(), no_ticks))
        );
        for name in ["..@42", "@42", "s@x", "s@42-x", "s"] {
            assert_eq!(RecorderProcess::from_index_entry_name(name), None, "{name}");
        }
        let tmp = tempfile::tempdir().unwrap();
        assert!(record_recorder_process(tmp.path(), "../escape", 1).is_err());
    }
}
