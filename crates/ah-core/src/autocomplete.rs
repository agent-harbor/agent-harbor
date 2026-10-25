// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared autocomplete primitives used by local and REST-facing UIs.
//!
//! The helpers here intentionally perform bounded enumeration only: path
//! completion lists immediate children of one directory, and command completion
//! scans the current `PATH` without invoking user shell startup files.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use ah_rest_api_contract::{AutocompleteCommand, AutocompletePath};

const DEFAULT_COMMAND_SUBCOMMANDS: &[(&[&str], &[&str])] = &[
    (
        &["git"],
        &[
            "add", "commit", "checkout", "status", "push", "pull", "fetch", "remote",
        ],
    ),
    (
        &["git", "remote"],
        &["add", "rename", "remove", "set-url", "show", "prune"],
    ),
    (
        &["cargo"],
        &["build", "check", "test", "run", "fmt", "clippy"],
    ),
    (&["npm"], &["install", "run", "test", "start"]),
    (&["yarn"], &["install", "run", "test", "start"]),
    (&["pnpm"], &["install", "run", "test", "start"]),
    (&["docker"], &["build", "run", "pull", "push", "compose"]),
    (
        &["docker", "compose"],
        &["build", "up", "down", "logs", "ps"],
    ),
];

/// Complete filesystem paths for REST/TUI autocomplete.
///
/// `query` accepts absolute paths, `~`-prefixed paths, or a path relative to
/// `current_path`. If `current_path` is absent and the query is relative on Unix,
/// the query is interpreted as being typed after the `/` trigger.
pub fn complete_filesystem_paths(
    query: &str,
    current_path: Option<&Path>,
    include_hidden: bool,
    limit: usize,
) -> Vec<AutocompletePath> {
    if limit == 0 {
        return Vec::new();
    }

    let query_is_empty = query.trim().is_empty();
    let Some(prefix) = completion_prefix(query, current_path) else {
        return Vec::new();
    };

    let (dir, segment_prefix) = if query_is_empty && current_path.is_some() {
        (prefix, String::new())
    } else {
        split_dir_and_segment(&prefix)
    };
    if dir.as_os_str().is_empty() {
        return Vec::new();
    }

    let segment_prefix_lower = segment_prefix.to_ascii_lowercase();
    let show_hidden = include_hidden || segment_prefix.starts_with('.');
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let basename = file_name.to_string_lossy();
        if basename.is_empty() {
            continue;
        }
        if !show_hidden && basename.starts_with('.') {
            continue;
        }

        let basename_lower = basename.to_ascii_lowercase();
        if !segment_prefix_lower.is_empty() && !basename_lower.starts_with(&segment_prefix_lower) {
            continue;
        }

        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(_) => continue,
        };
        let entry_type = if file_type.is_dir() {
            "directory"
        } else {
            "file"
        };
        let mut path = entry.path().to_string_lossy().replace('\\', "/");
        if file_type.is_dir() && !path.ends_with('/') {
            path.push('/');
        }

        candidates.push(AutocompletePath {
            path,
            entry_type: entry_type.to_string(),
            basename: basename.to_string(),
            relevance_score: prefix_relevance(&basename_lower, &segment_prefix_lower),
        });
    }

    candidates.sort_by(|a, b| {
        let a_is_dir = a.entry_type == "directory";
        let b_is_dir = b.entry_type == "directory";
        b_is_dir
            .cmp(&a_is_dir)
            .then_with(|| {
                b.relevance_score
                    .partial_cmp(&a.relevance_score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.basename.to_ascii_lowercase().cmp(&b.basename.to_ascii_lowercase()))
            .then_with(|| a.path.cmp(&b.path))
    });
    candidates.truncate(limit);
    candidates
}

/// Complete shell commands and known subcommands.
///
/// Top-level commands are discovered from `path_env`. Nested command input such
/// as `git ch` is completed from the built-in subcommand table. The table mirrors
/// the TUI command palette's stable suggestions and does not require spawning an
/// interactive shell.
pub fn complete_shell_commands(
    path_env: &str,
    query: &str,
    limit: usize,
) -> Vec<AutocompleteCommand> {
    if limit == 0 {
        return Vec::new();
    }

    let tokenized = tokenize_command_text(query);
    if tokenized.active_index > 0 {
        return complete_known_subcommands(&tokenized, limit);
    }

    let active = tokenized
        .tokens
        .get(tokenized.active_index)
        .map(String::as_str)
        .unwrap_or_default();
    let mut commands = build_path_command_names(path_env);
    commands.retain(|name| active.is_empty() || name.starts_with(active));
    commands.sort_by(|a, b| {
        command_relevance(b, active)
            .partial_cmp(&command_relevance(a, active))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.len().cmp(&b.len()))
            .then_with(|| a.cmp(b))
    });
    commands.truncate(limit);

    commands
        .into_iter()
        .map(|command| AutocompleteCommand {
            subcommands: default_subcommands_for(&[command.as_str()])
                .unwrap_or_default()
                .iter()
                .map(|subcommand| (*subcommand).to_string())
                .collect(),
            relevance_score: command_relevance(&command, active),
            command,
            description: None,
        })
        .collect()
}

fn completion_prefix(query: &str, current_path: Option<&Path>) -> Option<PathBuf> {
    let trimmed = query.trim();
    if let Some(rest) = trimmed.strip_prefix('~') {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        return Some(if rest.is_empty() {
            home
        } else if let Some(rest) = rest.strip_prefix('/') {
            home.join(rest)
        } else {
            return None;
        });
    }

    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Some(path.to_path_buf());
    }

    if let Some(current_path) = current_path {
        return Some(current_path.join(trimmed));
    }

    #[cfg(unix)]
    {
        if trimmed.is_empty() {
            Some(PathBuf::from("/"))
        } else {
            Some(PathBuf::from(format!("/{trimmed}")))
        }
    }

    #[cfg(not(unix))]
    {
        None
    }
}

fn split_dir_and_segment(prefix: &Path) -> (PathBuf, String) {
    if prefix.to_string_lossy().ends_with(std::path::MAIN_SEPARATOR) {
        return (prefix.to_path_buf(), String::new());
    }

    let dir = prefix.parent().unwrap_or_else(|| Path::new("/")).to_path_buf();
    let segment = prefix
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    (dir, segment)
}

fn prefix_relevance(candidate: &str, query: &str) -> f64 {
    if query.is_empty() || candidate == query {
        1.0
    } else if candidate.starts_with(query) {
        0.9
    } else {
        0.0
    }
}

fn build_path_command_names(path_env: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut commands = Vec::new();

    for dir in std::env::split_paths(path_env) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !is_executable(&path) {
                continue;
            }
            if seen.insert(file_name.to_string()) {
                commands.push(file_name.to_string());
            }
        }
    }

    commands
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match path.metadata() {
        Ok(metadata) => metadata.is_file() && (metadata.permissions().mode() & 0o111 != 0),
        Err(_) => false,
    }
}

#[cfg(windows)]
fn is_executable(path: &Path) -> bool {
    let extensions: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string())
        .split(';')
        .map(|ext| ext.trim_start_matches('.').to_ascii_lowercase())
        .collect();
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| extensions.contains(&ext.to_ascii_lowercase()))
        && path.is_file()
}

#[cfg(not(any(unix, windows)))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[derive(Debug)]
struct TokenizedCommand {
    tokens: Vec<String>,
    active_index: usize,
}

fn tokenize_command_text(input: &str) -> TokenizedCommand {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in input.chars() {
        if escape {
            current.push(ch);
            escape = false;
            continue;
        }

        match ch {
            '\\' if !in_single => {
                escape = true;
            }
            '"' if !in_single => {
                in_double = !in_double;
            }
            '\'' if !in_double => {
                in_single = !in_single;
            }
            c if c.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }

    if input.chars().last().is_some_and(|ch| ch.is_whitespace()) {
        if !current.is_empty() {
            tokens.push(current);
        }
        tokens.push(String::new());
    } else if !current.is_empty() {
        tokens.push(current);
    }

    if tokens.is_empty() {
        tokens.push(String::new());
    }

    TokenizedCommand {
        active_index: tokens.len().saturating_sub(1),
        tokens,
    }
}

fn complete_known_subcommands(
    tokenized: &TokenizedCommand,
    limit: usize,
) -> Vec<AutocompleteCommand> {
    let parent_path: Vec<&str> = tokenized
        .tokens
        .iter()
        .take(tokenized.active_index)
        .filter(|token| !token.is_empty())
        .map(String::as_str)
        .collect();
    let active = tokenized
        .tokens
        .get(tokenized.active_index)
        .map(String::as_str)
        .unwrap_or_default();

    let Some(subcommands) = default_subcommands_for(&parent_path) else {
        return Vec::new();
    };

    let mut matches: Vec<_> = subcommands
        .iter()
        .filter(|subcommand| active.is_empty() || subcommand.starts_with(active))
        .map(|subcommand| {
            let mut nested_path = parent_path.clone();
            nested_path.push(*subcommand);

            AutocompleteCommand {
                command: (*subcommand).to_string(),
                subcommands: default_subcommands_for(&nested_path)
                    .unwrap_or_default()
                    .iter()
                    .map(|nested| (*nested).to_string())
                    .collect(),
                description: None,
                relevance_score: command_relevance(subcommand, active),
            }
        })
        .collect();
    matches.sort_by(|a, b| {
        command_relevance(&b.command, active)
            .partial_cmp(&command_relevance(&a.command, active))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.command.len().cmp(&b.command.len()))
            .then_with(|| a.command.cmp(&b.command))
    });
    matches.truncate(limit);
    matches
}

fn default_subcommands_for(path: &[&str]) -> Option<&'static [&'static str]> {
    DEFAULT_COMMAND_SUBCOMMANDS
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, subcommands)| *subcommands)
}

fn command_relevance(command: &str, query: &str) -> f64 {
    if query.is_empty() || command == query {
        1.0
    } else if command.starts_with(query) {
        0.9
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn command_completion_returns_known_nested_subcommands() {
        let commands = complete_shell_commands("", "git re", 10);

        assert_eq!(
            commands.iter().map(|command| command.command.as_str()).collect::<Vec<_>>(),
            vec!["remote"]
        );
        assert!(commands[0].subcommands.iter().any(|subcommand| subcommand == "add"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_path_query_lists_current_path_children() {
        let tempdir = tempfile::tempdir().expect("tempdir");
        let src = tempdir.path().join("src");
        std::fs::create_dir(&src).expect("src dir");
        std::fs::write(tempdir.path().join("visible.txt"), "visible\n").expect("visible file");

        let paths = complete_filesystem_paths("", Some(tempdir.path()), false, 10);

        assert!(
            paths
                .iter()
                .any(|path| path.basename == "src" && path.entry_type == "directory"),
            "expected current_path directory child in completions: {paths:?}"
        );
        assert!(
            paths.iter().any(|path| path.basename == "visible.txt"),
            "expected current_path file child in completions: {paths:?}"
        );
    }
}
