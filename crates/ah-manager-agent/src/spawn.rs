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

use std::collections::BTreeSet;
use std::path::PathBuf;

use ah_config_types::manager::ManagerContextConfig;

use crate::seed::{
    JournalItem, JournalWindow, Seed, SeedScope, SeedSource, build_scoped_seed,
    render_scoped_uncommitted,
};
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
    /// Part 7: the standing state, the uncommitted work, then the event and
    /// the journal duty ([`JOURNAL_DUTY`]).
    pub event_part: String,
    /// The paths of the journal entries the seed and the event part hold,
    /// committed or not: what a session made from this spawn knows of the
    /// journal. An entry outside it was written after the spawn was read
    /// (`specs/Manager-Agent.md` § Event forks and their lifetime, "A fork
    /// whose journal has moved on is retired").
    pub entries: BTreeSet<String>,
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
    ///
    /// The seed is the fleet scope's, holding every entry: what
    /// [`Self::spawn_scoped`] builds for [`SeedScope::Fleet`].
    pub fn spawn(&self, event: &str) -> Result<ManagerSpawn, SeedSourceError> {
        self.spawn_scoped(event, &SeedScope::Fleet)
    }

    /// [`Self::spawn`] for a manager of `scope` (`specs/Manager-Agent.md`
    /// `FM-AREQ23`; § The seed, "Scoped seeds" and "What a focused scope
    /// admits"): the seed holds the committed entries `scope` admits, and
    /// the event part the uncommitted entries it admits, with every edit
    /// ([`render_scoped_uncommitted`]). [`ManagerSpawn::entries`] still
    /// lists every entry read, so a fork whose journal moved on, in any
    /// scope, is retired as `FM-AREQ25` says.
    pub fn spawn_scoped(
        &self,
        event: &str,
        scope: &SeedScope,
    ) -> Result<ManagerSpawn, SeedSourceError> {
        let source = read_seed_source(&self.root, &self.context, self.role_prompt.clone())?;
        let standing_state = read_standing_state(&self.root, &self.context)?;
        let event = self.event_prompt(event);
        Ok(ManagerSpawn {
            seed: build_scoped_seed(&source, self.window, scope)?,
            event_part: render_event_part(
                standing_state.as_deref(),
                &render_scoped_uncommitted(&source, scope)?,
                event,
            ),
            entries: entry_paths(&source),
        })
    }

    /// The paths of the journal entries in the workspace now, committed or
    /// not, as [`ManagerSpawn::entries`] lists them.
    pub fn entries(&self) -> Result<BTreeSet<String>, SeedSourceError> {
        let source = read_seed_source(&self.root, &self.context, self.role_prompt.clone())?;
        Ok(entry_paths(&source))
    }

    /// The prompt a session that already holds the seed is given for a
    /// further event (a live event fork's next turn): the event's own
    /// prompt, without the role prompt the session already holds, then the
    /// journal duty.
    pub fn later_event(&self, event: &str) -> String {
        format!("{}{JOURNAL_DUTY}", self.event_prompt(event))
    }

    /// `event` without the shared role prompt it starts with (see
    /// [`Self::spawn`]).
    fn event_prompt<'a>(&self, event: &'a str) -> &'a str {
        match event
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
        }
    }
}

/// The journal duty every event's prompt ends with, the first a session is
/// given and each later one (`specs/Manager-Agent.md` FM-AREQ25, FM-AREQ26):
/// a session may be ended after any turn, so what it learnt reaches the next
/// one only through the journal.
pub const JOURNAL_DUTY: &str = "\n\nBefore you end this turn, record its outcome in the Manager \
Journal: at most one or a few short entries (2-6 lines each, naming the files, commits, \
milestones, issues and sessions where the details are). Your session may be ended after any \
turn, and the next Manager session knows only what the journal holds.\n";

/// The paths of the journal entries `source` holds, committed or not.
fn entry_paths(source: &SeedSource) -> BTreeSet<String> {
    source
        .journal
        .iter()
        .chain(&source.uncommitted)
        .filter_map(|item| match item {
            JournalItem::Entry(file) => Some(file.path.clone()),
            JournalItem::Delta(_) => None,
        })
        .collect()
}

/// The event part (part 7): the standing state under its own heading when
/// there is one, then `uncommitted` (as [`crate::seed::render_uncommitted`]
/// or [`render_scoped_uncommitted`] renders it),
/// then the event's prompt, then the journal duty ([`JOURNAL_DUTY`]).
pub fn render_event_part(standing_state: Option<&str>, uncommitted: &str, event: &str) -> String {
    let mut out = String::new();
    if let Some(state) = standing_state {
        out.push_str("# Standing state\n\n");
        out.push_str(state.trim_end());
        out.push_str("\n\n");
    }
    out.push_str(uncommitted);
    out.push_str(event);
    out.push_str(JOURNAL_DUTY);
    out
}
