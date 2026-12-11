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
//! site was forgotten.

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    /// How many lines after `Command::new` the scrub may be applied: the
    /// builder's own statement and its first configuration calls.
    const SCRUB_WINDOW: usize = 10;

    /// The files outside this crate that hold spawn sites a running server
    /// reaches in practice, each found by an end-to-end dispatch test's exec trace
    /// (every exec of the server's tree with its environment) or beside one,
    /// as paths under `crates/`.
    /// They are audited as this crate's sources are. The other crates the
    /// server links hold about 400 more unscrubbed spawns. On Linux an `ah`
    /// daemon inherits nothing to them, because it takes its secrets out of its
    /// environment at start-up (`server_secrets::take_at_server_start`, issue
    /// 2026-10-31-other-spawns-still-inherit-the-servers-secrets.org); this audit
    /// stays as the second line, and the only one on other platforms.
    const AUDITED_FILES: &[&str] = &[
        "ah-badge-attribution/src/git.rs",
        "ah-fs-snapshots/src/btrfs.rs",
        "ah-core/src/agent_binary.rs",
        "ah-core/src/acp_probing.rs",
        "ah-agents/src/installed_version.rs",
        "ah-agents/src/agent_init.rs",
        "ah-agents/src/binary_resolver.rs",
        // The Manager's ACP agent (`ah agent start`), launched from a
        // configuration's removals rather than a scrub where it is built.
        "ah-agents/src/agent_fork/acp_host.rs",
    ];

    /// The spawn sites left unscrubbed, as (file under `src/`, enclosing
    /// function), each with its reason. Removing a reason's cause should remove
    /// its entry; the scan fails on an entry that no longer matches a site.
    const UNSCRUBBED: &[(&str, &str, &str)] = &[
        // An agent launch builder in a file outside this crate the audit reads
        // (AUDITED_FILES): it returns an unscrubbed `Command` because an agent
        // launched by `ah` from a person's shell keeps that shell's environment;
        // where a server runs it, its callers scrub: the `--version` probes in
        // `bounded_probe_output`, and a session's launch, which the managed
        // launch builds from a scrubbed environment.
        (
            "ah-agents/src/binary_resolver.rs",
            "agent_command",
            "an agent launch builder; its server-run callers scrub (see above)",
        ),
        // A launcher that builds its command from a configuration
        // (`AcpHostConfig::env_remove`): the server's caller, the Manager's
        // `AhAgentStartStarter::host_config`, fills the removals with the
        // allow-list's and the scrub's (`allow_list_removals`).
        (
            "ah-agents/src/agent_fork/acp_host.rs",
            "start",
            "its server-run caller fills env_remove with allow_list_removals \
             (`the_managers_agent_gets_only_the_allow_listed_environment`)",
        ),
        // Fixed host tools the server vouches for, run on paths it chose.
        (
            "ah-rest-server/src/agentharborfs_snapshots.rs",
            "macos_command_output_contains_macfuse",
            "a fixed macOS tool (kextstat, systemextensionsctl) listing extensions",
        ),
        (
            "ah-rest-server/src/agentharborfs_snapshots.rs",
            "unmount_import_path",
            "fusermount or umount of a mount this server created",
        ),
        (
            "ah-rest-server/src/resume_machinery.rs",
            "remount",
            "zfs on a dataset this server owns",
        ),
        (
            "ah-rest-server/src/resume_machinery.rs",
            "read_zfs_list_rows",
            "zfs list on a dataset this server owns",
        ),
        (
            "ah-rest-server/src/sandbox_jobs/process_backend.rs",
            "signal_group",
            "Windows taskkill of a job this server started",
        ),
        // Built by a helper whose caller scrubs it before spawning.
        (
            "ah-rest-server/src/plugin_host_supervisor.rs",
            "host_launcher_command",
            "the caller scrubs the returned command before it spawns the plugin host \
             (`the_plugin_host_inherits_no_server_secret`)",
        ),
        // Not scrubbed here; on Linux the daemon's start-up removal covers them
        // (agent-harbor issue
        // 2026-10-31-other-spawns-still-inherit-the-servers-secrets.org).
        (
            "ah-rest-server/src/agentharborfs_snapshots.rs",
            "git_diff",
            "Git in a session workspace (issue 2026-10-31)",
        ),
        (
            "ah-rest-server/src/agentharborfs_snapshots.rs",
            "git_name_status",
            "Git in a session workspace (issue 2026-10-31)",
        ),
        (
            "ah-rest-server/src/agentharborfs_snapshots.rs",
            "git_numstat",
            "Git in a session workspace (issue 2026-10-31)",
        ),
        (
            "ah-rest-server/src/sub_session_workspace.rs",
            "read_head",
            "Git in a session workspace (issue 2026-10-31)",
        ),
        (
            "ah-rest-server/src/switch_os_wiring.rs",
            "run_git",
            "Git in a session workspace (issue 2026-10-31)",
        ),
        (
            "ah-rest-server/src/practice_resources/scopes.rs",
            "committed_file",
            "Git in a registered repository (issue 2026-10-31)",
        ),
        (
            "ah-rest-server/src/mock_dependencies.rs",
            "provision_workspace",
            "the mock dependencies' `ah branch create` (issue 2026-10-31)",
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

    /// The lines of the items marked `#[cfg(test)]` (or `#[cfg(all(test, ...))]`):
    /// the attribute, any attributes after it, and the item or statement it
    /// marks, through its closing brace or its `;`. Only those are test code:
    /// production code may follow a test-only item (a `thread_local!` or a
    /// counter above a function, as in session_git.rs), so the scan must not
    /// stop at the first such attribute.
    fn test_only_lines(lines: &[&str]) -> Vec<bool> {
        let mut test_only = vec![false; lines.len()];
        let mut at = 0;
        while at < lines.len() {
            let start = lines[at].trim_start();
            if !(start.starts_with("#[cfg(test)]") || start.starts_with("#[cfg(all(test")) {
                at += 1;
                continue;
            }
            // The attribute alone on its line, or the item after it on the same line.
            let rest_of_line =
                start.split_once(")]").map_or("", |(_, rest)| rest.trim_start()).to_string();
            let mut depth = 0i64;
            let mut opened = false;
            let mut end = at;
            let mut first = true;
            loop {
                let code = if first && !rest_of_line.is_empty() {
                    rest_of_line.clone()
                } else if first {
                    String::new()
                } else {
                    code_of(lines[end])
                };
                let attribute_only = !first && code.trim_start().starts_with("#[");
                first = false;
                if !attribute_only {
                    for c in code.chars() {
                        match c {
                            '{' => {
                                depth += 1;
                                opened = true;
                            }
                            '}' => depth -= 1,
                            _ => {}
                        }
                    }
                    let finished = if opened {
                        depth <= 0
                    } else {
                        code.trim_end().ends_with(';')
                    };
                    if finished && !code.trim().is_empty() {
                        break;
                    }
                }
                if end + 1 >= lines.len() {
                    break;
                }
                end += 1;
            }
            for flag in &mut test_only[at..=end] {
                *flag = true;
            }
            at = end + 1;
        }
        test_only
    }

    /// A line without its string and character literals and its `//` comment,
    /// so the braces counted are the code's.
    fn code_of(line: &str) -> String {
        let mut code = String::new();
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    while let Some(inner) = chars.next() {
                        match inner {
                            '\\' => {
                                chars.next();
                            }
                            '"' => break,
                            _ => {}
                        }
                    }
                }
                '\'' if chars.clone().nth(1) == Some('\'') || chars.peek() == Some(&'\\') => {
                    // A character literal, such as '{' or an escaped quote; a lifetime has no closing quote.
                    while let Some(inner) = chars.next() {
                        if inner == '\\' {
                            chars.next();
                        } else if inner == '\'' {
                            break;
                        }
                    }
                }
                '/' if chars.peek() == Some(&'/') => break,
                _ => code.push(c),
            }
        }
        code
    }

    fn is_scrub(line: &str) -> bool {
        ["scrub_tokio", "scrub_std", "allow_list_std", "env_clear()"]
            .iter()
            .any(|scrub| line.contains(scrub))
    }

    /// Whether the `Command::new` at `at` is in a builder function that
    /// returns a `Command` (`-> Command`, `std::process::Command`,
    /// `tokio::process::Command`) and scrubs within its own body, so what
    /// leaves the function is scrubbed however long the builder is (a
    /// `probe_command`, `session_git::command`). A builder that does not scrub
    /// stays a site to scrub or explain; a function that only spawns is not a
    /// builder, and its scrub must be within the window.
    fn returns_a_scrubbed_command(lines: &[&str], test_only: &[bool], at: usize) -> bool {
        let Some(start) = (0..=at).rev().find(|&i| is_fn_line(lines[i])) else {
            return false;
        };
        // The signature runs to the line that opens the body.
        let Some(open) = (start..lines.len()).find(|&i| code_of(lines[i]).contains('{')) else {
            return false;
        };
        let signature: String =
            (start..=open).map(|i| code_of(lines[i])).collect::<Vec<_>>().join(" ");
        let signature = signature.split('{').next().unwrap_or_default();
        let returns_command = signature
            .split("->")
            .nth(1)
            .map(|ret| ret.split(" where ").next().unwrap_or_default().trim())
            .is_some_and(|ret| {
                matches!(
                    ret,
                    "Command" | "std::process::Command" | "tokio::process::Command"
                )
            });
        if !returns_command {
            return false;
        }
        // The body: from the opening brace to the one that closes it.
        let mut depth = 0i64;
        let mut end = open;
        for (i, line) in lines.iter().enumerate().skip(open) {
            for c in code_of(line).chars() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    _ => {}
                }
            }
            end = i;
            if depth <= 0 {
                break;
            }
        }
        (open..=end).any(|i| !test_only[i] && is_scrub(lines[i]))
    }

    /// Whether a line declares a function.
    fn is_fn_line(line: &str) -> bool {
        let rest = line.trim_start();
        let rest = rest.strip_prefix("pub(crate) ").unwrap_or(rest);
        let rest = rest.strip_prefix("pub(super) ").unwrap_or(rest);
        let rest = rest.strip_prefix("pub ").unwrap_or(rest);
        let rest = rest.strip_prefix("async ").unwrap_or(rest);
        rest.starts_with("fn ")
    }

    /// Every `Command::new` of a file's production code that no scrub follows
    /// within [`SCRUB_WINDOW`] lines, as (line number, enclosing function), and
    /// how many production spawn sites the file has.
    fn unscrubbed_sites(text: &str) -> (usize, Vec<(usize, String)>) {
        let lines: Vec<&str> = text.lines().collect();
        let test_only = test_only_lines(&lines);
        let mut sites = 0usize;
        let mut found = Vec::new();
        for (at, line) in lines.iter().enumerate() {
            if test_only[at]
                || !line.contains("Command::new(")
                || line.trim_start().starts_with("//")
            {
                continue;
            }
            sites += 1;
            let window: Vec<&str> = (at..(at + SCRUB_WINDOW).min(lines.len()))
                .filter(|&i| !test_only[i])
                .map(|i| lines[i])
                .collect();
            if window.iter().any(|line| is_scrub(line))
                || returns_a_scrubbed_command(&lines, &test_only, at)
            {
                continue;
            }
            found.push((at + 1, enclosing_fn(&lines, at).unwrap_or_default()));
        }
        (sites, found)
    }

    /// The scan reads past a test-only item to the production code after it,
    /// and still skips the test module and test-only statements.
    #[test]
    fn a_spawn_after_a_test_only_item_is_still_audited() {
        let text = r#"
#[cfg(test)]
thread_local! { static COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
static LOG: &str = "{";

fn scrubbed() {
    let mut child = std::process::Command::new("git");
    ah_core::server_secrets::scrub_std(&mut child);
}

fn production() {
    #[cfg(test)]
    COUNT.with(|count| count.set(count.get() + 1));
    let child = std::process::Command::new("git");
}

#[cfg(test)]
mod tests {
    fn helper() {
        let child = std::process::Command::new("git");
    }
}
"#;
        let (sites, found) = unscrubbed_sites(text);
        assert_eq!(
            2, sites,
            "the production spawns, and none of the test module's"
        );
        assert_eq!(vec![(15, "production".to_string())], found);
    }

    /// A builder that returns a `Command` and scrubs it before it leaves the
    /// function is recognised however far below `Command::new` the scrub is;
    /// a builder that forgets to scrub, and a function that only spawns and
    /// scrubs beyond the window, stay sites to scrub or explain.
    #[test]
    fn a_builder_that_scrubs_what_it_returns_is_recognised() {
        let text = r#"
fn scrubbed_builder() -> Command {
    let mut command = Command::new("git");
FILLER
    ah_core::server_secrets::scrub_std(&mut command);
    command
}

fn forgetful_builder() -> std::process::Command {
    let mut command = std::process::Command::new("git");
FILLER
    command
}

fn spawner() {
    let mut command = std::process::Command::new("git");
FILLER
    ah_core::server_secrets::scrub_std(&mut command);
    let _ = command.status();
}
"#
        .replace("FILLER", FILLER);
        let (sites, found) = unscrubbed_sites(&text);
        assert_eq!(3, sites);
        let functions: Vec<&str> = found.iter().map(|(_, function)| function.as_str()).collect();
        assert_eq!(vec!["forgetful_builder", "spawner"], functions);
    }

    /// The workspace crates `ah-rest-server` links (its normal dependencies,
    /// followed through path and workspace path dependencies), as directories.
    fn linked_crates(crates: &Path) -> Vec<PathBuf> {
        let workspace = crates.parent().expect("the workspace root");
        let root: toml::Value = toml::from_str(
            &std::fs::read_to_string(workspace.join("Cargo.toml")).expect("the workspace manifest"),
        )
        .expect("parse the workspace manifest");
        let workspace_paths = root
            .get("workspace")
            .and_then(|w| w.get("dependencies"))
            .and_then(|d| d.as_table())
            .cloned()
            .unwrap_or_default();
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut pending = vec![crates.join("ah-rest-server")];
        while let Some(dir) = pending.pop() {
            if seen.contains(&dir) {
                continue;
            }
            let manifest: toml::Value = toml::from_str(
                &std::fs::read_to_string(dir.join("Cargo.toml")).expect("a crate manifest"),
            )
            .expect("parse a crate manifest");
            let mut tables = vec![manifest.get("dependencies").cloned()];
            if let Some(targets) = manifest.get("target").and_then(|t| t.as_table()) {
                tables.extend(targets.values().map(|t| t.get("dependencies").cloned()));
            }
            for table in tables.into_iter().flatten() {
                for (name, spec) in table.as_table().into_iter().flatten() {
                    let real = spec.get("package").and_then(|p| p.as_str()).unwrap_or(name);
                    let path = if spec.get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                        workspace_paths
                            .get(real)
                            .or_else(|| workspace_paths.get(name))
                            .and_then(|w| w.get("path"))
                            .and_then(|p| p.as_str())
                            .map(|p| workspace.join(p))
                    } else {
                        spec.get("path").and_then(|p| p.as_str()).map(|p| dir.join(p))
                    };
                    if let Some(path) = path.filter(|p| p.join("Cargo.toml").is_file()) {
                        pending.push(path.canonicalize().expect("a crate directory"));
                    }
                }
            }
            seen.push(dir);
        }
        seen
    }

    /// The inventory of the spawns only the start-up removal covers (agent-harbor issue
    /// 2026-10-31-other-spawns-still-inherit-the-servers-secrets.org): every
    /// production `Command::new` in the crates `ah-rest-server` links that this
    /// audit's rules would flag, counted per crate. Not a gate: run it with
    /// `just test-rust-package ah-rest-server --lib --run-ignored only -E
    /// 'test(inventory_of_unscrubbed_spawns_in_linked_crates)' --no-capture`.
    #[test]
    #[ignore = "an inventory, not a gate"]
    fn inventory_of_unscrubbed_spawns_in_linked_crates() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/")
            .canonicalize()
            .expect("crates/");
        let linked = linked_crates(&crates);
        let mut counts: Vec<(usize, String)> = Vec::new();
        for dir in &linked {
            let mut files = Vec::new();
            if dir.join("src").is_dir() {
                sources(&dir.join("src"), &mut files);
            }
            let mut count = 0usize;
            for file in files {
                let text = std::fs::read_to_string(&file).expect("read a source file");
                count += unscrubbed_sites(&text).1.len();
            }
            if count > 0 {
                counts.push((
                    count,
                    dir.file_name().unwrap().to_string_lossy().into_owned(),
                ));
            }
        }
        counts.sort_by(|a, b| b.cmp(a));
        let total: usize = counts.iter().map(|(count, _)| count).sum();
        // The report is the test's output (`--no-capture`), through `Write`
        // rather than `println!`, which the workspace's lints disallow.
        use std::io::Write as _;
        let mut out = std::io::stdout().lock();
        writeln!(
            out,
            "{total} unscrubbed production spawn sites in {} of {} linked crates",
            counts.len(),
            linked.len()
        )
        .expect("write the inventory");
        for (count, name) in &counts {
            writeln!(out, "{count:5} {name}").expect("write the inventory");
        }
        assert!(
            linked.len() > 10,
            "vacuity: the dependency walk found the linked crates"
        );
    }

    const FILLER: &str = "    command.arg(\"--step-0\");\n    command.arg(\"--step-1\");\n    command.arg(\"--step-2\");\n    command.arg(\"--step-3\");\n    command.arg(\"--step-4\");\n    command.arg(\"--step-5\");\n    command.arg(\"--step-6\");\n    command.arg(\"--step-7\");\n    command.arg(\"--step-8\");\n    command.arg(\"--step-9\");\n    command.arg(\"--step-10\");\n    command.arg(\"--step-11\");";

    #[test]
    fn every_server_spawn_is_scrubbed_or_explained() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates/").to_path_buf();
        let mut files = Vec::new();
        sources(&crates.join("ah-rest-server/src"), &mut files);
        for audited in AUDITED_FILES {
            let file = crates.join(audited);
            assert!(file.is_file(), "an audited file is gone: {audited}");
            files.push(file);
        }
        let mut unexplained = Vec::new();
        let mut matched = vec![false; UNSCRUBBED.len()];
        let mut sites = 0usize;
        for file in &files {
            let relative = file
                .strip_prefix(&crates)
                .expect("under crates/")
                .to_string_lossy()
                .replace('\\', "/");
            if relative == "ah-rest-server/src/spawn_audit.rs" {
                continue;
            }
            let text = std::fs::read_to_string(file).expect("read a source file");
            let (file_sites, found) = unscrubbed_sites(&text);
            sites += file_sites;
            for (line, function) in found {
                match UNSCRUBBED.iter().position(|(f, name, _)| *f == relative && *name == function)
                {
                    Some(index) => matched[index] = true,
                    None => unexplained.push(format!("{relative}:{line} in fn {function}")),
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
