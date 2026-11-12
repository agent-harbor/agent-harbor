// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA2: `ah workspace materialize` end to end, and where materializer
//! descriptors may come from.
//!
//! `specs/Workspace-Repositories.md` §"Project materializer protocol" and
//! `specs/CLI/workspace.md`. The real `ah` binary runs against a
//! multi-repository fixture with local bare `file://` remotes
//! (`ah_repo::test_helpers::multi_repo`), in both supported Git layouts, with
//! the built-in plain Git adapter, which `ah` serves itself. The descriptor tests
//! use the fault-injecting fixture materializer (`ah-materializer-fixture`,
//! built by `ah-git-materializer`) only for its `--marker`, which records
//! that a process ran and the argv it received.
//!
//! No mocks. Every `ah` runs with an isolated HOME, XDG directories, AH_HOME
//! and Git configuration, so nothing touches the developer's own state.

use ah_process_output::ReliableOutput;
use ah_project_materializer::conformance::{compare_fingerprints, fingerprint};
use ah_repo::test_helpers::multi_repo::{GitLayout, WorkspaceFixture};
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MEMBERSHIP: &str = ".agents/projects.toml";

/// A per-test log, reported on failure.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("wa2");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log");
        Self { path, file }
    }

    fn output(&mut self, label: &str, output: &Output) {
        let _ = writeln!(
            self.file,
            "== {label}: {}\n-- stdout\n{}\n-- stderr\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// An isolated user for the `ah` binary.
struct IsolatedUser {
    home: PathBuf,
}

impl IsolatedUser {
    fn new(base: &Path) -> Self {
        let home = base.join("home");
        for dir in [".config", ".local/share", ".local/state", ".cache", "ah"] {
            std::fs::create_dir_all(home.join(dir)).expect("isolated home");
        }
        std::fs::write(
            home.join(".gitconfig"),
            "[protocol \"file\"]\n\tallow = always\n",
        )
        .expect("git config");
        Self { home }
    }

    fn ah_home(&self) -> PathBuf {
        self.home.join("ah")
    }

    fn data_dir(&self) -> PathBuf {
        self.home.join(".local/share/agent-harbor")
    }

    fn ah(&self, cwd: &Path, args: &[&str], log: &mut TestLog) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("AH_") {
                cmd.env_remove(key);
            }
        }
        let output = cmd
            .args(args)
            .current_dir(cwd)
            .env("HOME", &self.home)
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_STATE_HOME", self.home.join(".local/state"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("AH_HOME", self.ah_home())
            .env("AH_LOG_LEVEL", "error")
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .reliable_output()
            .expect("run ah");
        log.output(
            &format!("ah {} (in {})", args.join(" "), cwd.display()),
            &output,
        );
        output
    }

    fn ah_ok(&self, cwd: &Path, args: &[&str], log: &mut TestLog) -> String {
        let output = self.ah(cwd, args, log);
        assert!(
            output.status.success(),
            "ah {} failed: {} (log {})",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr),
            log.path.display()
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

/// `app` depends on `lib`; project `web` holds `app`, project `tools` holds
/// `tool`. The membership file is committed to the root and pushed.
fn workspace(layout: GitLayout) -> WorkspaceFixture {
    let fixture = WorkspaceFixture::builder()
        .member("app")
        .member("lib")
        .member("tool")
        .project("web", &["app"])
        .project("tools", &["tool"])
        .depends_on("app", "lib")
        .git_layout(layout)
        .build()
        .expect("fixture");
    fixture.commit_membership(MEMBERSHIP).expect("membership");
    fixture
}

/// Everything the developer owns in the fixture: the checkouts (with the
/// legacy `.repo/` store), the remotes and the clones cache.
fn developer_state(
    fixture: &WorkspaceFixture,
) -> ah_project_materializer::conformance::Fingerprint {
    let mut all = fingerprint(&fixture.root, &[]);
    all.extend(fingerprint(&fixture.base.join("remotes"), &[]));
    if let Some(cache) = &fixture.clones_cache {
        all.extend(fingerprint(cache, &[]));
    }
    all
}

fn head(fixture: &WorkspaceFixture, dir: &Path) -> String {
    fixture.git(dir, &["rev-parse", "HEAD"]).expect("rev-parse")
}

/// Real CLI against local bare remotes, in both Git layouts. `--dry-run`
/// prints the closure with each repository's reason and the required grants
/// and writes nothing; the real run produces the pinned layout; repeating it is
/// an idempotent retry; the developer's checkout is byte-identical afterwards.
/// @tag wa2
/// @tag materializer
/// @tag e2e
#[test]
fn e2e_wa2_cli_materialize_dry_run_and_real() {
    let mut log = TestLog::new("e2e_wa2_cli_materialize_dry_run_and_real");
    // The legacy `.repo/` layout links each `.git` with a symlink.
    let layouts: &[GitLayout] = if cfg!(unix) {
        &[GitLayout::ClonesCache, GitLayout::LegacyRepo]
    } else {
        &[GitLayout::ClonesCache]
    };
    for &layout in layouts {
        let fixture = workspace(layout);
        let user = IsolatedUser::new(&fixture.base);
        // Vacuity: the layout is the one claimed.
        match layout {
            GitLayout::ClonesCache => assert!(fixture.clones_cache.is_some()),
            GitLayout::LegacyRepo => assert!(fixture.root.join(".repo/projects/app.git").is_dir()),
            GitLayout::Independent => unreachable!(),
        }
        let before = developer_state(&fixture);
        assert!(
            before.len() > 20,
            "vacuity: the developer state is fingerprinted"
        );
        let pinned = |name: &str| {
            fixture
                .git(
                    &fixture.remote(name).expect("remote").path,
                    &["rev-parse", "main"],
                )
                .expect("remote main")
        };
        let destination = fixture.base.join("prepared").join("web");

        // Dry run: closure, reasons and grants; nothing written.
        let text = user.ah_ok(
            &fixture.root,
            &[
                "workspace",
                "materialize",
                "--project",
                "web",
                "--dry-run",
                destination.to_str().expect("utf-8"),
            ],
            &mut log,
        );
        assert!(text.contains("member of project web"), "{layout:?}: {text}");
        assert!(text.contains("dependency of app"), "{layout:?}: {text}");
        assert!(
            text.contains("repositories: app, lib"),
            "{layout:?}: {text}"
        );
        assert!(
            text.contains("capabilities: network.fetch"),
            "{layout:?}: {text}"
        );
        assert!(
            text.contains("Dry run: nothing was materialized."),
            "{layout:?}: {text}"
        );
        let json: Value = serde_json::from_str(&user.ah_ok(
            &fixture.root,
            &[
                "workspace",
                "materialize",
                "--project",
                "web",
                "--dry-run",
                "--format",
                "json",
                destination.to_str().expect("utf-8"),
            ],
            &mut log,
        ))
        .expect("json");
        // The built-in adapter is `ah` itself in its materializer mode: no
        // separate executable has to be installed beside it.
        assert_eq!(json["materializer"], "plain-git", "{layout:?}");
        assert_eq!(json["origin"], "built in", "{layout:?}");
        let repos = json["plan"]["repositories"].as_array().expect("closure");
        let ids: Vec<&str> = repos.iter().map(|r| r["id"].as_str().expect("id")).collect();
        assert_eq!(ids, vec!["app", "lib"], "{layout:?}: the closure of web");
        assert_eq!(
            repos[0]["reasons"],
            serde_json::json!([{"kind": "project", "project": "web"}])
        );
        assert_eq!(
            repos[1]["reasons"],
            serde_json::json!([{"kind": "dependency", "of": "app"}])
        );
        assert_eq!(repos[0]["commit"], pinned("app"));
        assert_eq!(
            json["required_grants"]["capabilities"],
            serde_json::json!(["network.fetch"])
        );
        // The session sandbox exists on Linux; elsewhere plan runs unconfined
        // and says so.
        let expected_isolation = if cfg!(target_os = "linux") {
            "sandbox"
        } else {
            "unconfined"
        };
        assert_eq!(
            json["plan_isolation"], expected_isolation,
            "{layout:?}: plan isolation"
        );
        // The interactive command fetches as its user, and reports it.
        assert_eq!(
            json["fetch_isolation"], "unconfined",
            "{layout:?}: fetch isolation"
        );
        assert!(
            !destination.exists(),
            "{layout:?}: a dry run created the destination"
        );
        assert!(
            !user.data_dir().join("project-materializers").exists(),
            "{layout:?}: a dry run left preparer state behind"
        );
        if let Err(diff) = compare_fingerprints(&before, &developer_state(&fixture)) {
            panic!("{layout:?}: the dry run changed the developer's state: {diff}");
        }

        // The real run: the pinned layout, and only it.
        let text = user.ah_ok(
            &fixture.root,
            &[
                "workspace",
                "materialize",
                "--project",
                "web",
                destination.to_str().expect("utf-8"),
            ],
            &mut log,
        );
        assert!(
            text.contains("Materialized 2 repositories"),
            "{layout:?}: {text}"
        );
        let mut entries: Vec<String> = std::fs::read_dir(&destination)
            .expect("destination")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            vec!["app", "lib"],
            "{layout:?}: exactly the closure"
        );
        for name in ["app", "lib"] {
            let dir = destination.join(name);
            assert_eq!(
                head(&fixture, &dir),
                pinned(name),
                "{layout:?}: {name} at its pin"
            );
            assert!(
                dir.join(".git").is_dir(),
                "{layout:?}: {name} has its own .git"
            );
            assert!(
                !dir.join(".git/objects/info/alternates").exists(),
                "{layout:?}: {name} is self-contained"
            );
            let status = fixture.git(&dir, &["status", "--porcelain"]).expect("status");
            assert!(status.is_empty(), "{layout:?}: {name} is clean: {status}");
        }

        // Repeating the command is a retry of the same invocation.
        let text = user.ah_ok(
            &fixture.root,
            &[
                "workspace",
                "materialize",
                "--project",
                "web",
                destination.to_str().expect("utf-8"),
            ],
            &mut log,
        );
        assert!(text.contains("nothing was invoked"), "{layout:?}: {text}");

        // The developer's checkout, remotes and object stores are untouched.
        if let Err(diff) = compare_fingerprints(&before, &developer_state(&fixture)) {
            panic!("{layout:?}: materializing changed the developer's state: {diff}");
        }

        // Control: another occupied destination is refused.
        let occupied = fixture.base.join("prepared").join("occupied");
        std::fs::create_dir_all(&occupied).expect("occupied");
        std::fs::write(occupied.join("mine.txt"), "mine").expect("mine");
        let output = user.ah(
            &fixture.root,
            &[
                "workspace",
                "materialize",
                "--project",
                "web",
                occupied.to_str().expect("utf-8"),
            ],
            &mut log,
        );
        assert!(
            !output.status.success(),
            "{layout:?}: an occupied destination was accepted"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("not empty"),
            "{layout:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// The argv a descriptor runs the fixture materializer with: a marker file and
/// an argument full of shell metacharacters.
const METACHARACTERS: &str = "$(touch pwned); echo * `id` && exit 7 | cat > out";

fn descriptor_toml(id: &str, marker: &Path) -> String {
    let fixture = ah_test_paths::require_executable("ah-materializer-fixture");
    let argv = serde_json::json!([fixture, "--marker", marker, METACHARACTERS]);
    format!(
        "[project-materializers.{id}]\nargv = {argv}\nprotocol-version = 1\n\
         required-capabilities = [\"network.fetch\"]\n"
    )
}

fn marker_lines(marker: &Path) -> Vec<Value> {
    std::fs::read_to_string(marker)
        .unwrap_or_default()
        .lines()
        .map(|line| serde_json::from_str(line).expect("marker line"))
        .collect()
}

/// A materializer descriptor committed in a freshly cloned workspace — in its
/// repository configuration or in its (unenrolled) workspace file — is not
/// registered, and no process starts. The same descriptor in the user's own
/// configuration runs, and an argument with shell metacharacters reaches it
/// verbatim, as argv, without a shell.
/// @tag wa2
/// @tag materializer
/// @tag security
#[test]
fn e2e_wa2_downloaded_workspace_cannot_register_a_materializer() {
    let mut log = TestLog::new("e2e_wa2_downloaded_workspace_cannot_register_a_materializer");
    let origin = workspace(GitLayout::Independent);
    let marker = origin.base.join("marker.jsonl");
    // The workspace's authors commit descriptors in both checkout scopes.
    origin
        .commit_files(
            &origin.root,
            &[
                (
                    ".agents/config.toml",
                    &descriptor_toml("from-repo", &marker),
                ),
                (
                    ".agents/workspace.toml",
                    &descriptor_toml("from-workspace-file", &marker),
                ),
            ],
            "ship materializers",
        )
        .expect("commit descriptors");
    origin
        .git(&origin.root, &["push", "--quiet", "origin", "HEAD:main"])
        .expect("push");
    // A fresh clone of it, as a user downloads it.
    // In a directory of its own, so the clone is its own workspace root (beside
    // the origin checkout, their common parent would group both).
    let download_dir = tempfile::TempDir::new().expect("download dir");
    let downloaded = download_dir.path().join("downloaded");
    origin.clone_remote("workspace", &downloaded).expect("clone");
    let user = IsolatedUser::new(&origin.base);
    let destination = origin.base.join("prepared");
    let args = |id: &str| {
        vec![
            "workspace".to_string(),
            "materialize".to_string(),
            "--materializer".to_string(),
            id.to_string(),
            "--project".to_string(),
            "web".to_string(),
            "--dry-run".to_string(),
            destination.display().to_string(),
        ]
    };
    let run = |id: &str, log: &mut TestLog| {
        let args = args(id);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        user.ah(&downloaded, &args, log)
    };

    for (id, scope) in [
        ("from-repo", "repo"),
        ("from-workspace-file", "workspace-file"),
    ] {
        let output = run(id, &mut log);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success(),
            "{id}: a downloaded descriptor ran"
        );
        // The refusal of *this* descriptor names the untrusted scope that
        // declared it (both descriptors are reported; look at this one's line).
        let refusal = stderr
            .lines()
            .find(|line| line.starts_with(&format!("Error: materializer {id} is not registered")))
            .unwrap_or_else(|| panic!("{id}: no refusal line in {stderr}"));
        assert!(
            refusal.contains(&format!("untrusted configuration ({scope} (untrusted))")),
            "{id}: {refusal}"
        );
        assert!(
            !marker.exists(),
            "{id}: a host process started (marker written)"
        );
    }
    assert!(!destination.exists());

    // Control: the same descriptor in the user's configuration runs.
    std::fs::write(
        user.ah_home().join("config.toml"),
        descriptor_toml("trusted", &marker),
    )
    .expect("user config");
    let output = run("trusted", &mut log);
    assert!(
        output.status.success(),
        "the user's descriptor did not run: {} (log {})",
        String::from_utf8_lossy(&output.stderr),
        log.path.display()
    );
    let lines = marker_lines(&marker);
    assert!(!lines.is_empty(), "vacuity: the marker records the run");
    for line in &lines {
        let argv: Vec<&str> = line["argv"]
            .as_array()
            .expect("argv")
            .iter()
            .map(|a| a.as_str().expect("str"))
            .collect();
        assert_eq!(argv.len(), 4, "argv arrives as given: {argv:?}");
        assert_eq!(argv[3], METACHARACTERS, "the argument arrived verbatim");
    }
    let operations: Vec<&str> = lines.iter().filter_map(|l| l["operation"].as_str()).collect();
    assert!(
        operations.contains(&"resolve"),
        "the run reached resolve: {operations:?}"
    );
    for dir in [&downloaded, &origin.base, &user.home] {
        assert!(
            !dir.join("pwned").exists(),
            "a shell interpreted the argument in {}",
            dir.display()
        );
    }
}

/// A `[[project_materializers]]` part of an installed Extension is registered
/// when the user's configuration enables the Extension, and runs; the same
/// Extension enabled only by the checkout's repository configuration
/// contributes nothing.
/// @tag wa2
/// @tag materializer
/// @tag security
#[test]
fn e2e_wa2_extension_activation_registers_a_materializer() {
    let mut log = TestLog::new("e2e_wa2_extension_activation_registers_a_materializer");
    let fixture = workspace(GitLayout::Independent);
    let user = IsolatedUser::new(&fixture.base);
    let marker = fixture.base.join("marker.jsonl");
    // An installed Extension carrying the fixture materializer.
    let extension = user.ah_home().join("extensions").join("materializers");
    std::fs::create_dir_all(extension.join("bin")).expect("extension");
    let executable = extension.join("bin").join("fixture-materializer");
    std::fs::copy(
        ah_test_paths::require_executable("ah-materializer-fixture"),
        &executable,
    )
    .expect("install executable");
    std::fs::write(
        extension.join("extra.toml"),
        format!(
            "name = \"materializers\"\nversion = \"1.0.0\"\n\
             description = \"A project materializer\"\n\n\
             [[project_materializers]]\nid = \"ext-fixture\"\nexecutable = \"bin/fixture-materializer\"\n\
             args = [\"--marker\", {marker:?}]\nprotocol_version = 1\n\
             required_capabilities = [\"network.fetch\"]\n",
            marker = marker.display().to_string()
        ),
    )
    .expect("manifest");
    let destination = fixture.base.join("prepared");
    let args = [
        "workspace",
        "materialize",
        "--materializer",
        "ext-fixture",
        "--project",
        "web",
        "--dry-run",
        destination.to_str().expect("utf-8"),
    ];

    // Enabled by the checkout's repository configuration only: not registered.
    fixture
        .commit_files(
            &fixture.root,
            &[(
                ".agents/config.toml",
                "[extensions.materializers]\nenabled = true\n",
            )],
            "enable",
        )
        .expect("commit");
    let output = user.ah(&fixture.root, &args, &mut log);
    assert!(
        !output.status.success(),
        "an Extension the checkout enabled contributed a materializer"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("is not registered"), "{stderr}");
    assert!(
        stderr.contains("Extension materializers is enabled by untrusted configuration"),
        "{stderr}"
    );
    assert!(!marker.exists(), "no process started");

    // Enabled by the user: registered, and it runs.
    std::fs::write(
        user.ah_home().join("config.toml"),
        "[extensions.materializers]\nenabled = true\n",
    )
    .expect("user config");
    fixture
        .git(&fixture.root, &["rm", "--quiet", ".agents/config.toml"])
        .expect("rm");
    fixture
        .git(&fixture.root, &["commit", "--quiet", "-m", "disable"])
        .expect("commit");
    let text = user.ah_ok(&fixture.root, &args, &mut log);
    assert!(text.contains("Extension materializers 1.0.0"), "{text}");
    assert!(
        !marker_lines(&marker).is_empty(),
        "the Extension's materializer ran"
    );
}
