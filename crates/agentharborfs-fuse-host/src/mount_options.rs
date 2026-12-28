// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The options every AgentHarborFS FUSE mount has. Mounts are made
//! `nosuid,nodev`.

use fuser::MountOption;

/// The options to start each mount's list with.
pub fn base_mount_options() -> Vec<MountOption> {
    vec![
        MountOption::FSName("agentharborfs".to_string()),
        MountOption::Subtype("agentharborfs".to_string()),
        MountOption::NoSuid,
        MountOption::NoDev,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mounts_are_made_nosuid_and_nodev() {
        let options = base_mount_options();
        for wanted in [MountOption::NoSuid, MountOption::NoDev] {
            assert!(options.contains(&wanted), "{wanted:?} missing: {options:?}");
        }
        for unwanted in [MountOption::Suid, MountOption::Dev] {
            assert!(!options.contains(&unwanted), "{unwanted:?} in {options:?}");
        }
    }

    /// Every mount of this crate starts from the list, and none names an option
    /// that lifts one of the two.
    #[test]
    fn every_mount_starts_from_the_list() {
        for source in [include_str!("main.rs"), include_str!("branch_view.rs")] {
            assert!(source.contains("base_mount_options()"));
            for lifted in [
                "MountOption::Suid",
                "MountOption::Dev,",
                "MountOption::Dev)",
            ] {
                assert!(!source.contains(lifted), "{lifted}");
            }
        }
    }
}
