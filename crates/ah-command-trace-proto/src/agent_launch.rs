// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which traced process is **the agent** (or the plumbing that launches it),
//! as opposed to a command the agent runs.
//!
//! The command-trace shim reports every process of a recorded session, and a
//! consumer that monitors the agent's *commands* (the live Anti-Halting
//! Monitor, `specs/Agent-Anti-Halting.md` § "Live command execution") has to
//! tell them apart from the processes Agent Harbor itself starts to run the
//! agent — `ah <agent> --no-record`, the `sh -c` wrapper that feeds a prompt
//! on stdin, the agent process. Telling them apart by their argument vectors
//! is guesswork, so every Agent Harbor launcher **names itself** on the
//! process it starts as the agent or as its launch wrapper: it sets
//! [`AGENT_LAUNCHED_BY_ENV`] to its own pid in that process's environment, and
//! a launch wrapper sets it to its own pid (`$$`) for the agent it runs.
//!
//! The marker is meaningful **only on the process whose parent it names**: the
//! environment is inherited, so every command the agent runs carries a copy,
//! but a copy names a process that is not its parent and is inert.
//! [`agent_launched_by`] reads it; a consumer compares it with the start's
//! `ppid`.

/// The environment variable an Agent Harbor launcher sets, to its own pid, on
/// the process it starts as the agent or as the agent's launch wrapper. See
/// the module documentation.
pub const AGENT_LAUNCHED_BY_ENV: &str = "AH_AGENT_LAUNCHED_BY";

/// The pid [`AGENT_LAUNCHED_BY_ENV`] names in `env` (`KEY=VALUE` entries, as a
/// [`crate::CommandStart`] carries them), if it is set to one.
#[must_use]
pub fn agent_launched_by(env: &[Vec<u8>]) -> Option<u32> {
    let prefix = format!("{AGENT_LAUNCHED_BY_ENV}=");
    env.iter().find_map(|entry| {
        let value = entry.strip_prefix(prefix.as_bytes())?;
        std::str::from_utf8(value)
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid != 0)
    })
}

/// Whether a process started with `env` under parent `ppid` was launched by
/// Agent Harbor as the agent (or its launch wrapper): the marker names its
/// parent.
#[must_use]
pub fn is_launched_agent(env: &[Vec<u8>], ppid: u32) -> bool {
    ppid != 0 && agent_launched_by(env) == Some(ppid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(entries: &[&str]) -> Vec<Vec<u8>> {
        entries.iter().map(|entry| entry.as_bytes().to_vec()).collect()
    }

    /// The marker counts only on the process whose parent it names: an
    /// inherited copy in a grandchild is inert, a malformed or zero value is
    /// no marker.
    #[test]
    fn the_marker_names_the_parent_of_the_launched_process() {
        let marked = env(&["PATH=/bin", "AH_AGENT_LAUNCHED_BY=4321"]);
        assert_eq!(agent_launched_by(&marked), Some(4321));
        assert!(is_launched_agent(&marked, 4321));
        assert!(
            !is_launched_agent(&marked, 5000),
            "an inherited copy names another process"
        );
        assert!(!is_launched_agent(&env(&["AH_AGENT_LAUNCHED_BY=0"]), 0));
        assert_eq!(agent_launched_by(&env(&["AH_AGENT_LAUNCHED_BY=x"])), None);
        assert_eq!(
            agent_launched_by(&env(&["XAH_AGENT_LAUNCHED_BY=4321"])),
            None
        );
        assert_eq!(agent_launched_by(&env(&[])), None);
    }
}
