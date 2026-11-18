// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A real **Reprobuild workspace** fixture, built from real Git repositories
//! and driven by the real `repro` (the Reprobuild adapter's tests, WA2b:
//! `crates/ah-reprobuild-materializer` and `crates/ah-rest-server`).
//!
//! The workspace is a metadata repository (`projects/`, `repo-sets/`,
//! `repos/`, `url-prefixes/`, `snapshots/`) that is also the developer's
//! checkout, with `.repro/` and a shared clones pool
//! (`REPRO_WORKSPACE_CLONES`) made by `repro ws enable`, as a developer's
//! would be. Its members have local bare `file://` remotes:
//!
//! | repository | fragment `mainline` | in |
//! |------------|---------------------|----|
//! | `lib`      | `main`              | repo-set `shared` |
//! | `util`     | `stable`            | repo-set `shared` |
//! | `app`      | `dev`               | project `web` |
//! | `tool`     | `main`              | project `cli` |
//!
//! Projects `web` and `cli` both include the repo-set `shared`, so the
//! closure of either holds `lib` and `util`, and the closure of both holds
//! each once. `dev` is the developer's workspace and `pool` its pool.

use ah_process_output::ReliableOutput as _;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The first Reprobuild with every command the adapter needs
/// (`ws projects resolve --at`, `ws restore`, the clone-object policies).
const MINIMUM_REPRO: (u64, u64, u64) = (0, 2, 13);

/// The `repro` the tests use: `AH_TEST_REPRO` when set (an absolute path),
/// else `repro` on `PATH`, which the dev shell pins. It must be a release with
/// the commands the adapter needs; a missing or older one fails the test, it
/// is never skipped.
pub fn repro_program() -> String {
    let program = std::env::var("AH_TEST_REPRO").unwrap_or_else(|_| "repro".to_string());
    let output = Command::new(&program)
        .arg("--version")
        .stdin(Stdio::null())
        .reliable_output()
        .unwrap_or_else(|e| {
            panic!("cannot run {program}: {e}; the dev shell pins repro, or set AH_TEST_REPRO")
        });
    // `repro 0.2.24`
    let printed = String::from_utf8_lossy(&output.stdout).into_owned();
    let version = printed
        .split_whitespace()
        .last()
        .unwrap_or_else(|| panic!("{program} --version printed {printed:?}"))
        .to_string();
    let mut parts = version.split(['.', '-']).map(|p| p.parse::<u64>().unwrap_or(0));
    let found = (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    );
    assert!(
        found >= MINIMUM_REPRO,
        "{program} is {version}; the adapter needs Reprobuild {MINIMUM_REPRO:?} or newer"
    );
    program
}

/// Run `program args…` in `dir` with the fixture's Git environment, panic
/// unless it succeeds, and return its stdout.
fn run(dir: &Path, env: &[(&str, &Path)], program: &str, args: &[&str]) -> String {
    let mut command = Command::new(program);
    command.current_dir(dir).args(args).stdin(Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command
        .reliable_output()
        .unwrap_or_else(|e| panic!("cannot run {program}: {e}"));
    assert!(
        output.status.success(),
        "{program} {args:?} in {} failed ({}): {}",
        dir.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

pub struct ReprobuildWorkspace {
    /// The fixture's root: everything below it belongs to the fixture.
    pub base: PathBuf,
    /// The developer's workspace: the metadata repository and its checkouts.
    pub dev: PathBuf,
    /// The shared clones pool (`REPRO_WORKSPACE_CLONES`) of the developer.
    pub pool: PathBuf,
    /// The local bare remotes.
    pub remotes: PathBuf,
    /// The private `HOME` and Git configuration of the fixture.
    pub home: PathBuf,
    git_config: PathBuf,
    /// The commit each repository's declared branch points at.
    pub tips: BTreeMap<String, String>,
    /// The commit each repository's declared branch pointed at before its
    /// last commit: what the `rel` snapshot pins.
    pub parents: BTreeMap<String, String>,
    /// The repro the fixture and the adapter use.
    pub repro: String,
    _owner: tempfile::TempDir,
}

/// `(name, declared mainline)` of every repository.
pub const REPOSITORIES: [(&str, &str); 4] = [
    ("lib", "main"),
    ("util", "stable"),
    ("app", "dev"),
    ("tool", "main"),
];

impl ReprobuildWorkspace {
    /// Build the fixture under `parent`. Git in this process's children uses
    /// the fixture's own configuration and a private `HOME`.
    pub fn build_in(parent: &Path) -> Self {
        let repro = repro_program();
        let owner = tempfile::TempDir::new_in(parent).expect("fixture dir");
        let base = owner.path().canonicalize().expect("canonical fixture dir");
        let home = base.join("home");
        let remotes = base.join("remotes");
        let work = base.join("work");
        let dev = base.join("dev");
        let pool = base.join("pool");
        for dir in [&home, &remotes, &work] {
            std::fs::create_dir_all(dir).expect("fixture directory");
        }
        let git_config = home.join("gitconfig");
        std::fs::write(
            &git_config,
            "[user]\n\tname = WA2b Fixture\n\temail = wa2b@example.invalid\n\
             [init]\n\tdefaultBranch = main\n\
             [protocol \"file\"]\n\tallow = always\n\
             [advice]\n\tdetachedHead = false\n",
        )
        .expect("git config");
        let ws = Self {
            base: base.clone(),
            dev,
            pool,
            remotes,
            home,
            git_config,
            tips: BTreeMap::new(),
            parents: BTreeMap::new(),
            repro,
            _owner: owner,
        };
        ws.with_remotes(&work)
    }

    fn env(&self) -> [(&'static str, &Path); 4] {
        [
            ("HOME", &self.home),
            ("GIT_CONFIG_GLOBAL", &self.git_config),
            ("GIT_CONFIG_NOSYSTEM", Path::new("1")),
            ("GIT_TERMINAL_PROMPT", Path::new("0")),
        ]
    }

    /// Run `git args…` in `dir` under the fixture's environment.
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        run(dir, &self.env(), "git", args)
    }

    /// Run `repro args…` in `dir` under the fixture's environment and the
    /// developer's shared pool.
    pub fn repro_in(&self, dir: &Path, args: &[&str]) -> String {
        let mut env = self.env().to_vec();
        env.push(("REPRO_WORKSPACE_CLONES", &self.pool));
        run(dir, &env, &self.repro, args)
    }

    /// The environment the code under test runs in: the fixture's Git
    /// configuration and `HOME`, and the developer's pool as the host-wide
    /// clones cache (so a command that used the pool would reach it).
    pub fn apply_process_environment(&self) {
        // SAFETY: nextest runs each test in its own process; set before the
        // threads that read the environment are started.
        unsafe {
            std::env::set_var("HOME", &self.home);
            std::env::set_var("GIT_CONFIG_GLOBAL", &self.git_config);
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GIT_TERMINAL_PROMPT", "0");
            std::env::set_var("REPRO_WORKSPACE_CLONES", &self.pool);
        }
    }

    /// Commit `file` with `content` to the declared branch of `name` and push
    /// it to the remote; returns the new commit.
    pub fn commit(&mut self, name: &str, content: &str) -> String {
        let work = self.base.join("work").join(name);
        let branch = REPOSITORIES.iter().find(|(n, _)| *n == name).expect("known").1;
        self.git(&work, &["checkout", "--quiet", branch]);
        std::fs::write(work.join("file.txt"), content).expect("write");
        self.git(&work, &["add", "file.txt"]);
        self.git(&work, &["commit", "--quiet", "-m", content]);
        self.git(&work, &["push", "--quiet", "origin", branch]);
        let commit = self.git(&work, &["rev-parse", "HEAD"]);
        if let Some(previous) = self.tips.insert(name.to_string(), commit.clone()) {
            self.parents.insert(name.to_string(), previous);
        }
        commit
    }

    fn with_remotes(mut self, work: &Path) -> Self {
        for (name, branch) in REPOSITORIES {
            let bare = self.remotes.join(name);
            let checkout = work.join(name);
            self.git(&self.remotes.clone(), &["init", "--quiet", "--bare", name]);
            self.git(work, &["init", "--quiet", name]);
            self.git(
                &checkout,
                &["remote", "add", "origin", &bare.display().to_string()],
            );
            std::fs::write(checkout.join("file.txt"), format!("{name} first\n")).expect("write");
            self.git(&checkout, &["add", "file.txt"]);
            self.git(&checkout, &["commit", "--quiet", "-m", "first"]);
            self.git(&checkout, &["push", "--quiet", "origin", "main"]);
            if branch != "main" {
                self.git(&checkout, &["checkout", "--quiet", "-b", branch]);
                self.git(&checkout, &["push", "--quiet", "origin", branch]);
            }
            let first = self.git(&checkout, &["rev-parse", "HEAD"]);
            self.tips.insert(name.to_string(), first);
            // The remote's HEAD names `main` even when the declared branch
            // is another one, as on a real remote.
            self.git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]);
            self.commit(name, &format!("{name} second\n"));
        }
        self.write_metadata();
        self.enable_as_developer();
        self
    }

    fn write_metadata(&self) {
        let meta = &self.dev;
        for dir in [
            "projects",
            "repo-sets",
            "repos",
            "url-prefixes",
            "snapshots",
        ] {
            std::fs::create_dir_all(meta.join(dir)).expect("metadata directory");
        }
        let write = |relative: &str, text: String| {
            std::fs::write(meta.join(relative), text).expect("metadata file");
        };
        write(
            "url-prefixes/local.toml",
            format!(
                "schema = \"reprobuild.workspace.url-prefix.v1\"\n\n[url-prefix]\nname = \"local\"\nurl = \"file://{}\"\n",
                self.remotes.display()
            ),
        );
        for (name, branch) in REPOSITORIES {
            write(
                &format!("repos/{name}.toml"),
                format!(
                    "schema = \"reprobuild.workspace.repo.v2\"\n\n[repo]\nname = \"{name}\"\npath = \"{name}\"\nurl_prefix = \"local\"\nmainline = \"{branch}\"\n"
                ),
            );
        }
        write(
            "repo-sets/shared.toml",
            "schema = \"reprobuild.workspace.repo-set.v1\"\n\nmember_repos = [\"lib\", \"util\"]\n\n[repo-set]\nname = \"shared\"\n".to_string(),
        );
        for (project, own) in [("web", "app"), ("cli", "tool")] {
            write(
                &format!("projects/{project}.toml"),
                format!(
                    "schema = \"reprobuild.workspace.project.v1\"\n\nmember_sets = [\"shared\"]\nmember_repos = [\"{own}\"]\n\n[project]\nname = \"{project}\"\n"
                ),
            );
        }
        // The pinned state of project `web` at the commits before each
        // repository's last one.
        let mut snapshot = "schema = \"reprobuild.workspace.snapshot.v1\"\n\n[snapshot]\nname = \"rel\"\nproject = \"web\"\ncreated_at = \"2026-11-17T00:00:00Z\"\n".to_string();
        for name in ["lib", "util", "app"] {
            snapshot.push_str(&format!(
                "\n[[repo]]\nname = \"{name}\"\npath = \"{name}\"\nremote = \"local\"\nrevision = \"{}\"\n",
                self.parents[name]
            ));
        }
        write("snapshots/rel.toml", snapshot);
    }

    /// Make `dev` the developer's workspace: a Git repository with the
    /// metadata committed, the project `web` enabled through `repro` (which
    /// clones its members through the shared pool and writes `.repro/`).
    fn enable_as_developer(&self) {
        self.git(&self.dev, &["init", "--quiet"]);
        // `.repro/` and the member checkouts are the developer's state, not
        // part of the metadata revision.
        std::fs::write(
            self.dev.join(".gitignore"),
            ".repro/\n/lib/\n/util/\n/app/\n/tool/\n/workspace-projects.md\n",
        )
        .expect("gitignore");
        self.git(&self.dev, &["add", "-A"]);
        self.git(
            &self.dev,
            &["commit", "--quiet", "-m", "workspace metadata"],
        );
        self.repro_in(&self.dev, &["ws", "enable", "web"]);
    }
}
