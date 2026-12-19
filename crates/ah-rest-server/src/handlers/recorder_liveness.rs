// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which sessions' recorders run on this host, for the session view
//! (`specs/Session-Activity-States.md`, "A session whose recorder process
//! ... still runs reads `running`"). A recorder is known by either of two
//! facts:
//!
//! * the daemon's record of the process it attested for the session
//!   ([`ah_core::recorder_process`]), read from the live-recorder index of
//!   each recordings directory a server on this host serves ([`Recorded`]).
//!   This is what names an `ah <agent>` launch's recorder: it records
//!   in-process, and its command line names no session;
//! * a command line `ah agent record --session-id <id>` (the parsers below),
//!   found by the walk of the process table in `super::sessions`.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The recordings directories whose live-recorder indexes the table of
/// recorders reads: each server's, registered as it is built
/// ([`watch_recordings`]). Process-wide, as the table is.
static RECORDINGS_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Read the live-recorder index of `recordings_dir` into the table of
/// recorders from its next walk on.
pub(crate) fn watch_recordings(recordings_dir: &Path) {
    let mut dirs = RECORDINGS_DIRS.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !dirs.iter().any(|dir| dir == recordings_dir) {
        dirs.push(recordings_dir.to_path_buf());
    }
}

/// The sessions whose recorders the daemon attested and which run now, with
/// their pids: one read of each watched live-recorder index, which holds
/// about one entry per live recorder.
#[derive(Debug, Default, Clone)]
pub(crate) struct Recorded(Vec<(u32, String)>);

impl Recorded {
    /// Read the watched indexes, on the blocking pool (each live entry reads
    /// its process's start time).
    pub(super) async fn walk() -> Self {
        let dirs = RECORDINGS_DIRS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let read = move || {
            dirs.iter()
                .flat_map(|dir| ah_core::recorder_process::live_recorded_recorders(dir))
                .map(|(session_id, pid)| (pid, session_id))
                .collect()
        };
        Self(tokio::task::spawn_blocking(read).await.unwrap_or_default())
    }

    /// The pid of `session_id`'s recorder, if it runs.
    pub(super) fn pid_of(&self, session_id: &str) -> Option<u32> {
        self.0.iter().find(|(_, id)| id == session_id).map(|(pid, _)| *pid)
    }

    /// The sessions whose recorders run.
    pub(super) fn session_ids(&self) -> impl Iterator<Item = String> + '_ {
        self.0.iter().map(|(_, id)| id.clone())
    }
}

pub(super) fn agent_record_cmdline_matches_session(args: &[String], session_id: &str) -> bool {
    args.windows(2).enumerate().any(|(index, pair)| {
        pair[0] == "agent"
            && pair[1] == "record"
            && cmdline_suffix_has_session_id(&args[index + 2..], session_id)
    })
}

pub(super) fn agent_record_out_file_for_session(
    args: &[String],
    session_id: &str,
) -> Option<PathBuf> {
    args.windows(2).enumerate().find_map(|(index, pair)| {
        if pair[0] != "agent" || pair[1] != "record" {
            return None;
        }
        let recorder_args = &args[index + 2..];
        if !cmdline_suffix_has_session_id(recorder_args, session_id) {
            return None;
        }
        recorder_out_file_arg(recorder_args)
    })
}

pub(super) fn agent_record_session_id_arg(args: &[String]) -> Option<String> {
    args.windows(2).enumerate().find_map(|(index, pair)| {
        if pair[0] != "agent" || pair[1] != "record" {
            return None;
        }
        recorder_session_id_arg(&args[index + 2..])
    })
}

fn recorder_out_file_arg(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "--out-file" {
            return iter.next().map(PathBuf::from);
        }
        if let Some(path) = arg.strip_prefix("--out-file=") {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn recorder_session_id_arg(args: &[String]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg == "--session-id" {
            return iter.next().filter(|value| safe_live_recorder_session_id(value)).cloned();
        }
        if let Some(value) = arg.strip_prefix("--session-id=") {
            if safe_live_recorder_session_id(value) {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn safe_live_recorder_session_id(session_id: &str) -> bool {
    !session_id.trim().is_empty() && !session_id.as_bytes().contains(&0)
}

fn cmdline_suffix_has_session_id(args: &[String], session_id: &str) -> bool {
    args.iter().enumerate().any(|(index, arg)| {
        if arg == "--session-id" {
            return args.get(index + 1).is_some_and(|value| value == session_id);
        }
        arg.strip_prefix("--session-id=").is_some_and(|value| value == session_id)
    })
}
