// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! #664: the user information of a repository URL
//! (`https://user:secret@host/repo`) never reaches an error or a log line of
//! the plain Git adapter.
//!
//! Every failing path that can carry a repository URL is driven with [`URL`]
//! (or, where noted, a URL with the same user information), and what comes
//! back is searched for [`SECRET`]: the errors of the library (`git`,
//! `default_track`, `Membership`, `GitMaterializer`), and the stdout and
//! stderr of both binaries. Where an error names the repository, it must
//! still name it, without the user information ([`REDACTED`]).
//!
//! # Mocks
//!
//! None: real Git runs every operation. The tests stay off the network by
//! having Git rewrite [`URL`] to a local path with `url.<base>.insteadOf`
//! (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-urlltbasegtinsteadOf>):
//! in process, through the configuration of the cache repository the
//! operation runs in, which the test creates first; for the binaries, through
//! `GIT_CONFIG_COUNT` (<https://git-scm.com/docs/git-config#ENVIRONMENT>), set
//! on the child alone. `git clone` reads no repository's configuration, so an
//! in-process clone is given a `file://` URL with the same user information
//! instead, which Git ignores for a local repository.
//!
//! The tests use POSIX paths and `sh`, so the file is Unix-only; the
//! redaction itself is tested on every platform by `git::tests`.

#![cfg(unix)]

use ah_git_materializer::membership::{DEFAULT_MEMBERSHIP_PATH, Membership};
use ah_git_materializer::{
    GitMaterializer, NAME, SnapshotData, cache_repo, default_track, git, plan_from,
};
use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use ah_project_materializer::adapter::ProjectMaterializerAdapter;
use ah_project_materializer::protocol::{
    DescribeParams, ErrorCode, MaterializeParams, PROTOCOL_VERSION, Plan, PlanParams,
    ProtocolError, ResolutionSnapshot, ResolveParams, ResolvedSource, SourceSpec,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The repository URL of #664: its user information is `user:secret`.
const URL: &str = "https://user:secret@host/repo";
/// What no error or log line may contain.
const SECRET: &str = "secret";
/// [`URL`] without its user information, as an error names it.
const REDACTED: &str = "https://host/repo";
/// A full commit ID that no repository of these tests has.
const ABSENT_COMMIT: &str = "1111111111111111111111111111111111111111";

/// A per-test log under the target directory, named on failure only.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("test-logs")
            .join("url-userinfo-redaction");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    /// Log what `path` reported, and check it: it carries no user
    /// information, and it names `names` (the repository's URL without user
    /// information) when given.
    fn check(&mut self, path: &str, reported: &str, names: Option<&str>) {
        self.line(format!("{path}: {reported}"));
        assert!(
            !reported.contains(SECRET),
            "{path}: the URL's user information leaked: {reported}"
        );
        if let Some(url) = names {
            assert!(
                reported.contains(url),
                "{path}: the error no longer names the repository {url}: {reported}"
            );
        }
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

/// Run `git args…` in `dir` for a test's own setup, with no user or system
/// configuration (no signing, no hooks of the host's), and return its stdout.
/// Panics when Git fails.
fn setup_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Redaction Test",
            "-c",
            "user.email=redaction@example.invalid",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .reliable_output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository at `dir` with one commit on `main` holding `files`; returns
/// the commit.
fn repository(dir: &Path, files: &[(&str, &str)]) -> String {
    std::fs::create_dir_all(dir).expect("repository directory");
    setup_git(dir, &["init", "--quiet", "--initial-branch=main"]);
    for (path, text) in files {
        let file = dir.join(path);
        std::fs::create_dir_all(file.parent().expect("a parent")).expect("file directory");
        std::fs::write(&file, text).expect("file");
    }
    setup_git(dir, &["add", "--all"]);
    setup_git(
        dir,
        &["commit", "--quiet", "--allow-empty", "--message", "one"],
    );
    setup_git(dir, &["rev-parse", "HEAD"])
}

/// The bare repository `cache`, created here as a cache repository the
/// adapter then finds, in which Git fetches `target` (a local path) when
/// told [`URL`].
fn cache_rewriting_url(cache: &Path, target: &Path) {
    std::fs::create_dir_all(cache).expect("cache directory");
    setup_git(cache, &["init", "--quiet", "--bare"]);
    setup_git(
        cache,
        &[
            "config",
            &format!("url.{}.insteadOf", target.display()),
            URL,
        ],
    );
}

/// The `file://` URL of the local repository `path`, with [`URL`]'s user
/// information.
fn file_url(path: &Path) -> String {
    format!("file://user:{SECRET}@{}", path.display())
}

/// `file_url(path)` as an error names it: without the user information.
fn file_url_redacted(path: &Path) -> String {
    format!("file://{}", path.display())
}

/// A membership file with the one repository `app` (project `web`) at `url`,
/// with the extra `app` keys `extra`.
fn membership(url: &str, extra: &str) -> String {
    format!(
        "[repositories.app]\npath = \"app\"\nurl = \"{url}\"\n{extra}\n\
         [projects.web]\nrepositories = [\"app\"]\n"
    )
}

/// The snapshot data that pins `app` of [`membership`]`(url, "")` to `commit`.
fn snapshot_data(url: &str, commit: &str) -> SnapshotData {
    SnapshotData {
        membership_path: DEFAULT_MEMBERSHIP_PATH.to_string(),
        membership: Membership::parse(&membership(url, "")).expect("membership"),
        pins: BTreeMap::from([("app".to_string(), commit.to_string())]),
        track: BTreeMap::new(),
        directories: BTreeMap::new(),
    }
}

/// A snapshot of the plain Git adapter with `data`, the way a preparer passes
/// one back to `plan`.
fn snapshot(data: Value, commit: &str) -> ResolutionSnapshot {
    ResolutionSnapshot {
        id: format!("sha256:{}", "0".repeat(64)),
        materializer: NAME.to_string(),
        source: ResolvedSource {
            repository: "/workspace-source".to_string(),
            revision: "main".to_string(),
            commit: commit.to_string(),
        },
        data,
    }
}

/// The plan of project `web` over `snapshot_data(url, commit)`.
fn plan_of(url: &str, commit: &str) -> Plan {
    plan_from(
        &snapshot_data(url, commit),
        &format!("sha256:{}", "0".repeat(64)),
        &["web".to_string()],
        None,
        None,
    )
    .expect("plan")
}

fn resolve_params(repository: &str, cache_dir: &Path) -> ResolveParams {
    ResolveParams {
        source: SourceSpec {
            repository: repository.to_string(),
            revision: "main".to_string(),
        },
        cache_dir: cache_dir.display().to_string(),
    }
}

/// Check a refused adapter operation: its code is `code`, and its message
/// passes [`TestLog::check`].
fn check_refusal(
    log: &mut TestLog,
    path: &str,
    error: ProtocolError,
    code: ErrorCode,
    names: Option<&str>,
) {
    log.check(path, &error.message, names);
    assert_eq!(error.code, code, "{path}: {error:?}");
}

/// The Git operations (`git.rs`) and `default_track`: every failing path
/// that can name the URL, by its arguments or by Git's own stderr.
#[test]
fn git_operations_never_report_the_url_userinfo() {
    let mut log = TestLog::new("git-operations");
    let temp = tempfile::tempdir().expect("temporary directory");
    let root = temp.path();
    let source = root.join("source");
    let commit = repository(&source, &[]);
    let missing = root.join("missing.git");
    let unreachable = root.join("unreachable.git");
    cache_rewriting_url(&unreachable, &missing);
    let reachable = root.join("reachable.git");
    cache_rewriting_url(&reachable, &source);
    // A transport whose own message repeats a URL with its user information,
    // as Git's stderr may: there the URL is in stderr alone, not in the
    // arguments.
    let echoing = root.join("echoing.git");
    std::fs::create_dir_all(&echoing).expect("cache directory");
    setup_git(&echoing, &["init", "--quiet", "--bare"]);
    setup_git(&echoing, &["config", "ssh.variant", "simple"]);
    setup_git(
        &echoing,
        &[
            "config",
            "core.sshCommand",
            &format!("sh -c 'echo fatal: cannot reach {URL} >&2; exit 128' --"),
        ],
    );

    // The control: through the same cache and URL, Git does reach the
    // repository, so each failure below is the one its name says.
    assert_eq!(
        git::fetch_pin(&reachable, URL, "main").expect("the control fetches main"),
        commit
    );

    let failures = [
        (
            "fetch_pin: the URL names no repository",
            git::fetch_pin(&unreachable, URL, "main").map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "fetch_pin: the commit is not reachable from the URL",
            git::fetch_pin(&reachable, URL, ABSENT_COMMIT).map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "remote_head_branch",
            git::remote_head_branch(&unreachable, URL).map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "remote_has_branch",
            git::remote_has_branch(&unreachable, URL, "main").map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "default_track: the remote's HEAD",
            default_track(&unreachable, URL, "HEAD").map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "default_track: a branch ref",
            default_track(&unreachable, URL, "main").map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "Git's stderr repeats a URL",
            git::remote_head_branch(&echoing, "ssh://host/repo").map(|_| ()),
            Some(REDACTED.to_string()),
        ),
        (
            "clone_at: the URL names no repository",
            git::clone_at(&file_url(&missing), &commit, &root.join("clone-1")),
            Some(file_url_redacted(&missing)),
        ),
        (
            "clone_at: the commit is not in the clone",
            git::clone_at(&file_url(&source), ABSENT_COMMIT, &root.join("clone-2")),
            None,
        ),
    ];
    for (path, outcome, names) in failures {
        let error = outcome.expect_err(path);
        log.check(path, &error, names.as_deref());
    }
}

/// The adapter's operations, in process (`lib.rs`, `membership.rs`): every
/// failing path that can name a repository URL, as a protocol error.
#[test]
fn adapter_operations_never_report_the_url_userinfo() {
    let mut log = TestLog::new("adapter-operations");
    let temp = tempfile::tempdir().expect("temporary directory");
    let root = temp.path();
    let missing = root.join("missing.git");
    let member = root.join("member");
    let commit = repository(&member, &[]);
    let adapter = GitMaterializer;
    let config = json!({});

    // resolve: [`URL`] is the workspace source, and names no repository.
    let cache = root.join("cache-source");
    cache_rewriting_url(&cache_repo(&cache, "sources", URL), &missing);
    let error = adapter
        .resolve(&config, resolve_params(URL, &cache))
        .expect_err("the source URL names no repository");
    check_refusal(
        &mut log,
        "resolve: the source",
        error,
        ErrorCode::ResolveFailed,
        Some(REDACTED),
    );

    // resolve: [`URL`] is a member's `url` in the source's membership file.
    let members = [
        (
            "resolve: a member's URL names no repository",
            membership(URL, "ref = \"main\""),
            Some(&missing),
            ErrorCode::ResolveFailed,
            Some(REDACTED),
        ),
        (
            "resolve: a member's commit is not reachable from its URL",
            membership(URL, &format!("ref = \"{ABSENT_COMMIT}\"")),
            Some(&member),
            ErrorCode::ResolveFailed,
            Some(REDACTED),
        ),
        (
            "resolve: the membership file does not parse on the url line",
            format!("[repositories.app]\npath = \"app\"\nurl = \"{URL}\" trailing\n"),
            None,
            ErrorCode::InvalidMembership,
            Some(REDACTED),
        ),
        (
            "resolve: a member's url is invalid",
            membership(&format!("-{URL}"), ""),
            None,
            ErrorCode::InvalidMembership,
            Some(REDACTED),
        ),
    ];
    for (index, (path, text, rewrite_to, code, names)) in members.into_iter().enumerate() {
        let source = root.join(format!("source-{index}"));
        repository(&source, &[(DEFAULT_MEMBERSHIP_PATH, text.as_str())]);
        let cache = root.join(format!("cache-{index}"));
        if let Some(target) = rewrite_to {
            cache_rewriting_url(&cache_repo(&cache, "repositories", URL), target);
        }
        let params = resolve_params(&source.display().to_string(), &cache);
        let error = adapter.resolve(&config, params).expect_err(path);
        check_refusal(&mut log, path, error, code, names);
        // `Membership` is a library of its own (`ah-cli` reads it): its
        // errors are redacted at the source, not only by `resolve`.
        if code == ErrorCode::InvalidMembership {
            let error = Membership::parse(&text).expect_err(path);
            log.check(&format!("{path} (Membership::parse)"), &error, names);
        }
    }

    // plan: [`URL`] stands where the snapshot data needs a repository table,
    // and serde quotes it.
    let mistyped = json!({
        "membership_path": DEFAULT_MEMBERSHIP_PATH,
        "membership": { "repositories": { "app": URL } },
        "pins": {},
    });
    let params = PlanParams {
        snapshot: snapshot(mistyped, &commit),
        projects: Vec::new(),
        repositories: None,
        paths: None,
    };
    let error = adapter.plan(&config, params).expect_err("mistyped snapshot data");
    check_refusal(
        &mut log,
        "plan: mistyped snapshot data",
        error,
        ErrorCode::InvalidRequest,
        Some(REDACTED),
    );

    // plan: the snapshot's membership has an invalid url (written as JSON:
    // `Membership::parse` would refuse it).
    let invalid = json!({
        "membership_path": DEFAULT_MEMBERSHIP_PATH,
        "membership": {
            "repositories": { "app": { "path": "app", "url": format!("-{URL}") } },
            "projects": { "web": { "repositories": ["app"] } },
        },
        "pins": { "app": commit },
    });
    let params = PlanParams {
        snapshot: snapshot(invalid, &commit),
        projects: vec!["web".to_string()],
        repositories: None,
        paths: None,
    };
    let error = adapter.plan(&config, params).expect_err("an invalid url");
    check_refusal(
        &mut log,
        "plan: an invalid url in the snapshot",
        error,
        ErrorCode::InvalidMembership,
        Some(REDACTED),
    );

    // materialize: a planned repository's URL names no repository.
    let destination = root.join("destination");
    std::fs::create_dir_all(&destination).expect("destination");
    let params = MaterializeParams {
        plan: plan_of(&file_url(&missing), &commit),
        destination: destination.display().to_string(),
        invocation_key: "redaction".to_string(),
    };
    let error = adapter.materialize(&config, params).expect_err("no repository");
    check_refusal(
        &mut log,
        "materialize: the URL names no repository",
        error,
        ErrorCode::MaterializeFailed,
        Some(file_url_redacted(&missing).as_str()),
    );

    // Any operation: a configuration that is [`URL`] rather than a table,
    // which serde quotes.
    let error = adapter
        .describe(&json!(URL), DescribeParams {})
        .expect_err("a configuration that is not a table");
    check_refusal(
        &mut log,
        "describe: the configuration",
        error,
        ErrorCode::InvalidConfiguration,
        Some(REDACTED),
    );
}

/// Run `program args…` with `request` on stdin, as a preparer does, with Git
/// rewriting [`URL`] to `target` (a local path) through the child's
/// environment alone, and with no user or system Git configuration and no
/// askpass program, so no credential helper of the host answers. Returns the
/// exit code, stdout and stderr.
fn run(
    program: &str,
    args: &[&str],
    request: &Value,
    target: &Path,
) -> (Option<i32>, String, String) {
    let mut child = Command::new(program)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_COUNT", "1")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.{}.insteadOf", target.display()),
        )
        .env("GIT_CONFIG_VALUE_0", URL)
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the binary");
    // The request is small: written whole before the child answers, and
    // stdin is closed when the handle drops.
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(request.to_string().as_bytes())
        .expect("write the request");
    let output = child.reliable_wait_with_output().expect("wait for the binary");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Both binaries, run as a preparer runs them: neither the response
/// (stdout) nor stderr of a failing request carries the URL's user
/// information, and the error still names the repository.
#[test]
fn the_binaries_never_report_the_url_userinfo() {
    let mut log = TestLog::new("binaries");
    let temp = tempfile::tempdir().expect("temporary directory");
    let root = temp.path();
    let missing = root.join("missing.git");
    let commit = repository(&root.join("member"), &[]);
    let destination = root.join("destination");
    std::fs::create_dir_all(&destination).expect("destination");

    let resolve = json!({
        "protocol_version": PROTOCOL_VERSION,
        "operation": "resolve",
        "config": {},
        "params": {
            "source": { "repository": URL, "revision": "main" },
            "cache_dir": root.join("cache").display().to_string(),
        },
    });
    // The clone is rewritten too: the environment reaches every Git command.
    let materialize = json!({
        "protocol_version": PROTOCOL_VERSION,
        "operation": "materialize",
        "config": {},
        "params": {
            "plan": plan_of(URL, &commit),
            "destination": destination.display().to_string(),
            "invocation_key": "redaction",
        },
    });
    let plan = json!({
        "protocol_version": PROTOCOL_VERSION,
        "operation": "plan",
        "config": {},
        "params": {
            "snapshot": snapshot(
                json!({
                    "membership_path": DEFAULT_MEMBERSHIP_PATH,
                    "membership": { "repositories": { "app": URL } },
                    "pins": {},
                }),
                &commit,
            ),
            "projects": [],
        },
    });
    let adapter = env!("CARGO_BIN_EXE_ah-git-materializer");
    let fixture = env!("CARGO_BIN_EXE_ah-materializer-fixture");
    // The fixture's credential probe asks Git for the credential of a URL
    // whose user name is the token; with no password and no helper, Git
    // refuses, naming the URL.
    let probe = [
        "--fault",
        "read-credential",
        "--credential-url",
        "https://secret@host/repo",
    ];
    let runs: [(&str, &str, &[&str], &Value); 5] = [
        ("ah-git-materializer resolve", adapter, &[], &resolve),
        (
            "ah-git-materializer materialize",
            adapter,
            &[],
            &materialize,
        ),
        ("ah-git-materializer plan", adapter, &[], &plan),
        ("ah-materializer-fixture resolve", fixture, &[], &resolve),
        (
            "ah-materializer-fixture credential probe",
            fixture,
            &probe,
            &resolve,
        ),
    ];
    for (path, program, args, request) in runs {
        let (code, stdout, stderr) = run(program, args, request, &missing);
        log.line(format!("{path}: exit {code:?}"));
        log.check(&format!("{path}: stderr"), &stderr, None);
        log.check(&format!("{path}: stdout"), &stdout, Some(REDACTED));
        assert_eq!(
            code,
            Some(1),
            "{path}: a protocol error is exit 1: {stdout}"
        );
        let response: Value = serde_json::from_str(&stdout).expect("a JSON response");
        assert!(
            response["error"]["message"].is_string(),
            "{path}: an error response: {stdout}"
        );
    }
}
