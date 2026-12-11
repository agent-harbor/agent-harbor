// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SIE5 (`milestones/2026-11-24-Semantic-Index-Embeddings.milestones.org`):
//! `ah search` inside a Reprobuild workspace searches every repository of it
//! (SI-AREQ4, `specs/Semantic-Index.md` § Workspace Search).
//!
//! # Mocks
//!
//! None. The real `ah` binary runs in a fixture workspace of real
//! directories, and lists the workspace's repositories with the real `repro`
//! from `PATH` (the dev shell provides it), reading real Reprobuild
//! manifests. The embedding provider is configured off
//! (`embedding-provider = "none"`) and the searches ask for keywords: these
//! tests are about which repositories are searched and how results are
//! named, and the model's part is covered by the library's tests.

use ah_process_output::ReliableOutput as _;
use std::path::{Path, PathBuf};
use std::process::Output;

/// A test's log file: the full output of each command, its path printed
/// only when the test fails.
struct Log(PathBuf);

impl Log {
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.log"));
        std::fs::write(&path, "").unwrap();
        Self(path)
    }

    fn command(&self, what: &str, output: &Output) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().append(true).open(&self.0).unwrap();
        writeln!(
            f,
            "$ {what}\n{}\n--- stdout\n{}\n--- stderr\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
        .unwrap();
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if std::thread::panicking() {
            use std::io::Write as _;
            let size = std::fs::metadata(&self.0).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.0.display()
            );
        }
    }
}

/// Write `files` (path, text) under `root`.
fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

const SPECS: &[(&str, &str)] = &[
    (
        "alpha/specs/Lighthouse.md",
        "# Lighthouse\n\n## Lamp\n\nThe lamp turns every ten seconds.\n",
    ),
    (
        "beta/specs/Harbour.md",
        "# Harbour\n\n## Moorings\n\nBoats moor at numbered berths along the quay.\n",
    ),
    (
        "tools/gamma/specs/Tides.md",
        "# Tides\n\n## Tables\n\nTide tables are published daily for the estuary.\n",
    ),
];

/// A Reprobuild workspace of `alpha`, `beta` and `gamma` (at
/// `tools/gamma`), each with one spec, in the manifest layout of
/// `reprobuild-pm/spec/Workspace-Manifests.md`. With `project` naming a
/// project the manifests do not define, `repro` cannot list it.
fn fixture_workspace(root: &Path, project: &str) {
    write_files(root, SPECS);
    let mut manifests = vec![
        (
            "repro-workspace.toml".to_string(),
            "schema = \"reprobuild.workspace.settings.v1\"\n".to_string(),
        ),
        (
            "url-prefixes/local.toml".into(),
            "schema = \"reprobuild.workspace.url-prefix.v1\"\n\n[url-prefix]\n\
             name = \"local\"\nurl = \"file:///nonexistent\"\n"
                .into(),
        ),
        (
            "projects/fixture.toml".into(),
            "schema = \"reprobuild.workspace.project.v1\"\n\n\
             member_repos = [\"alpha\", \"beta\", \"gamma\"]\n\n[project]\nname = \"fixture\"\n"
                .into(),
        ),
        (
            ".repro/workspace-state.toml".into(),
            format!(
                "schema = \"reprobuild.workspace.state.v1\"\n\n[workspace]\nproject = \"{project}\"\n"
            ),
        ),
    ];
    for (name, path) in [
        ("alpha", "alpha"),
        ("beta", "beta"),
        ("gamma", "tools/gamma"),
    ] {
        manifests.push((
            format!("repos/{name}.toml"),
            format!(
                "schema = \"reprobuild.workspace.repo.v2\"\n\n[repo]\nname = \"{name}\"\n\
                 path = \"{path}\"\nurl_prefix = \"local\"\nmainline = \"main\"\n"
            ),
        ));
    }
    for (path, text) in manifests {
        write_files(root, &[(&path, &text)]);
    }
}

/// `ah search <args>` in `cwd`, with a home of its own under `home`.
fn ah_search(home: &Path, cwd: &Path, args: &[&str]) -> Output {
    std::fs::create_dir_all(home).unwrap();
    let config = home.join("search.toml");
    std::fs::write(&config, "[semantic-index]\nembedding-provider = \"none\"\n").unwrap();
    std::process::Command::new(assert_cmd::cargo::cargo_bin!("ah"))
        .arg("--config")
        .arg(&config)
        .arg("search")
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("AH_HOME", home.join(".ah"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("RUST_LOG", "warn")
        .env("NO_COLOR", "1")
        .reliable_output()
        .unwrap()
}

const QUERY: &str = "lamp moorings tide tables";

fn json_results(output: &Output) -> Vec<serde_json::Value> {
    assert!(output.status.success(), "{output:?}");
    serde_json::from_slice(&output.stdout).unwrap()
}

/// `(repository, source_path)` of each JSON result.
fn places(results: &[serde_json::Value]) -> Vec<(Option<String>, String)> {
    results
        .iter()
        .map(|r| {
            (
                r["repository"].as_str().map(String::from),
                r["document"]["source_path"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn sie5_ah_search_spans_the_workspace_and_names_repositories() {
    let log = Log::new("sie5_ah_search_spans_the_workspace_and_names_repositories");
    let dir = tempfile::tempdir().unwrap();
    let (workspace, home) = (dir.path().join("w"), dir.path().join("home"));
    fixture_workspace(&workspace, "fixture");

    // From inside one repository, a query reaches all three.
    let output = ah_search(
        &home,
        &workspace.join("alpha/specs"),
        &["--mode", "keyword", "--format", "json", QUERY],
    );
    log.command("ah search --format json (in alpha/specs)", &output);
    let places = places(&json_results(&output));
    for expected in [
        ("alpha", "specs/Lighthouse.md"),
        ("beta", "specs/Harbour.md"),
        ("gamma", "specs/Tides.md"),
    ] {
        assert!(
            places.contains(&(Some(expected.0.into()), expected.1.into())),
            "{expected:?} is among {places:?}"
        );
    }

    // The indexes are in the user cache, one per repository, and no
    // checkout was written to.
    let cache = home.join(".cache/agent-harbor/semantic-index");
    let mut indexes: Vec<String> = std::fs::read_dir(&cache)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".db"))
        .collect();
    indexes.sort();
    assert_eq!(indexes.len(), 3, "{indexes:?}");
    for (index, name) in indexes.iter().zip(["alpha-", "beta-", "gamma-"]) {
        assert!(index.starts_with(name), "{indexes:?}");
    }
    for repo in ["alpha", "beta", "tools/gamma"] {
        assert!(
            !workspace.join(repo).join(".ah").exists(),
            "{repo} was written to"
        );
    }

    // The text output names the repository of each result.
    let output = ah_search(
        &home,
        &workspace.join("beta"),
        &["--mode", "keyword", QUERY],
    );
    log.command("ah search (in beta)", &output);
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    for location in [
        "alpha: specs/Lighthouse.md#lamp",
        "beta: specs/Harbour.md#moorings",
        "gamma: specs/Tides.md#tables",
    ] {
        assert!(text.contains(location), "{location} in:\n{text}");
    }
}

#[test]
fn sie5_ah_search_outside_a_workspace_searches_the_one_repository() {
    let log = Log::new("sie5_ah_search_outside_a_workspace_searches_the_one_repository");
    let dir = tempfile::tempdir().unwrap();
    let (repos, home) = (dir.path().join("repos"), dir.path().join("home"));
    write_files(&repos, SPECS);

    let output = ah_search(
        &home,
        &repos.join("beta"),
        &["--mode", "keyword", "--format", "json", QUERY],
    );
    log.command("ah search --format json (no workspace)", &output);
    assert_eq!(
        places(&json_results(&output)),
        vec![(None, "specs/Harbour.md".to_string())]
    );
    assert!(repos.join("beta/.ah/semantic-index.db").is_file());
}

#[test]
fn sie5_ah_search_says_when_the_workspace_cannot_be_listed() {
    let log = Log::new("sie5_ah_search_says_when_the_workspace_cannot_be_listed");
    let dir = tempfile::tempdir().unwrap();
    let (workspace, home) = (dir.path().join("w"), dir.path().join("home"));
    fixture_workspace(&workspace, "no-such-project");

    let output = ah_search(
        &home,
        &workspace.join("beta"),
        &["--mode", "keyword", "--format", "json", QUERY],
    );
    log.command("ah search --format json (unlistable workspace)", &output);
    // The reason depends on `repro`: 0.2.38 lists an unresolvable
    // membership as an empty workspace rather than failing
    // (reprobuild-pm issues/2026-12-03-repos-list-enabled-hides-a-membership-
    // that-does-not-resolve.md), which `ah search` reports as such.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("note: searching this repository only: `repro ws repos list` failed")
            || stderr.contains(
                "note: searching this repository only: the workspace lists no checked-out repository"
            ),
        "{stderr}"
    );
    assert_eq!(
        places(&json_results(&output)),
        vec![(None, "specs/Harbour.md".to_string())]
    );
}
