// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What every Manager mechanism is handed for one spawn
//! (`specs/Manager-Agent.md` § The seed: fixed order, append-only, "how a
//! mechanism gets its seed").
//!
//! The mechanism that makes a Manager session is chosen per agent (operator
//! decision, 2026-11-14), but the prefix each must produce is the same: the
//! seed (parts 2 to 6), then the event part (part 7). Both are built here,
//! once per spawn, so no mechanism renders the journal its own way. A
//! mechanism only decides how its session comes to hold the seed: given it
//! whole, forked from a session holding part of it, or fed by the proxy.
//! The seed's [`crate::seed::JournalPlan`] tells one that keeps a baseline
//! when a rolling restart started the prefix over.
//!
//! Reading the workspace runs `git` synchronously; an async caller runs
//! [`ManagerContextSource::spawn`] on a blocking thread.

use std::path::PathBuf;

use ah_config_types::manager::ManagerContextConfig;

use crate::seed::{JournalWindow, Seed, build_seed, render_uncommitted};
use crate::seed_source::{SeedSourceError, read_seed_source, read_standing_state};

/// Where a Manager's sessions are seeded from: its workspace root
/// repository, the paths of its context there, the shared role prompt, and
/// its rolling-restart window.
#[derive(Debug, Clone)]
pub struct ManagerContextSource {
    /// The workspace root repository's checkout.
    pub root: PathBuf,
    /// The Manager context's paths in it (`[manager_agent.context]`).
    pub context: ManagerContextConfig,
    /// The shared Manager role prompt (`ah-lib/agents/Manager-Agent.md`),
    /// the seed's part 2.
    pub role_prompt: String,
    /// `manager-journal-window-tokens` and `manager-journal-retain-tokens`.
    pub window: JournalWindow,
}

/// One spawn as a mechanism is handed it: the seed, the shared prefix every
/// spawn until the next reset starts with, and the event part after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagerSpawn {
    /// Parts 2 to 6, with the plan they were rendered by.
    pub seed: Seed,
    /// Part 7: the standing state, the uncommitted work, then the event.
    pub event_part: String,
}

impl ManagerSpawn {
    /// The whole prompt after the agent's own system prompt and tools: the
    /// seed, then the event part.
    pub fn prompt(&self) -> String {
        format!("{}{}", self.seed.text, self.event_part)
    }
}

impl ManagerContextSource {
    /// Reads the workspace as it is now and builds the spawn for `event`.
    ///
    /// `event` is the event's own prompt. An evaluation prompt starts with
    /// the shared role prompt and a blank line (the assembler's shared
    /// prefix); the seed already holds the role prompt, so that start is
    /// dropped. Any other prompt is kept whole.
    pub fn spawn(&self, event: &str) -> Result<ManagerSpawn, SeedSourceError> {
        let source = read_seed_source(&self.root, &self.context, self.role_prompt.clone())?;
        let standing_state = read_standing_state(&self.root, &self.context)?;
        let event = match event
            .strip_prefix(self.role_prompt.as_str())
            .and_then(|rest| rest.strip_prefix("\n\n"))
        {
            Some(rest) => rest,
            None => {
                // Every assembled prompt starts with the role prompt, so a
                // mismatch means the seed's and the assembler's role prompts
                // differ (another ah-lib, an edited template): the session
                // then reads two role prompts.
                tracing::warn!(
                    "the Manager's event prompt does not start with the seed's role prompt; \
                     it is kept whole"
                );
                event
            }
        };
        Ok(ManagerSpawn {
            seed: build_seed(&source, self.window),
            event_part: render_event_part(
                standing_state.as_deref(),
                &render_uncommitted(&source),
                event,
            ),
        })
    }
}

/// The event part (part 7): the standing state under its own heading when
/// there is one, then `uncommitted` (as [`render_uncommitted`] renders it),
/// then the event's prompt.
pub fn render_event_part(standing_state: Option<&str>, uncommitted: &str, event: &str) -> String {
    let mut out = String::new();
    if let Some(state) = standing_state {
        out.push_str("# Standing state\n\n");
        out.push_str(state.trim_end());
        out.push_str("\n\n");
    }
    out.push_str(uncommitted);
    out.push_str(event);
    out
}
