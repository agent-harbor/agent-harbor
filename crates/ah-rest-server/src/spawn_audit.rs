// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A source audit of the server's direct spawns: every `Command::new` in this
//! crate's non-test code either takes the server's secrets out of the child's
//! environment where it is built (`ah_core::server_secrets::scrub_tokio` or
//! `scrub_std`, or `env_clear()`) or is listed in [`UNSCRUBBED`] with the
//! reason. So a new spawn site, in the executor, a bridge or anywhere else in
//! the crate, cannot be added without either scrubbing it or saying why not.
//!
//! The per-site tests (`command_is_scrubbed`, and the ones that read a real
//! child's environment) prove each scrub works; this scan only proves that no
//! site was forgotten. Codetracer-pm Threat-Model.md C-AH-12.

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// How many lines after `Command::new` the scrub may be applied: the
    /// builder's own statement and its first configuration calls.
    const SCRUB_WINDOW: usize = 10;

    /// The spawn sites left unscrubbed, as (file under `src/`, enclosing
    /// function), each with its reason. Removing a reason's cause should remove
    /// its entry; the scan fails on an entry that no longer matches a site.
    const UNSCRUBBED: &[(&str, &str, &str)] = &[
        // Fixed host tools the server vouches for, run on paths it chose.
        (
            "agentharborfs_snapshots.rs",
            "macos_command_output_contains_macfuse",
            "a fixed macOS tool (kextstat, systemextensionsctl) listing extensions",
        ),
        (
            "agentharborfs_snapshots.rs",
            "unmount_import_path",
            "fusermount or umount of a mount this server created",
        ),
        (
            "resume_machinery.rs",
            "remount",
            "zfs on a dataset this server owns",
        ),
        (
            "resume_machinery.rs",
            "read_zfs_list_rows",
            "zfs list on a dataset this server owns",
        ),
        (
            "sandbox_jobs/process_backend.rs",
            "signal_group",
            "Windows taskkill of a job this server started",
        ),
        // Built by a helper whose caller scrubs it before spawning.
        (
            "plugin_host_supervisor.rs",
            "host_launcher_command",
            "the caller scrubs the returned command before it spawns the plugin host \
             (`the_plugin_host_inherits_no_server_secret`)",
        ),
        // Known gaps, owned by HS-M4 unit U7: agent-harbor issue
        // 2026-10-31-other-spawns-still-inherit-the-servers-secrets.org.
        (
            "agentharborfs_snapshots.rs",
            "git_diff",
            "Git in a session workspace (issue 2026-10-31, U7)",
        ),
        (
            "agentharborfs_snapshots.rs",
            "git_name_status",
            "Git in a session workspace (issue 2026-10-31, U7)",
        ),
        (
            "agentharborfs_snapshots.rs",
            "git_numstat",
            "Git in a session workspace (issue 2026-10-31, U7)",
        ),
        (
            "sub_session_workspace.rs",
            "read_head",
            "Git in a session workspace (issue 2026-10-31, U7)",
        ),
        (
            "switch_os_wiring.rs",
            "run_git",
            "Git in a session workspace (issue 2026-10-31, U7)",
        ),
        (
            "practice_resources/scopes.rs",
            "committed_file",
            "Git in a registered repository (issue 2026-10-31, U7)",
        ),
        (
            "mock_dependencies.rs",
            "provision_workspace",
            "the mock dependencies' `ah branch create` (issue 2026-10-31, U7)",
        ),
    ];

    fn sources(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read the crate's sources") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name != "tests") {
                    sources(&path, found);
                }
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && !path.to_string_lossy().ends_with("_tests.rs")
            {
                found.push(path);
            }
        }
    }

    /// The name of the function a line sits in: the nearest `fn` above it.
    fn enclosing_fn(lines: &[&str], at: usize) -> Option<String> {
        lines[..=at].iter().rev().find_map(|line| {
            let rest = line.trim_start();
            let rest = rest.strip_prefix("pub(crate) ").unwrap_or(rest);
            let rest = rest.strip_prefix("pub ").unwrap_or(rest);
            let rest = rest.strip_prefix("async ").unwrap_or(rest);
            let rest = rest.strip_prefix("fn ")?;
            let name: String =
                rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            (!name.is_empty()).then_some(name)
        })
    }

    #[test]
    fn every_server_spawn_is_scrubbed_or_explained() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        sources(&root, &mut files);
        let mut unexplained = Vec::new();
        let mut matched = vec![false; UNSCRUBBED.len()];
        let mut sites = 0usize;
        for file in &files {
            let relative = file
                .strip_prefix(&root)
                .expect("under src")
                .to_string_lossy()
                .replace('\\', "/");
            if relative == "spawn_audit.rs" {
                continue;
            }
            let text = std::fs::read_to_string(file).expect("read a source file");
            let lines: Vec<&str> = text.lines().collect();
            // Production code ends where the file's test module starts.
            let end = lines
                .iter()
                .position(|line| {
                    line.starts_with("#[cfg(test)]") || line.starts_with("#[cfg(all(test")
                })
                .unwrap_or(lines.len());
            for at in 0..end {
                let line = lines[at];
                if !line.contains("Command::new(") || line.trim_start().starts_with("//") {
                    continue;
                }
                sites += 1;
                let window = lines[at..(at + SCRUB_WINDOW).min(end)].join("\n");
                if ["scrub_tokio", "scrub_std", "env_clear()"]
                    .iter()
                    .any(|scrub| window.contains(scrub))
                {
                    continue;
                }
                let function = enclosing_fn(&lines, at).unwrap_or_default();
                match UNSCRUBBED.iter().position(|(f, name, _)| *f == relative && *name == function)
                {
                    Some(index) => matched[index] = true,
                    None => unexplained.push(format!("{relative}:{} in fn {function}", at + 1)),
                }
            }
        }
        assert!(
            sites > 20,
            "vacuity guard: the scan found the crate's spawn sites ({sites})"
        );
        assert!(
            unexplained.is_empty(),
            "scrub these spawns (ah_core::server_secrets) or list them in UNSCRUBBED with the \
             reason: {unexplained:#?}"
        );
        let stale: Vec<_> = UNSCRUBBED
            .iter()
            .zip(&matched)
            .filter(|(_, matched)| !**matched)
            .map(|((file, function, _), _)| format!("{file} fn {function}"))
            .collect();
        assert!(
            stale.is_empty(),
            "UNSCRUBBED entries that match no site: {stale:?}"
        );
    }
}
