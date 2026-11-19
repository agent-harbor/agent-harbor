// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3: server-side preparation under an admitted contract
//! (`ah_execution_profiles::preparation`; `specs/Workspace-Repositories.md`
//! § "Server-side preparation under the admitted contract"), with the
//! conforming plain Git adapter (`ah-git-materializer`), confined, against a
//! real credentialed Git remote.
//!
//! The refusals decided before any materializer runs (an unconfined
//! preparer, no closure, another materializer, an unrecorded or changed
//! snapshot, a plan that is not the pinned closure) are unit tests in
//! `crates/ah-execution-profiles/src/preparation.rs`. These need the adapter
//! and the remote:
//!
//! - the preparation fetches only the closure, with the released credential:
//!   a credentialed repository outside the closure is never contacted;
//! - a closure repository whose reference the contract does not release is
//!   refused by the broker, and nothing is published;
//! - a pinned commit the remote no longer serves refuses the preparation.
//!
//! # Mocks
//!
//! None of AH's code is replaced. The credentialed remote is real Git smart
//! HTTP: `git http-backend` behind the minimal Basic-authentication front of
//! `ah_repo::test_helpers::git_http` (no HTTP server ships in the development
//! environment, and Git sends a credential only to an HTTP(S) remote that
//! asks for one). The contract is built from the real plan of the recorded
//! snapshot, as admission seals it (`ah_rest_server::admission` itself needs
//! a database and a server, which the WA3 end-to-end tests in
//! `acp-client-runs-scenario` exercise); the credential source is an
//! in-memory map standing in for the server's credential store, which is
//! tested on its own (`ah_project_materializer::credential_store`).
//!
//! The fixture lives below the target directory, not `/tmp`: the sandbox
//! replaces `/tmp` with a private mount.

#![cfg(target_os = "linux")]

use ah_execution_profiles::preparation::{
    ContractPreparationError, contract_preparer_options, prepare_contract_workspace,
};
use ah_process_output::ReliableOutput;
use ah_project_materializer::protocol::{PROTOCOL_VERSION, ResolutionSnapshot, SourceSpec};
use ah_project_materializer::registry::{DescriptorOrigin, ProjectMaterializerDescriptor};
use ah_project_materializer::{
    CredentialGrant, CredentialRelease, CredentialSource, EffectObserver, PreparerDirs,
    PreparerEffect, PreparerOptions, ProjectMaterializerClient, ProjectMaterializerPreparer,
    RepositoryCredential, ResolveScope, capability,
};
use ah_repo::test_helpers::git_http::GitHttpServer;
use ah_rest_api_contract::execution_profiles::{
    ContractClosure, ContractGrants, ContractRepository, ExecutionContract,
};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const MEMBERSHIP: &str = ".agents/projects.toml";
const RELEASED: &str = "acme-git";
const UNRELEASED: &str = "other-ref";
const USER: &str = "bot";
const SECRET: &str = "wa3-remote-secret";

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("test-logs").join("wa3");
        std::fs::create_dir_all(&dir).expect("log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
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

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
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

const IDENTITY: &[&str] = &[
    "-c",
    "user.name=WA3",
    "-c",
    "user.email=wa3@example.invalid",
    "-c",
    "commit.gpgsign=false",
];

/// Commit `files` in the repository at `dir`; the new commit.
fn commit(dir: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("parent dir");
        std::fs::write(&path, text).expect("file");
    }
    git(dir, &["add", "--all"]);
    let mut args = IDENTITY.to_vec();
    args.extend(["commit", "--quiet", "-m", message]);
    git(dir, &args);
    git(dir, &["rev-parse", "HEAD"])
}

/// The host fails this test rather than skipping it when it cannot create
/// the sandbox's namespaces: the claims are about the confined fetch.
fn require_sandbox() {
    use nix::sched::{CloneFlags, unshare};
    use std::os::unix::process::CommandExt as _;
    let flags = CloneFlags::CLONE_NEWUSER | CloneFlags::CLONE_NEWNS | CloneFlags::CLONE_NEWNET;
    let mut probe = Command::new("sh");
    probe.args(["-c", "exit 0"]);
    // SAFETY: only the unshare(2) syscall runs in the forked child before exec.
    unsafe {
        probe.pre_exec(move || unshare(flags).map_err(std::io::Error::from));
    }
    let status = probe.status();
    assert!(
        status.as_ref().is_ok_and(|status| status.success()),
        "this host cannot create unprivileged user namespaces, which the confined preparer \
         needs: {status:?}"
    );
}

/// The server's credential store of this test: both references, of which a
/// contract releases what its grants say.
#[derive(Debug)]
struct Store;

impl CredentialSource for Store {
    fn credential(&self, reference: &str) -> Option<RepositoryCredential> {
        [RELEASED, UNRELEASED].contains(&reference).then(|| RepositoryCredential {
            username: USER.to_string(),
            secret: SECRET.to_string(),
        })
    }
}

fn plain_git() -> ProjectMaterializerDescriptor {
    ProjectMaterializerDescriptor {
        id: "plain-git".to_string(),
        argv: vec![env!("CARGO_BIN_EXE_ah-git-materializer").to_string()],
        protocol_version: PROTOCOL_VERSION,
        config: None,
        required_capabilities: vec![
            capability::NETWORK_FETCH.to_string(),
            capability::CREDENTIALS_REPOSITORY.to_string(),
        ],
        origin: DescriptorOrigin::Builtin,
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime")
}

/// Two credentialed repositories behind one remote — `secret` (`acme-git`),
/// `vault2` (`other-ref`) — in a workspace whose project `vault` is `secret`
/// alone and `vault-all` both, resolved once at enrollment.
struct Environment {
    log: TestLog,
    _base: tempfile::TempDir,
    base: PathBuf,
    http_root: PathBuf,
    remote: GitHttpServer,
    dirs: PreparerDirs,
    snapshot: ResolutionSnapshot,
    secret_head: String,
}

impl Environment {
    fn new(name: &str) -> Self {
        require_sandbox();
        let mut log = TestLog::new(name);
        let base = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("base dir");
        let base_path = std::fs::canonicalize(base.path()).expect("base");
        let home = base_path.join("home");
        let tmp = base_path.join("tmp");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::create_dir_all(&tmp).expect("tmp");
        let global = home.join("gitconfig");
        std::fs::write(&global, "").expect("global git config");
        // SAFETY: nextest runs each test in its own process; set before any
        // thread that reads the environment exists.
        unsafe {
            std::env::set_var("TMPDIR", &tmp);
            std::env::set_var("HOME", &home);
            std::env::set_var("GIT_CONFIG_GLOBAL", &global);
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GIT_TERMINAL_PROMPT", "0");
        }

        let http_root = base_path.join("http");
        std::fs::create_dir_all(&http_root).expect("http root");
        let mut heads = Vec::new();
        for name in ["secret", "vault2"] {
            git(
                &http_root,
                &[
                    "init",
                    "--quiet",
                    "--bare",
                    "--initial-branch=main",
                    &format!("{name}.git"),
                ],
            );
            let seed = base_path.join(format!("{name}-seed"));
            std::fs::create_dir_all(&seed).expect("seed");
            git(&seed, &["init", "--quiet", "--initial-branch=main"]);
            let head = commit(&seed, &[("file.txt", &format!("{name}\n"))], name);
            let bare = http_root.join(format!("{name}.git"));
            git(
                &seed,
                &["push", "--quiet", &bare.display().to_string(), "HEAD:main"],
            );
            heads.push(head);
        }
        let remote = GitHttpServer::start(&http_root, USER, SECRET);

        let source = base_path.join("workspace");
        std::fs::create_dir_all(&source).expect("workspace");
        git(&source, &["init", "--quiet", "--initial-branch=main"]);
        let membership = format!(
            "[repositories.secret]\npath = \"secret\"\nurl = \"{}\"\nref = \"main\"\n\
             credential = \"{RELEASED}\"\n\n\
             [repositories.vault2]\npath = \"vault2\"\nurl = \"{}\"\nref = \"main\"\n\
             credential = \"{UNRELEASED}\"\n\n\
             [projects.vault]\nrepositories = [\"secret\"]\n\n\
             [projects.vault-all]\nrepositories = [\"secret\", \"vault2\"]\n",
            remote.url("secret"),
            remote.url("vault2"),
        );
        commit(&source, &[(MEMBERSHIP, &membership)], "vaults");

        // Enrollment: the operator resolves once, with both credentials.
        let dirs = PreparerDirs {
            cache_dir: base_path.join("materializer/cache"),
            state_dir: base_path.join("materializer/state"),
        };
        let enrollment = ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(plain_git()).expect("client"),
            dirs.clone(),
            PreparerOptions {
                credentials: Some(CredentialRelease::new(
                    Arc::new(Store),
                    [RELEASED.to_string(), UNRELEASED.to_string()],
                )),
                ..PreparerOptions::default()
            },
        );
        let scope = ResolveScope {
            repositories: ["secret", "vault2"]
                .iter()
                .zip([RELEASED, UNRELEASED])
                .map(|(name, reference)| CredentialGrant {
                    reference: reference.to_string(),
                    url: remote.url(name),
                })
                .collect(),
        };
        let snapshot = runtime()
            .block_on(enrollment.resolve_scoped(
                &SourceSpec {
                    repository: source.display().to_string(),
                    revision: "HEAD".to_string(),
                },
                &scope,
            ))
            .expect("resolve at enrollment");
        log.line(format!(
            "snapshot {} of {}",
            snapshot.id, snapshot.source.commit
        ));
        Self {
            log,
            _base: base,
            base: base_path,
            http_root,
            remote,
            dirs,
            snapshot,
            secret_head: heads[0].clone(),
        }
    }

    /// The contract admission seals for `project`: its closure from the
    /// recorded snapshot's plan, releasing `released`.
    fn contract(&self, project: &str, released: &[&str]) -> ExecutionContract {
        let planner = ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(plain_git()).expect("client"),
            self.dirs.clone(),
            PreparerOptions::default(),
        );
        let projects = vec![project.to_string()];
        let plan = runtime()
            .block_on(planner.plan(&self.snapshot, &projects, None))
            .expect("plan")
            .plan;
        ExecutionContract {
            schema_version: 1,
            profile: None,
            profile_revision: None,
            fields: Default::default(),
            workspace: None,
            sandbox: None,
            closure: Some(ContractClosure {
                materializer: "plain-git".to_string(),
                snapshot_id: self.snapshot.id.clone(),
                source_commit: self.snapshot.source.commit.clone(),
                projects,
                repositories: plan
                    .repositories
                    .iter()
                    .map(|repo| ContractRepository {
                        id: repo.id.clone(),
                        path: repo.path.clone(),
                        commit: repo.commit.clone(),
                        reasons: repo.reasons.iter().map(ToString::to_string).collect(),
                    })
                    .collect(),
            }),
            grants: ContractGrants {
                materialization_credentials: released.iter().map(|r| r.to_string()).collect(),
                ..ContractGrants::default()
            },
            launch_slot: None,
            llm_policy: None,
            contraction: None,
            policy_revision: String::new(),
        }
    }

    /// Prepare `contract` into `<base>/sessions/<name>` as a server does;
    /// the outcome and the number of credential requests the broker refused.
    fn prepare(
        &mut self,
        contract: &ExecutionContract,
        name: &str,
    ) -> (Result<PathBuf, ContractPreparationError>, usize, PathBuf) {
        let refused = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&refused);
        let observer = EffectObserver::new(move |effect| {
            if let PreparerEffect::CredentialsRefused(n) = effect {
                counted.fetch_add(n, Ordering::SeqCst);
            }
        });
        let preparer = ProjectMaterializerPreparer::new(
            ProjectMaterializerClient::new(plain_git()).expect("client"),
            self.dirs.clone(),
            contract_preparer_options(contract, Arc::new(Store), Vec::new(), Some(observer)),
        );
        let destination = self.base.join("sessions").join(name);
        let outcome = runtime()
            .block_on(prepare_contract_workspace(
                &preparer,
                contract,
                &destination,
            ))
            .map(|prepared| prepared.destination);
        self.log.line(format!("{name}: {outcome:?}"));
        (outcome, refused.load(Ordering::SeqCst), destination)
    }

    /// `(authorized, refused)` requests the remote served for `repository`.
    fn requests(&self, repository: &str) -> (usize, usize) {
        self.remote.stats.for_repository(repository)
    }
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The closure only, at its pinned commit, with its released credential; the
/// credentialed repository outside the closure is never contacted, and the
/// cache the enrollment's resolve filled is not written.
#[test]
fn contract_preparation_fetches_only_the_closure() {
    let mut env = Environment::new("contract_preparation_fetches_only_the_closure");
    let contract = env.contract("vault", &[RELEASED]);
    let secret_before = env.requests("secret");
    let vault2_before = env.requests("vault2");
    let (outcome, refused, destination) = env.prepare(&contract, "closure-only");
    let prepared = outcome.expect("the closure is prepared");
    assert_eq!(prepared, destination);
    assert_eq!(entries(&destination), vec!["secret"]);
    assert_eq!(
        git(&destination.join("secret"), &["rev-parse", "HEAD"]),
        env.secret_head
    );
    assert_eq!(refused, 0);
    let secret_after = env.requests("secret");
    assert!(
        secret_after.0 > secret_before.0,
        "secret was fetched with its released credential: {secret_before:?} -> {secret_after:?}"
    );
    assert_eq!(
        env.requests("vault2"),
        vault2_before,
        "vault2 is outside the closure"
    );
}

/// A closure repository whose reference the contract does not release gets
/// no credential: the broker refuses it, the preparation fails and nothing
/// is published.
#[test]
fn contract_preparation_refuses_a_closure_credential_the_contract_does_not_release() {
    let mut env = Environment::new(
        "contract_preparation_refuses_a_closure_credential_the_contract_does_not_release",
    );
    // A contract admission would refuse (`credential-not-released`): the
    // closure needs `other-ref`, which it does not release.
    let contract = env.contract("vault-all", &[RELEASED]);
    let vault2_before = env.requests("vault2");
    let (outcome, refused, destination) = env.prepare(&contract, "unreleased");
    let error = outcome.expect_err("vault2's reference is not released");
    assert!(
        matches!(error, ContractPreparationError::Preparer(_)),
        "{error}"
    );
    assert!(
        refused > 0,
        "the broker refused vault2's credential request: {error}"
    );
    let vault2_after = env.requests("vault2");
    assert_eq!(
        vault2_after.0, vault2_before.0,
        "no credential reached the remote for vault2"
    );
    assert!(
        vault2_after.1 > vault2_before.1,
        "Git asked for vault2 and was refused"
    );
    assert!(!destination.exists(), "nothing is published");

    // Negative control: releasing the reference prepares both.
    let contract = env.contract("vault-all", &[RELEASED, UNRELEASED]);
    let (outcome, refused, destination) = env.prepare(&contract, "released");
    outcome.expect("both references released");
    assert_eq!(refused, 0);
    assert_eq!(entries(&destination), vec!["secret", "vault2"]);
}

/// A pinned commit the remote no longer serves (its branch rewritten and the
/// old commit pruned) refuses the preparation instead of materializing
/// anything else; the same contract prepared before the rewrite.
#[test]
fn contract_preparation_refuses_a_pinned_commit_the_remote_no_longer_serves() {
    let mut env = Environment::new(
        "contract_preparation_refuses_a_pinned_commit_the_remote_no_longer_serves",
    );
    let contract = env.contract("vault", &[RELEASED]);
    let (outcome, _, _) = env.prepare(&contract, "before-rewrite");
    outcome.expect("the pinned commit is served");

    // Rewrite `main` on the remote to an unrelated commit and prune the
    // pinned one (the test's own bare repository, nothing shared).
    let rewrite = env.base.join("rewrite");
    std::fs::create_dir_all(&rewrite).expect("rewrite");
    git(&rewrite, &["init", "--quiet", "--initial-branch=main"]);
    let moved = commit(&rewrite, &[("file.txt", "rewritten\n")], "rewritten");
    let bare = env.http_root.join("secret.git");
    git(
        &rewrite,
        &[
            "push",
            "--quiet",
            "--force",
            &bare.display().to_string(),
            "HEAD:main",
        ],
    );
    git(&bare, &["reflog", "expire", "--expire=now", "--all"]);
    git(&bare, &["gc", "--quiet", "--prune=now"]);
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&bare)
            .args(["cat-file", "-e", &format!("{}^{{commit}}", env.secret_head)])
            .reliable_output()
            .is_ok_and(|output| !output.status.success()),
        "the pinned commit must be gone from the remote"
    );
    env.log.line(format!("secret moved to {moved}"));

    let (outcome, _, destination) = env.prepare(&contract, "after-rewrite");
    let error = outcome.expect_err("the pinned commit is gone");
    assert!(
        matches!(error, ContractPreparationError::Preparer(_)),
        "{error}"
    );
    assert!(!destination.exists(), "nothing is published: {error}");
}
