// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A stand-in Claude Code's transcript, written where and as Claude Code
//! writes it, for tests whose agent is a script that writes none itself.
//!
//! The recorder's session watcher follows the transcript it finds there, so
//! its lines reach the runner's task ledger as Claude Code's would, and the
//! watcher lists the session in the ledger of recorded native sessions. The
//! task ledger's classes are known only while the watcher follows the agent's
//! main transcript (`specs/Session-Activity-States.md` rule T0), so a runner
//! whose agent writes no transcript never reaches a checkpoint.
//!
//! The stand-in agent reports the config directory the launcher gave it and
//! its working directory, one per line, in `claude-dirs.txt` of its directory.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Writes a Claude Code transcript as Claude Code writes it: a new
/// `<session>.jsonl` in the project directory of the agent's working
/// directory, under its config directory, with the lines `ClaudeTranscript`
/// renders (the shapes the task ledger reads; the session-state scenarios use
/// the same renderer).
pub struct TranscriptWriter {
    pub path: PathBuf,
    pub session_id: String,
    cwd: String,
    lines: ah_scenario_format::session_state::ClaudeTranscript,
    parent: Option<String>,
}

impl TranscriptWriter {
    /// The transcript of a new session of the agent whose directory is
    /// `agent_dir`.
    pub fn new(agent_dir: &Path) -> Self {
        Self::for_session(agent_dir, uuid::Uuid::new_v4().to_string())
    }

    /// The transcript of session `session_id` of the agent whose directory is
    /// `agent_dir`, created empty.
    pub fn for_session(agent_dir: &Path, session_id: String) -> Self {
        let dirs = std::fs::read_to_string(agent_dir.join("claude-dirs.txt"))
            .expect("the agent reports its config directory and working directory");
        let (config, cwd) = dirs.split_once('\n').expect("two lines");
        let project = Path::new(config).join("projects").join(
            ah_agents::claude_code::session_store::claude_project_dir_for_cwd(Path::new(cwd)),
        );
        std::fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{session_id}.jsonl"));
        std::fs::File::create(&path).unwrap();
        Self {
            path,
            session_id,
            cwd: cwd.to_owned(),
            lines: Default::default(),
            parent: None,
        }
    }

    pub fn append(&mut self, entry: ah_scenario_format::session_state::TranscriptEntry) {
        use std::io::Write as _;
        let now_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        let mut file = std::fs::OpenOptions::new().append(true).open(&self.path).unwrap();
        for mut line in self.lines.lines(&entry, None, now_ms) {
            let uuid = uuid::Uuid::new_v4().to_string();
            line["sessionId"] = self.session_id.clone().into();
            line["cwd"] = self.cwd.clone().into();
            line["uuid"] = uuid.clone().into();
            line["parentUuid"] = self.parent.replace(uuid).into();
            writeln!(file, "{line}").unwrap();
        }
    }

    /// The agent's turn begins: it writes its prompt, as Claude Code does when
    /// a turn starts. Then waits, at most `patience`, until the recorder's
    /// watcher follows this transcript: it lists the session in the ledger of
    /// recorded native sessions under `ah_home`.
    pub fn agent_writes_its_prompt(&mut self, ah_home: &Path, patience: Duration) {
        self.append(
            ah_scenario_format::session_state::TranscriptEntry::UserPrompt {
                origin: "human".into(),
            },
        );
        let ledger = ah_home.join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME);
        let deadline = Instant::now() + patience;
        while !std::fs::read_to_string(&ledger).unwrap_or_default().contains(&self.session_id) {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for the watcher to follow the agent's transcript {}",
                self.path.display()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}
