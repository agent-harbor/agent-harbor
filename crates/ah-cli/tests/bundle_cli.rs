// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests of `ah bundle` on a throwaway git repository.
//!
//! Each test lays out a real git repository (made with the `git` CLI) whose
//! `.agents/config.toml` declares the bundles, and runs the built `ah` binary
//! on it with `--repo`, the way the spec-review campaign runs it. HOME, AH_HOME
//! and the XDG directories point into the test's own temporary directory, so
//! no user configuration or state is read or written. Nothing is mocked.
//!
//! What they cover is specified in `specs/CLI/ai-workflow.md`
//! § "Planned Changes: Bundle Provenance, Splitting, Primer Cap and Sized
//! Listing" (Proposed).

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use ah_process_output::ReliableOutput as _;

/// A throwaway repository and an isolated home to run `ah` in.
struct Fixture {
    _dir: tempfile::TempDir,
    home: PathBuf,
    repo: PathBuf,
}

impl Fixture {
    /// A repository holding `files` and a `.agents/config.toml` of `config`,
    /// all committed.
    fn new(config: &str, files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let repo = dir.path().join("fixture-repo");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(repo.join(".agents")).unwrap();
        std::fs::write(repo.join(".agents/config.toml"), config).unwrap();
        for (path, content) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let fixture = Fixture {
            _dir: dir,
            home,
            repo,
        };
        fixture.git(&["init", "-q"]);
        fixture.git(&["add", "-A"]);
        fixture.git(&["commit", "-q", "-m", "fixture"]);
        fixture
    }

    /// Run `git args` in the repository with a fixed identity and date.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.repo)
            .args([
                "-c",
                "user.name=Bundle Test",
                "-c",
                "user.email=bundle@test.invalid",
            ])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env("GIT_AUTHOR_DATE", "2026-01-02T03:04:05+00:00")
            .env("GIT_COMMITTER_DATE", "2026-01-02T03:04:05+00:00")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .reliable_output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    /// Run `ah --repo <repo> <args>` from inside the repository.
    fn ah(&self, args: &[&str]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        command
            .arg("--repo")
            .arg(&self.repo)
            .args(args)
            .current_dir(&self.repo)
            .env("HOME", &self.home)
            .env("AH_HOME", self.home.join("ah"))
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("XDG_DATA_HOME", self.home.join("data"))
            .env("XDG_CACHE_HOME", self.home.join("cache"))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE");
        command.reliable_output().expect("run ah")
    }

    /// Run `ah` and require exit 0; its stdout.
    fn ah_ok(&self, args: &[&str]) -> (String, String) {
        let output = self.ah(args);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            output.status.success(),
            "ah {args:?} failed ({}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status
        );
        (stdout, stderr)
    }
}

/// The provenance header block that opens `pack`.
fn header(pack: &str) -> Vec<String> {
    assert!(
        pack.starts_with("<!-- ah-bundle-provenance 1\n"),
        "the pack opens with the provenance header; got:\n{}",
        &pack[..pack.len().min(300)]
    );
    let end = pack.find("end ah-bundle-provenance -->\n").expect("the header is closed");
    pack[..end].lines().map(str::to_string).collect()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

const PROBE_CONFIG: &str = r#"
[bundles.probe]
primer  = ["specs/Glossary.md"]
include = ["specs/Feature-*.md"]
"#;

// ── the header names the commit, and an edit shows ──────────────────────
// A file written by `ah bundle`, its `--stdout` stream and the header in
// both name the fixture's HEAD and each file's blob; after an uncommitted
// edit the same command reports the tree dirty and the file modified, so a
// clean checkout and an edited one no longer pack identically.
#[test]
fn bundle_header_names_the_commit_and_shows_an_uncommitted_edit() {
    let fixture = Fixture::new(
        PROBE_CONFIG,
        &[
            ("specs/Glossary.md", "GLOSSARY\n"),
            ("specs/Feature-One.md", "ONE\n"),
            ("specs/Feature-Two.md", "TWO\n"),
        ],
    );
    let commit = fixture.git(&["rev-parse", "HEAD"]);
    let date = fixture.git(&["log", "-1", "--format=%cI"]);
    let out = fixture.home.join("probe.md");

    fixture.ah_ok(&["bundle", "probe", "--out", out.to_str().unwrap()]);
    let (stdout, _) = fixture.ah_ok(&["bundle", "probe", "--stdout"]);
    let written = read(&out);
    assert_eq!(written, stdout, "the file and --stdout carry the same pack");

    let clean = header(&written);
    assert!(
        clean.contains(&format!("repo . fixture-repo {commit} {date} clean")),
        "{clean:#?}"
    );
    let one_blob = fixture.git(&["rev-parse", "HEAD:specs/Feature-One.md"]);
    assert!(
        clean.contains(&format!(
            "file 1 {} clean specs/Feature-One.md",
            &one_blob[..12]
        )),
        "{clean:#?}"
    );
    assert!(
        clean
            .iter()
            .any(|l| l.starts_with("file * ") && l.ends_with(" clean specs/Glossary.md")),
        "{clean:#?}"
    );

    std::fs::write(fixture.repo.join("specs/Feature-One.md"), "ONE, edited\n").unwrap();
    let (edited, _) = fixture.ah_ok(&["bundle", "probe", "--stdout"]);
    let edited = header(&edited);
    assert!(
        edited
            .iter()
            .any(|l| l.starts_with("repo . fixture-repo ") && l.ends_with(" dirty")),
        "{edited:#?}"
    );
    assert!(
        edited.iter().any(|l| l.ends_with(" modified specs/Feature-One.md")),
        "{edited:#?}"
    );
    assert_ne!(clean, edited);
}

// ── over max-tokens, ah bundle writes numbered parts and exits 0 ────────
// The measured defect: a bundle far over `--max-tokens` was written whole.
// Now each part is within the budget, files are never cut, every part
// repeats the primer, the summary on stderr names each part, and the exit
// status is 0. `--stdout` is still the whole pack.
#[test]
fn bundle_over_max_tokens_is_split_into_numbered_parts() {
    let body = "x".repeat(3000);
    let files: Vec<(String, String)> = (0..8)
        .map(|i| {
            (
                format!("specs/Feature-{i}.md"),
                format!("FEATURE-{i}\n{body}\n"),
            )
        })
        .collect();
    let mut all: Vec<(&str, &str)> = vec![("specs/Glossary.md", "GLOSSARY\n")];
    all.extend(files.iter().map(|(p, c)| (p.as_str(), c.as_str())));
    let fixture = Fixture::new(PROBE_CONFIG, &all);
    let out_dir = fixture.home.join("bundles");

    let (_, stderr) = fixture.ah_ok(&[
        "bundle",
        "probe",
        "--max-tokens",
        "2000",
        "--out-dir",
        out_dir.to_str().unwrap(),
    ]);
    let mut names: Vec<String> = std::fs::read_dir(&out_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let n = names.len();
    assert!(n >= 4, "8 files of ~750 tokens in parts of 2000: {names:?}");
    assert!(stderr.contains(&format!("into {n} parts")), "{stderr}");

    let mut packed = Vec::new();
    for i in 1..=n {
        let path = out_dir.join(format!("probe.part-{i}-of-{n}.md"));
        let part = read(&path);
        assert!(part.len() / 4 <= 2000, "{} is over budget", path.display());
        assert!(part.contains("GLOSSARY"), "every part repeats the primer");
        assert!(stderr.contains(&path.display().to_string()), "{stderr}");
        let lines = header(&part);
        assert!(lines.contains(&format!("part {i} {n}")), "{lines:#?}");
        for j in 0..8 {
            if part.contains(&format!("FEATURE-{j}\n{body}\n")) {
                packed.push(j);
                assert!(
                    lines.iter().any(|l| l.starts_with(&format!("file {i} "))
                        && l.ends_with(&format!(" specs/Feature-{j}.md"))),
                    "{lines:#?}"
                );
            }
        }
    }
    assert_eq!(
        packed,
        (0..8).collect::<Vec<_>>(),
        "each file once, whole, in order"
    );

    let (stdout, stderr) = fixture.ah_ok(&["bundle", "probe", "--max-tokens", "2000", "--stdout"]);
    assert!(header(&stdout).contains(&"part 1 1".to_string()));
    assert!((0..8).all(|j| stdout.contains(&format!("FEATURE-{j}\n"))));
    assert!(stderr.contains("never split"), "{stderr}");
}

// ── a primer over primer-max-share warns, and under primer-strict fails ──
#[test]
fn bundle_primer_over_its_share_warns_or_is_refused_when_strict() {
    let primer = format!("GLOSSARY\n{}\n", "g".repeat(8000));
    let config = |strict: bool| {
        format!(
            "[bundles.probe]\nprimer = [\"specs/Glossary.md\"]\ninclude = [\"specs/Feature-*.md\"]\n\
             max-tokens = 10000\nprimer-max-share = 0.1\nprimer-strict = {strict}\n"
        )
    };
    let files = [
        ("specs/Glossary.md", primer.as_str()),
        ("specs/Feature-One.md", "ONE\n"),
    ];

    let lenient = Fixture::new(&config(false), &files);
    let out = lenient.home.join("probe.md");
    let (_, stderr) = lenient.ah_ok(&["bundle", "probe", "--out", out.to_str().unwrap()]);
    assert!(stderr.contains("primer-max-share = 0.1"), "{stderr}");
    assert!(out.is_file(), "a warning still writes the bundle");

    let strict = Fixture::new(&config(true), &files);
    let out = strict.home.join("probe.md");
    let output = strict.ah(&["bundle", "probe", "--out", out.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "strict refuses; stderr:\n{stderr}"
    );
    assert!(stderr.contains("primer-strict"), "{stderr}");
    assert!(!out.exists(), "a refused bundle writes nothing");
}

// ── --list prints sizes, as its option text promises ────────────────────
#[test]
fn bundle_list_prints_files_tokens_and_matches_per_bundle() {
    let fixture = Fixture::new(
        PROBE_CONFIG,
        &[
            ("specs/Glossary.md", "GLOSSARY\n"),
            ("specs/Feature-One.md", "ONE\n"),
            ("specs/Feature-Two.md", "TWO\n"),
        ],
    );
    let (stdout, _) = fixture.ah_ok(&["bundle", "probe", "--stdout"]);
    let (table, _) = fixture.ah_ok(&["bundle", "--list"]);
    assert!(table.contains("~TOKENS (bytes/4)"), "{table}");
    let row: Vec<&str> = table
        .lines()
        .find(|l| l.starts_with("probe "))
        .unwrap_or_else(|| panic!("{table}"))
        .split_whitespace()
        .collect();
    let tokens = (stdout.len() / 4).to_string();
    assert_eq!(
        &row[..4],
        ["probe", "markdown", "3", tokens.as_str()],
        "{table}"
    );
    assert!(
        table.contains("specs/Feature-*.md (2)") && table.contains("specs/Glossary.md (1)"),
        "{table}"
    );
}
