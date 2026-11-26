// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The workflows of a repository's `.agents/workflows/` that the `/` menus
//! offer: scripts (executable files), `.txt` prompts and `.yaml`/`.yml`
//! definitions, each named by its file stem, with a one-line description
//! (a `.txt` file's first line; a YAML file's top-level `description:`).

use std::path::{Path, PathBuf};

/// One workflow file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowFile {
    /// The command name (the file stem; a `.txt`/`.yaml` keeps no extension).
    pub name: String,
    /// The file.
    pub path: PathBuf,
    pub description: Option<String>,
}

/// The workflows in `dir`, by name; a name defined twice keeps the first in
/// file-name order.
pub fn list_workflow_files(dir: &Path) -> Vec<WorkflowFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    let mut out: Vec<WorkflowFile> = Vec::new();
    for path in files {
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or(file_name);
        let (name, description) = match ext {
            "txt" => (stem.to_string(), first_line(&path)),
            "yaml" | "yml" => (stem.to_string(), yaml_description(&path)),
            _ if is_executable(&path) => (stem.to_string(), None),
            _ => continue,
        };
        if out.iter().any(|w| w.name == name) {
            continue;
        }
        out.push(WorkflowFile {
            name,
            path,
            description,
        });
    }
    out
}

fn read_head(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.chars().take(4096).collect())
}

fn first_line(path: &Path) -> Option<String> {
    let text = read_head(path)?;
    text.lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

fn yaml_description(path: &Path) -> Option<String> {
    let text = read_head(path)?;
    text.lines().find_map(|line| {
        let value = line.strip_prefix("description:")?.trim();
        let value = value.trim_matches(|c| c == '"' || c == '\'');
        (!value.is_empty()).then(|| value.to_string())
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("cmd" | "bat" | "ps1" | "exe")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_is_listed_with_its_description() {
        let dir = std::env::temp_dir().join(format!("ah-composer-wf-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("review.txt"), "\n# Review the branch\nmore\n").unwrap();
        std::fs::write(
            dir.join("release.yaml"),
            "name: release\ndescription: \"Cut a release\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("notes.md"), "not a workflow").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.join("deploy.sh");
            std::fs::write(&script, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let listed = list_workflow_files(&dir);
        let names: Vec<(&str, Option<&str>)> =
            listed.iter().map(|w| (w.name.as_str(), w.description.as_deref())).collect();
        assert!(names.contains(&("review", Some("Review the branch"))));
        assert!(names.contains(&("release", Some("Cut a release"))));
        #[cfg(unix)]
        assert!(names.contains(&("deploy", None)));
        assert!(!names.iter().any(|(n, _)| *n == "notes"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
