// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression scenarios for the host-home snapshot leak (milestone HSL1,
//! `milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org`),
//! through the real `ah` binary against the **ZFS test pool** and this
//! checkout's snapshots daemon.
//!
//! The leak: `ah claude --no-sandbox --working-copy in-place --fs-snapshots
//! disable --home-isolation host` (the `ai --ah-lite` launch) installed a
//! `PostToolUse` hook running `ah agent fs snapshot`, which auto-detected ZFS
//! and took a retained snapshot of the WHOLE dataset containing the working
//! directory (the user's home) after every Bash/Edit call. Nothing collected
//! them without a per-user `ah` daemon, and `ah gc zfs-snapshots` could not
//! destroy them as an unprivileged user and still exited 0.
//!
//! Scenarios (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
//! snapshots are opt-in" and § "What a retained ZFS snapshot may capture";
//! `specs/Task-Resource-Management.md` § "Owner death and the leak GC";
//! `specs/CLI/gc.md` § "ah gc zfs-snapshots"):
//!
//! - S1: the ah-lite launch, with a stand-in `claude` that runs every
//!   `PostToolUse` hook it was given (and, like an older build's settings file,
//!   a stale snapshot hook), takes no snapshot.
//! - S2: the same launch without `--fs-snapshots` takes none either.
//! - S4: an opted-in snapshot of a working directory that is only a
//!   subdirectory of a dataset is refused; retained snapshots past the bounds
//!   whose owners died are collected by the next allocating process, with no
//!   `ah` daemon running.
//! - E: `ah gc zfs-snapshots --apply` destroys daemon-created retained
//!   snapshots as an unprivileged user (sudo unavailable), and a run with any
//!   failure exits non-zero.
//! - O (opt-in, in a dataset the session owns, so a snapshot that should not
//!   be taken is not also refused by the S4 bound): `--fs-snapshots disable`
//!   overrides a configured provider; `fs-snapshots = "disable"` in the
//!   configuration file takes nothing; the recorded `ai --ah-lite` launch
//!   (no `--no-record`) takes nothing and its turn-boundary activity hooks
//!   still reach the recorder and exit 0; an explicit or configured provider
//!   is the control, one snapshot per file-changing tool call;
//!   `ah agent fs snapshot` is a clean no-op under `--fs-snapshots disable`
//!   and under `AH_CONTINUOUS_SNAPSHOTS=off`, whatever is configured.
//! - V (`specs/ah-agent-record.md` § 8): in a dataset the session owns, the
//!   hook of a sandboxed session with no route to the daemon takes no snapshot
//!   and reports why to the recorder; the same hook outside a sandbox takes
//!   one and reports only that.
//! - P: an OpenCode launch that did not opt in writes no snapshot plugin
//!   (`.opencode/plugin/ah-snapshot.ts`) into the checkout it runs in.
//!
//! What is not real, and why: the agents. `claude` and `opencode` are
//! stand-ins pinned through `AH_CLAUDE_BINARY` / `AH_OPENCODE_BINARY`, because
//! tests must not run real agents or use real accounts. The Claude stand-in
//! runs the hook commands exactly as written in the settings the launch
//! handed it, the way Claude Code runs them (`sh -c`, in the session's working
//! directory, the hook input as JSON on stdin;
//! <https://docs.anthropic.com/en/docs/claude-code/hooks>). The OpenCode
//! stand-in only reports whether the plugin was in its project when it
//! started, which is what OpenCode would load
//! (<https://opencode.ai/docs/plugins/>). Scenario E also shims `sudo` and
//! `zfs destroy` to play the unprivileged operator (see
//! `unprivileged_operator`). Everything else is real: the `ah` launcher, the
//! capture wrapper and recorder of the recorded launch, `ah agent fs
//! snapshot`, the snapshots daemon and ZFS.
//!
//! Isolation: every object a test creates is tagged with a unique
//! `AH_DEPLOYMENT_ID`, so it counts, collects and cleans up only its own
//! snapshots even though other sessions use the same test dataset; `HOME`,
//! `AH_HOME`, the XDG directories and the owner registry are temporary; the
//! daemon socket is pinned into every child (never the machine-wide one).
//! Needs `zfs`, the mounted ZFS test dataset and a snapshots daemon serving it;
//! without them each test records a tracked skip.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

#[path = "common/raw_recorder.rs"]
mod raw_recorder;

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::SystemTime;

use ah_fs_snapshots_daemon::client::DaemonClient;
use ah_fs_snapshots_daemon::types::ZfsExactResourcePolicy;

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// Variables of the runner's own environment that would change the answer.
const AMBIENT: &[&str] = &[
    "AH_FS_SNAPSHOTS",
    "AH_WORKING_COPY",
    "AH_CONTINUOUS_SNAPSHOTS",
    "AH_SNAPSHOT_PROVIDER",
    "AH_SNAPSHOT_CLEANUP_TOKEN",
    "AH_BRANCH_ID",
    "AH_BRANCH_PATH",
    "AH_BRANCH_EXEC_PATH",
    "AH_BRANCH_EXEC_INODE",
    "AH_BRANCH_PROVIDER",
    "AH_BRANCH_TASK_ID",
    "AH_RECORDER_IPC_SOCKET",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_API_BASE_URL",
    "AH_LEAK_GC_INTERVAL_SECS",
    "AH_LEAK_GC_RETAINED_MAX_PER_DATASET",
    "AH_LEAK_GC_RETAINED_MIN_AGE_SECS",
    "AH_ZFS_LEASE_TTL_SECS",
    "IN_AGENT_SHELL",
    "TMUX",
    "_AH_TEST_HOME",
];

struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/fs_snapshot_leak_zfs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn note(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn output(&mut self, what: &str, out: &Output) {
        self.note(format!(
            "== {what}: {}\n-- stdout:\n{}\n-- stderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", message.as_ref()));
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({size} bytes)",
            message.as_ref(),
            self.path.display()
        );
    }
}

/// The ZFS test dataset, its mount point and the daemon socket.
struct ZfsTestPool {
    dataset: String,
    mount: PathBuf,
    socket: PathBuf,
}

fn zfs_test_pool() -> Result<ZfsTestPool, String> {
    which::which("zfs").map_err(|_| "zfs is not available".to_string())?;
    let dataset = ah_cli::test_config::zfs::dataset_path();
    let mount = ah_cli::test_config::get_zfs_test_mount_point()
        .map_err(|error| format!("the ZFS test dataset is not mounted: {error}"))?;
    let socket = ah_domain_types::test_harness::isolated_snapshots_socket()?;
    let client = DaemonClient::with_socket_path(&socket);
    client.ping().map_err(|error| {
        format!(
            "no snapshots daemon answers at {}: {error}",
            socket.display()
        )
    })?;
    client.validate_zfs_owned_protocol(&dataset).map_err(|error| {
        format!(
            "the snapshots daemon at {} cannot manage {dataset}: {error}",
            socket.display()
        )
    })?;
    Ok(ZfsTestPool {
        dataset,
        mount,
        socket,
    })
}

/// Skip (tracked) when the pool is unavailable, logging why.
fn require_pool(test: &str, log: &mut Log) -> Option<ZfsTestPool> {
    match zfs_test_pool() {
        Ok(pool) => {
            log.note(format!(
                "dataset={} mount={} socket={}",
                pool.dataset,
                pool.mount.display(),
                pool.socket.display()
            ));
            Some(pool)
        }
        Err(reason) => {
            log.note(format!("SKIPPED: {reason}"));
            ci_skip_tracker::record_skipped_test(test, &reason);
            None
        }
    }
}

fn unique(tag: &str) -> String {
    format!(
        "{tag}-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
    )
}

/// One retained snapshot this test's deployment owns.
#[derive(Debug, Clone)]
struct OwnedSnapshot {
    name: String,
    branch: String,
    lease_id: String,
    lifecycle: String,
}

/// Every snapshot below `dataset` whose `ah:owner` is `deployment`.
fn snapshots_of(dataset: &str, deployment: &str) -> Vec<OwnedSnapshot> {
    let out = Command::new("zfs")
        .args([
            "list",
            "-H",
            "-p",
            "-r",
            "-t",
            "snapshot",
            "-o",
            "name,ah:owner,ah:branch,ah:lease-id,ah:lifecycle",
            dataset,
        ])
        .reliable_output()
        .expect("zfs list");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            (fields.len() == 5 && fields[1] == deployment).then(|| OwnedSnapshot {
                name: fields[0].to_string(),
                branch: fields[2].to_string(),
                lease_id: fields[3].to_string(),
                lifecycle: fields[4].to_string(),
            })
        })
        .collect()
}

/// A temporary home, Agent Harbor home and XDG tree for the `ah` processes of
/// one test, with an empty user configuration file.
fn scratch_dirs() -> tempfile::TempDir {
    let scratch = tempfile::tempdir().expect("scratch");
    for dir in [
        "home",
        "ah-home",
        "xdg-config",
        "xdg-data",
        "xdg-state",
        "xdg-cache",
    ] {
        std::fs::create_dir_all(scratch.path().join(dir)).expect("scratch dir");
    }
    std::fs::write(scratch.path().join("ah-home/config.toml"), "").expect("AH config");
    scratch
}

/// An `ah` command isolated into `scratch` (see [`scratch_dirs`]), pinned to
/// the snapshots daemon at `socket` and tagged with `deployment`.
fn isolated_ah(scratch: &Path, socket: &Path, deployment: &str) -> Command {
    let mut command = Command::new(AH);
    for name in AMBIENT {
        command.env_remove(name);
    }
    command
        .env("HOME", scratch.join("home"))
        .env("AH_HOME", scratch.join("ah-home"))
        .env("AH_CACHE_HOME", scratch.join("ah-home/cache"))
        .env("XDG_CONFIG_HOME", scratch.join("xdg-config"))
        .env("XDG_DATA_HOME", scratch.join("xdg-data"))
        .env("XDG_STATE_HOME", scratch.join("xdg-state"))
        .env("XDG_CACHE_HOME", scratch.join("xdg-cache"))
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket)
        .env("AH_DEPLOYMENT_ID", deployment)
        .env(
            ah_fs_snapshots::leak_gc::OWNER_REGISTRY_DIR_ENV,
            scratch.join("owners"),
        )
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_LOG_LEVEL", "error");
    command
}

/// `git init` and one empty commit in `repo`.
fn init_repo(repo: &Path) {
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=T",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ],
    ] {
        let status = Command::new("git").args(&args).current_dir(repo).status().expect("git");
        assert!(status.success(), "git {args:?} in {}", repo.display());
    }
}

/// A test's scratch state, and the cleanup of its snapshots and directories.
struct Scenario {
    pool: ZfsTestPool,
    deployment: String,
    scratch: tempfile::TempDir,
    workdir: PathBuf,
}

impl Scenario {
    fn new(pool: ZfsTestPool, tag: &str) -> Self {
        let id = unique(tag);
        let workdir = pool.mount.join(format!("fs_snapshot_leak_{id}"));
        std::fs::create_dir_all(workdir.join("repo")).expect("work dir on the test dataset");
        let scratch = scratch_dirs();
        Self {
            pool,
            deployment: format!("ah-snapshot-leak-test-{id}"),
            scratch,
            workdir,
        }
    }

    /// A repository that is a subdirectory of the test dataset — the shape of
    /// a repository in the user's home.
    fn repo(&self) -> PathBuf {
        self.workdir.join("repo")
    }

    /// A repository that is a ZFS dataset of its own, mounted at the
    /// repository root: a dataset the session owns, so an opted-in snapshot of
    /// it is taken (S4), and a case that expects none observes the opt-in
    /// decision rather than the S4 refusal. Destroyed, with its snapshots,
    /// when the returned value is dropped.
    fn owned_repo(&self, tag: &str, log: &mut Log) -> ah_cli::test_config::OwnedZfsTestDataset {
        let owned = ah_cli::test_config::OwnedZfsTestDataset::create(&self.pool.socket, tag)
            .unwrap_or_else(|error| log.fail(format!("create an owned test dataset: {error:#}")));
        log.note(format!(
            "owned dataset {} at {}",
            owned.dataset,
            owned.mountpoint.display()
        ));
        init_repo(&owned.mountpoint);
        owned
    }

    /// Replace the user configuration file (`$AH_HOME/config.toml`,
    /// `specs/Configuration.md`).
    fn configure(&self, toml: &str) {
        std::fs::write(self.scratch.path().join("ah-home/config.toml"), toml)
            .expect("write the user configuration");
    }

    fn snapshots(&self) -> Vec<OwnedSnapshot> {
        snapshots_of(&self.pool.dataset, &self.deployment)
    }

    /// The snapshots of this deployment that are not in `before`.
    fn snapshots_since(&self, before: &[OwnedSnapshot]) -> Vec<OwnedSnapshot> {
        self.snapshots()
            .into_iter()
            .filter(|snapshot| before.iter().all(|old| old.name != snapshot.name))
            .collect()
    }

    /// An `ah` command with the isolated environment.
    fn ah(&self) -> Command {
        isolated_ah(self.scratch.path(), &self.pool.socket, &self.deployment)
    }

    /// `ah agent fs snapshot` with `args`, in `cwd`.
    fn snapshot_command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = self.ah();
        command.args(["agent", "fs", "snapshot"]).args(args).current_dir(cwd);
        command
    }
}

impl Drop for Scenario {
    fn drop(&mut self) {
        // Destroy every snapshot this deployment owns, through the daemon's
        // exact operation (it created them as root).
        let client = DaemonClient::with_socket_path(&self.pool.socket);
        for snapshot in self.snapshots() {
            let _ = client.delete_zfs_exact(
                &snapshot.name,
                ZfsExactResourcePolicy {
                    owner: self.deployment.clone().into_bytes(),
                    branch: snapshot.branch.into_bytes(),
                    lease_id: snapshot.lease_id.into_bytes(),
                    lifecycle: snapshot.lifecycle.into_bytes(),
                },
            );
        }
        let _ = std::fs::remove_dir_all(&self.workdir);
    }
}

/// A stand-in for the `claude` CLI that behaves like Claude Code toward its
/// hooks: in its working directory, it runs the `UserPromptSubmit` hooks of
/// its settings (the `--settings` document or file of a host-home launch, else
/// `~/.claude/settings.json`), then every `PostToolUse` hook once per simulated
/// tool call, then the `Stop` hooks, feeding each its hook payload on stdin.
/// When `STALE_HOOK_AH` is set it also runs a bare `ah agent fs snapshot`,
/// like a hook an older build left in a settings file. It reports the hooks it
/// saw, every hook's exit status and output, and the launch's
/// continuous-snapshot decision to `OBSERVED`.
fn fake_claude(dir: &Path) -> Option<PathBuf> {
    let python = which::which("python3").ok()?;
    let script = dir.join("fake-claude.py");
    std::fs::write(
        &script,
        r#"import json, os, re, subprocess, sys
argv = sys.argv[1:]
if argv[:1] == ["--version"]:
    print("1.2.3 (Claude Code)")
    sys.exit(0)
settings = {}
if "--settings" in argv:
    value = argv[argv.index("--settings") + 1]
    if value.lstrip().startswith("{"):
        settings = json.loads(value)
    else:
        with open(value) as handle:
            settings = json.load(handle)
else:
    path = os.path.join(os.environ.get("HOME", ""), ".claude", "settings.json")
    if os.path.exists(path):
        with open(path) as handle:
            settings = json.load(handle)
hooks = settings.get("hooks", {})
def commands(event, tool=None):
    return [hook["command"] for group in hooks.get(event, [])
            if tool is None or not group.get("matcher") or re.search(group["matcher"], tool)
            for hook in group.get("hooks", [])]
results = []
def run(event, command, payload):
    done = subprocess.run(["/bin/sh", "-c", command], input=json.dumps(payload), text=True,
                          capture_output=True)
    results.append({"event": event, "command": command, "status": done.returncode,
                    "stdout": done.stdout})
for command in commands("UserPromptSubmit"):
    run("UserPromptSubmit", command, {"hook_event_name": "UserPromptSubmit",
                                      "prompt": "edit some files"})
post_tool_use = commands("PostToolUse", "Bash")
for call in range(3):
    with open("edited-by-the-stand-in.txt", "a") as handle:
        handle.write("edit %d\n" % call)
    for command in post_tool_use:
        run("PostToolUse", command, {"hook_event_name": "PostToolUse", "tool_name": "Bash",
                                     "tool_input": {"command": "echo edit-%d" % call}})
for command in commands("Stop"):
    run("Stop", command, {"hook_event_name": "Stop"})
stale = os.environ.get("STALE_HOOK_AH")
if stale:
    done = subprocess.run([stale, "agent", "fs", "snapshot"], input="{}", text=True,
                          capture_output=True)
    results.append({"event": "stale hook", "command": "stale hook",
                    "status": done.returncode, "stdout": done.stdout,
                    "stderr": done.stderr})
with open(os.environ["OBSERVED"], "w") as handle:
    json.dump({"post_tool_use": post_tool_use,
               "stop": commands("Stop"),
               "user_prompt_submit": commands("UserPromptSubmit"),
               "continuous": os.environ.get("AH_CONTINUOUS_SNAPSHOTS"),
               "cwd": os.getcwd(), "results": results}, handle)
"#,
    )
    .ok()?;
    // A shell front end: the capture wrapper of a recorded launch preloads the
    // command-trace shim, which the stand-in drops before its interpreter
    // starts; the hooks it runs are ordinary children.
    let program = dir.join("fake-claude");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nunset LD_PRELOAD DYLD_INSERT_LIBRARIES\nexec {} {} \"$@\"\n",
            shell_words::quote(&python.to_string_lossy()),
            shell_words::quote(&script.to_string_lossy()),
        ),
    )
    .ok()?;
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).ok()?;
    Some(program)
}

/// The workspace's `llm-api-proxy` next to `ah`, and the command-trace shim
/// beside it, which a recorded launch needs. A missing one is a broken build
/// (the helper pre-build of `just test-rust-package ah-cli` provides both),
/// not a reason to skip.
fn llm_api_proxy_and_shim(log: &mut Log) -> (PathBuf, PathBuf) {
    let proxy = Path::new(AH).with_file_name("llm-api-proxy");
    if !proxy.is_file() {
        log.fail(format!(
            "no llm-api-proxy next to {AH}: run the test through `just test-rust-package \
             ah-cli`, whose helper pre-build provides it"
        ));
    }
    let dir = proxy.parent().expect("the proxy's directory").to_path_buf();
    let shim = [dir.clone(), dir.join("deps")]
        .iter()
        .find_map(|candidate| ah_command_trace_proto::shim_artifact::find_in_dir(candidate));
    let Some(shim) = shim else {
        log.fail(format!(
            "no command-trace shim in {}: run the test through `just test-rust-package \
             ah-cli`, whose helper pre-build provides it",
            dir.display()
        ));
    };
    (proxy, shim)
}

/// One `ah claude` host-home launch through the stand-in agent.
struct ClaudeLaunch<'a> {
    /// The repository the agent works in (in place).
    repo: &'a Path,
    /// `--fs-snapshots …` and any other launch flags.
    fs_snapshots_args: &'a [&'a str],
    /// Record the session as `ai --ah-lite` does (no `--no-record`, the agent
    /// arguments after `--`), instead of the unrecorded, non-interactive form.
    recorded: bool,
    /// Also run a stale bare `ah agent fs snapshot` (see [`fake_claude`]).
    stale_hook: bool,
}

/// Run `ah claude` in place, unsandboxed, on the host HOME, with the
/// stand-in agent, in a repository below the test dataset, plus
/// `fs_snapshots_args`. Returns what the agent observed.
fn launch_claude(
    scenario: &Scenario,
    fs_snapshots_args: &[&str],
    log: &mut Log,
) -> serde_json::Value {
    let repo = scenario.repo();
    init_repo(&repo);
    launch_claude_with(
        scenario,
        &ClaudeLaunch {
            repo: &repo,
            fs_snapshots_args,
            recorded: false,
            stale_hook: true,
        },
        log,
    )
}

/// [`launch_claude`] with every choice explicit; the repository must exist.
fn launch_claude_with(
    scenario: &Scenario,
    launch: &ClaudeLaunch<'_>,
    log: &mut Log,
) -> serde_json::Value {
    let agent_dir = scenario.scratch.path().join(format!("claude-{}", unique("agent")));
    std::fs::create_dir_all(&agent_dir).expect("stand-in directory");
    let Some(agent) = fake_claude(&agent_dir) else {
        log.fail("python3 is needed for the stand-in claude");
    };
    let observed = agent_dir.join("observed.json");
    let mut command = scenario.ah();
    command.arg("claude");
    if !launch.recorded {
        command.args(["--no-record", "--non-interactive"]);
    }
    command
        .args(["--no-sandbox", "--working-copy", "in-place"])
        .args(launch.fs_snapshots_args)
        .args(["--home-isolation", "host", "--cwd"])
        .arg(launch.repo);
    if launch.recorded {
        let (proxy, shim) = llm_api_proxy_and_shim(log);
        command
            .args([
                "--",
                "--dangerously-skip-permissions",
                "-p",
                "edit some files",
            ])
            .env("AH_LLM_API_PROXY_BIN", proxy)
            .env("AH_CMDTRACE_SHIM_PATH", shim)
            .env("AH_SOCKET_DIR", scenario.scratch.path().join("sockets"))
            .stdin(std::process::Stdio::null());
    } else {
        command.arg("edit some files");
    }
    command
        .current_dir(launch.repo)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .env("OBSERVED", &observed);
    if launch.stale_hook {
        command.env("STALE_HOOK_AH", AH);
    }
    let what = format!(
        "ah claude {:?} (recorded: {})",
        launch.fs_snapshots_args, launch.recorded
    );
    let out = command.reliable_output().expect("run ah claude");
    log.output(&what, &out);
    let text = std::fs::read_to_string(&observed).unwrap_or_default();
    log.note(format!("observed: {text}"));
    if !out.status.success() || text.is_empty() {
        log.fail(format!(
            "{what}: the launch failed or the stand-in agent never ran"
        ));
    }
    let observed: serde_json::Value = serde_json::from_str(&text)
        .unwrap_or_else(|error| log.fail(format!("observed JSON: {error}")));
    let repo = launch.repo.canonicalize().expect("canonicalize the repository");
    let cwd = observed["cwd"].as_str().map(|cwd| Path::new(cwd).canonicalize().ok());
    if cwd != Some(Some(repo.clone())) {
        log.fail(format!(
            "{what}: the agent ran in {} instead of {}",
            observed["cwd"],
            repo.display()
        ));
    }
    observed
}

/// The hook runs the stand-in recorded for `event`.
fn hook_runs<'a>(observed: &'a serde_json::Value, event: &str) -> Vec<&'a serde_json::Value> {
    observed["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|result| result["event"] == event)
        .collect()
}

/// The turn-boundary (activity) hooks were handed over and every one of them
/// ran and exited 0: an opted-out launch keeps them, and they must not fail.
fn assert_activity_hooks_succeed(observed: &serde_json::Value, log: &mut Log) {
    for (event, activity) in [
        ("UserPromptSubmit", "--activity resumed"),
        ("Stop", "--activity awaiting-input"),
    ] {
        let runs = hook_runs(observed, event);
        let handed_over = runs.iter().any(|run| {
            run["command"].as_str().is_some_and(|command| {
                command.contains(" agent fs snapshot") && command.contains(activity)
            })
        });
        if !handed_over || runs.iter().any(|run| run["status"] != 0) {
            log.fail(format!(
                "the {event} activity hook ({activity}) must be handed over and exit 0: {runs:?}"
            ));
        }
    }
}

/// Assert the launch left no snapshot beyond `before` and installed no
/// per-tool-call snapshot hook, while keeping the recorder's turn-boundary
/// hooks. A stale snapshot hook, if one ran, exited 0.
fn assert_no_continuous_snapshots(
    scenario: &Scenario,
    observed: &serde_json::Value,
    before: &[OwnedSnapshot],
    log: &mut Log,
) {
    let snapshots = scenario.snapshots_since(before);
    log.note(format!("snapshots of this deployment: {snapshots:?}"));
    if !snapshots.is_empty() {
        log.fail(format!(
            "the launch snapshotted {} {} time(s) (the leak): {:?}",
            scenario.pool.dataset,
            snapshots.len(),
            snapshots.iter().map(|s| &s.name).collect::<Vec<_>>()
        ));
    }
    let hooks = observed["post_tool_use"].as_array().cloned().unwrap_or_default();
    if !hooks.is_empty() {
        log.fail(format!(
            "a PostToolUse snapshot hook was installed: {hooks:?}"
        ));
    }
    if observed["continuous"] != "off" {
        log.fail(format!(
            "the agent was not told continuous snapshots are off: {}",
            observed["continuous"]
        ));
    }
    if observed["stop"].as_array().is_none_or(|stop| stop.is_empty()) {
        log.fail("the turn-boundary (activity) hooks must stay installed");
    }
    if let Some(stale) =
        hook_runs(observed, "stale hook").into_iter().find(|stale| stale["status"] != 0)
    {
        log.fail(format!(
            "a stale snapshot hook must be a clean no-op: {stale}"
        ));
    }
}

/// Assert the launch opted in: one `PostToolUse` snapshot hook, naming
/// `provider`, and `AH_CONTINUOUS_SNAPSHOTS=on`.
fn assert_opted_in(observed: &serde_json::Value, provider: &str, log: &mut Log) {
    let hooks = observed["post_tool_use"].as_array().cloned().unwrap_or_default();
    let names_provider = hooks.len() == 1
        && hooks[0].as_str().is_some_and(|hook| {
            hook.contains(&format!("agent fs snapshot --fs-snapshots {provider}"))
        });
    if !names_provider || observed["continuous"] != "on" {
        log.fail(format!(
            "an opted-in launch must install one PostToolUse snapshot hook naming {provider} and \
             say continuous snapshots are on: hooks {hooks:?}, AH_CONTINUOUS_SNAPSHOTS={}",
            observed["continuous"]
        ));
    }
}

/// Assert an opted-in launch took exactly one retained snapshot per
/// file-changing tool call (the stand-in makes three), each from its
/// `PostToolUse` hook, which names `provider`.
fn assert_one_snapshot_per_tool_call(
    scenario: &Scenario,
    observed: &serde_json::Value,
    before: &[OwnedSnapshot],
    provider: &str,
    log: &mut Log,
) {
    assert_opted_in(observed, provider, log);
    let taken: usize = hook_runs(observed, "PostToolUse")
        .iter()
        .map(|run| {
            run["stdout"]
                .as_str()
                .unwrap_or_default()
                .lines()
                .filter(|line| line.starts_with("snapshot:"))
                .count()
        })
        .sum();
    let snapshots = scenario.snapshots_since(before);
    log.note(format!(
        "hook snapshot lines: {taken}; new snapshots: {snapshots:?}"
    ));
    if taken != 3
        || snapshots.len() != 3
        || snapshots.iter().any(|snapshot| snapshot.lifecycle != "retained-snapshot")
    {
        log.fail(format!(
            "three tool calls must take exactly three retained snapshots: the hooks printed \
             {taken}, the dataset has {snapshots:?}"
        ));
    }
    assert_activity_hooks_succeed(observed, log);
}

/// S1: the `ai --ah-lite` launch never snapshots anything, from any hook.
#[test]
fn ah_lite_launch_takes_no_snapshot_from_any_hook() {
    const TEST: &str = "ah_lite_launch_takes_no_snapshot_from_any_hook";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "s1");
    let observed = launch_claude(&scenario, &["--fs-snapshots", "disable"], &mut log);
    assert_no_continuous_snapshots(&scenario, &observed, &[], &mut log);
}

/// S2: continuous snapshots are off by default — no flag, no configuration.
#[test]
fn a_launch_without_fs_snapshots_takes_no_continuous_snapshots() {
    const TEST: &str = "a_launch_without_fs_snapshots_takes_no_continuous_snapshots";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "s2");
    let observed = launch_claude(&scenario, &[], &mut log);
    assert_no_continuous_snapshots(&scenario, &observed, &[], &mut log);
}

/// Not vacuous: `ah agent fs snapshot` with `args`, run by itself in `repo`
/// (a dataset the session owns), takes exactly one retained snapshot. A case
/// that then observes none observes a launch that took none, not a
/// repository that cannot be snapshotted. Returns the snapshots so far.
fn require_one_snapshot(
    scenario: &Scenario,
    repo: &Path,
    args: &[&str],
    log: &mut Log,
) -> Vec<OwnedSnapshot> {
    let before = scenario.snapshots();
    let out = scenario
        .snapshot_command(repo, args)
        .reliable_output()
        .expect("ah agent fs snapshot");
    log.output(
        &format!("precondition: ah agent fs snapshot {args:?}"),
        &out,
    );
    let taken = scenario.snapshots_since(&before);
    if !out.status.success() || taken.len() != 1 || taken[0].lifecycle != "retained-snapshot" {
        log.fail(format!(
            "the precondition failed: `ah agent fs snapshot {args:?}` in {} must take one \
             retained snapshot, found {taken:?}; otherwise this test cannot tell a launch that \
             takes none from one that cannot",
            repo.display()
        ));
    }
    scenario.snapshots()
}

/// O1: `--fs-snapshots disable` wins over a configured provider. In a dataset
/// the session owns — where the configured provider does snapshot — the
/// `ai --ah-lite` launch installs no snapshot hook, tells the agent `off`, and
/// a stale hook takes nothing and exits 0.
#[test]
fn fs_snapshots_disable_overrides_a_configured_provider() {
    const TEST: &str = "fs_snapshots_disable_overrides_a_configured_provider";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "o1");
    let owned = scenario.owned_repo("o1", &mut log);
    scenario.configure("fs-snapshots = \"zfs\"\n");
    let before = require_one_snapshot(&scenario, &owned.mountpoint, &[], &mut log);
    let observed = launch_claude_with(
        &scenario,
        &ClaudeLaunch {
            repo: &owned.mountpoint,
            fs_snapshots_args: &["--fs-snapshots", "disable"],
            recorded: false,
            stale_hook: true,
        },
        &mut log,
    );
    assert_no_continuous_snapshots(&scenario, &observed, &before, &mut log);
    assert_activity_hooks_succeed(&observed, &mut log);
}

/// O2: `fs-snapshots = "disable"` in the configuration file, and no flag,
/// takes nothing either — not from a hook, not from a stale hook.
#[test]
fn fs_snapshots_disabled_in_the_configuration_takes_no_snapshot() {
    const TEST: &str = "fs_snapshots_disabled_in_the_configuration_takes_no_snapshot";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "o2");
    let owned = scenario.owned_repo("o2", &mut log);
    scenario.configure("fs-snapshots = \"disable\"\n");
    let before = require_one_snapshot(
        &scenario,
        &owned.mountpoint,
        &["--fs-snapshots", "zfs"],
        &mut log,
    );
    let observed = launch_claude_with(
        &scenario,
        &ClaudeLaunch {
            repo: &owned.mountpoint,
            fs_snapshots_args: &[],
            recorded: false,
            stale_hook: true,
        },
        &mut log,
    );
    assert_no_continuous_snapshots(&scenario, &observed, &before, &mut log);
    assert_activity_hooks_succeed(&observed, &mut log);
}

/// O3 (control): an explicit provider, or a configured one with the flag
/// absent, opts a launch in — one retained snapshot per file-changing tool
/// call, through a `PostToolUse` hook that names the provider. The opted-out
/// cases above run the same harness, so they observe the decision, not a
/// harness that cannot snapshot.
#[test]
fn an_explicit_or_configured_provider_takes_one_snapshot_per_tool_call() {
    const TEST: &str = "an_explicit_or_configured_provider_takes_one_snapshot_per_tool_call";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "o3");
    let owned = scenario.owned_repo("o3", &mut log);
    for (configured, flag) in [
        ("", &["--fs-snapshots", "zfs"][..]),
        ("fs-snapshots = \"zfs\"\n", &[][..]),
    ] {
        scenario.configure(configured);
        let before = scenario.snapshots();
        let observed = launch_claude_with(
            &scenario,
            &ClaudeLaunch {
                repo: &owned.mountpoint,
                fs_snapshots_args: flag,
                recorded: false,
                stale_hook: false,
            },
            &mut log,
        );
        assert_one_snapshot_per_tool_call(&scenario, &observed, &before, "zfs", &mut log);
    }
}

/// O4: the launch exactly as `ai --ah-lite` makes it — recorded, the agent's
/// arguments after `--` — in a dataset the session owns, with a provider
/// configured, takes no snapshot; its activity hooks reach the session's
/// recorder and exit 0. The control, the same recorded launch with
/// `--fs-snapshots zfs`, installs the snapshot hook naming `zfs` and says
/// `on`, so recording does not lose the flag.
///
/// The control runs in a subdirectory of the test dataset, where S4 refuses
/// the snapshots themselves. After a recorded session had snapshotted an owned
/// dataset, ZFS kept reporting that dataset busy for minutes (consistent with
/// the session reading its snapshots, which automounts them under
/// `.zfs/snapshot` until `zfs_expire_snapshot`, 300 s by default, expires
/// them), so the dataset outlived the test's cleanup. The
/// snapshot count of an opted-in launch is covered unrecorded (O3).
#[test]
fn the_recorded_ah_lite_launch_takes_no_snapshot_and_keeps_its_activity_hooks() {
    const TEST: &str = "the_recorded_ah_lite_launch_takes_no_snapshot_and_keeps_its_activity_hooks";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "o4");
    let owned = scenario.owned_repo("o4", &mut log);
    scenario.configure("fs-snapshots = \"zfs\"\n");

    let subdirectory = scenario.repo();
    init_repo(&subdirectory);
    let observed = launch_claude_with(
        &scenario,
        &ClaudeLaunch {
            repo: &subdirectory,
            fs_snapshots_args: &["--fs-snapshots", "zfs"],
            recorded: true,
            stale_hook: false,
        },
        &mut log,
    );
    assert_opted_in(&observed, "zfs", &mut log);
    assert_activity_hooks_succeed(&observed, &mut log);

    let before = scenario.snapshots();
    let observed = launch_claude_with(
        &scenario,
        &ClaudeLaunch {
            repo: &owned.mountpoint,
            fs_snapshots_args: &["--fs-snapshots", "disable"],
            recorded: true,
            stale_hook: true,
        },
        &mut log,
    );
    assert_no_continuous_snapshots(&scenario, &observed, &before, &mut log);
    assert_activity_hooks_succeed(&observed, &mut log);
}

/// O5: `ah agent fs snapshot` — what every snapshot hook runs — is a clean
/// no-op (exit 0, nothing taken, the reason on stderr) under
/// `--fs-snapshots disable` and under a launch's `AH_CONTINUOUS_SNAPSHOTS=off`,
/// although the configuration names a provider that the bare command does
/// snapshot with.
#[test]
fn the_snapshot_command_is_a_clean_no_op_when_disabled() {
    const TEST: &str = "the_snapshot_command_is_a_clean_no_op_when_disabled";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "o5");
    let owned = scenario.owned_repo("o5", &mut log);
    scenario.configure("fs-snapshots = \"zfs\"\n");
    let before = require_one_snapshot(&scenario, &owned.mountpoint, &[], &mut log);
    for (case, args, continuous) in [
        (
            "--fs-snapshots disable",
            &["--fs-snapshots", "disable"][..],
            None,
        ),
        ("AH_CONTINUOUS_SNAPSHOTS=off", &[][..], Some("off")),
    ] {
        let mut command = scenario.snapshot_command(&owned.mountpoint, args);
        if let Some(continuous) = continuous {
            command.env("AH_CONTINUOUS_SNAPSHOTS", continuous);
        }
        let out = command.reliable_output().expect("ah agent fs snapshot");
        log.output(case, &out);
        let taken = scenario.snapshots_since(&before);
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if !out.status.success()
            || !taken.is_empty()
            || stdout.lines().any(|line| line.starts_with("snapshot:"))
            || !stderr.contains("no snapshot taken")
        {
            log.fail(format!(
                "`ah agent fs snapshot` with {case} must exit 0, take nothing and say why: \
                 exited {}, took {taken:?}",
                out.status
            ));
        }
    }
}

/// A stand-in for the `opencode` CLI: answers the version probe, then records
/// its working directory and whether the snapshot plugin
/// (`.opencode/plugin/ah-snapshot.ts`, which OpenCode loads from its project)
/// was there when it started.
fn fake_opencode(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let program = dir.join("opencode");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo 'opencode 1.19.0'; exit 0 ;; esac\n\
             out={out}\n\
             pwd -P > \"$out/cwd\"\n\
             if [ -e .opencode/plugin/ah-snapshot.ts ]; then echo present; else echo absent; fi \
             > \"$out/plugin\"\n",
            out = shell_words::quote(&dir.to_string_lossy()),
        ),
    )
    .expect("write the stand-in");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    program
}

/// P: OpenCode's snapshot hook is a plugin file in the project it runs in —
/// for an in-place launch, the operator's own checkout, where it would outlive
/// the session and fire in every later OpenCode session there. A launch that
/// did not opt in (`--fs-snapshots disable`, or no flag) writes none; the
/// control, an explicit provider, does. Nothing here is snapshotted (the
/// stand-in never runs the plugin), so the checkout is an ordinary temporary
/// directory and no ZFS is needed; `ah` is still pinned away from the
/// machine-wide snapshots daemon.
#[test]
fn an_opencode_launch_that_did_not_opt_in_writes_no_snapshot_plugin() {
    const TEST: &str = "an_opencode_launch_that_did_not_opt_in_writes_no_snapshot_plugin";
    let mut log = Log::new(TEST);
    let scratch = scratch_dirs();
    let socket = ah_domain_types::test_harness::isolated_snapshots_socket()
        .unwrap_or_else(|_| scratch.path().join("no-daemon.sock"));
    let checkout = tempfile::tempdir().expect("checkout");
    init_repo(checkout.path());
    let plugin_dir = checkout.path().join(".opencode");
    for (n, (flag, expect_plugin)) in [
        (&["--fs-snapshots", "git"][..], true),
        (&["--fs-snapshots", "disable"][..], false),
        (&[][..], false),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = std::fs::remove_dir_all(&plugin_dir);
        let agent_dir = scratch.path().join(format!("opencode-{n}"));
        std::fs::create_dir_all(&agent_dir).expect("stand-in directory");
        let opencode = fake_opencode(&agent_dir);
        let mut command = isolated_ah(scratch.path(), &socket, &unique("ah-opencode-test"));
        command
            .args([
                "opencode",
                "--no-record",
                "--non-interactive",
                "--no-sandbox",
            ])
            .args(["--working-copy", "in-place"])
            .args(flag)
            .args(["--home-isolation", "host", "--cwd"])
            .arg(checkout.path())
            .arg("edit some files")
            .current_dir(checkout.path())
            .env("AH_OPENCODE_BINARY", &opencode);
        let out = command.reliable_output().expect("run ah opencode");
        log.output(&format!("ah opencode {flag:?}"), &out);
        let cwd = std::fs::read_to_string(agent_dir.join("cwd")).unwrap_or_default();
        let seen = std::fs::read_to_string(agent_dir.join("plugin")).unwrap_or_default();
        log.note(format!("stand-in: cwd {cwd:?}, plugin {seen:?}"));
        let checkout_path = checkout.path().canonicalize().expect("canonicalize the checkout");
        if !out.status.success() || Path::new(cwd.trim()) != checkout_path {
            log.fail(format!(
                "ah opencode {flag:?} failed or did not run the agent in the checkout"
            ));
        }
        let left_behind = plugin_dir.join("plugin/ah-snapshot.ts").exists();
        if (seen.trim() == "present") != expect_plugin || left_behind != expect_plugin {
            log.fail(format!(
                "ah opencode {flag:?}: the snapshot plugin must be written only when the launch \
                 opts in (expected {expect_plugin}; seen by the agent: {seen:?}, left in the \
                 checkout: {left_behind})"
            ));
        }
        if !expect_plugin && plugin_dir.exists() {
            log.fail(format!(
                "ah opencode {flag:?} left {} in the checkout",
                plugin_dir.display()
            ));
        }
    }
}

/// S4 (bound): an opted-in retained snapshot is taken of a dataset whose
/// mount point is the working directory, and refused — naming the dataset —
/// for a working directory that is only a subdirectory of it.
#[test]
fn a_retained_snapshot_of_a_subdirectory_of_a_dataset_is_refused() {
    const TEST: &str = "a_retained_snapshot_of_a_subdirectory_of_a_dataset_is_refused";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "bound");

    let out = scenario
        .snapshot_command(&scenario.repo(), &["--fs-snapshots", "zfs"])
        .reliable_output()
        .expect("snapshot in a subdirectory");
    log.output("snapshot of a subdirectory", &out);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let taken = scenario.snapshots();
    if !taken.is_empty() {
        log.fail(format!(
            "a subdirectory of {} was snapshotted as the whole dataset: {taken:?}",
            scenario.pool.dataset
        ));
    }
    if out.status.success()
        || !stderr.contains(&format!(
            "refusing to take a retained ZFS snapshot of dataset '{}'",
            scenario.pool.dataset
        ))
    {
        log.fail("the refusal must fail the command and name the dataset");
    }

    // Control: the dataset's own mount point is the session's to snapshot.
    let out = scenario
        .snapshot_command(&scenario.pool.mount, &["--fs-snapshots", "zfs"])
        .reliable_output()
        .expect("snapshot at the dataset root");
    log.output("snapshot at the dataset root", &out);
    if !out.status.success() || scenario.snapshots().len() != 1 {
        log.fail("the control snapshot of the dataset's own mount point was not taken");
    }
}

/// V: ZFS is usable here, so the hook of a sandboxed session gets as far as the
/// snapshot's ledger entry, which it has no route to. It takes nothing, and the
/// recorder hears why, whatever the hook exits with. The control is the same
/// command outside a sandbox: one snapshot, reported as taken.
#[test]
fn a_sandboxed_hook_without_a_route_reports_the_snapshot_it_could_not_take() {
    const TEST: &str = "a_sandboxed_hook_without_a_route_reports_the_snapshot_it_could_not_take";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "visible");
    let owned = scenario.owned_repo("visible", &mut log);
    // Short, so that the socket fits `SUN_LEN`.
    let sockets = tempfile::Builder::new()
        .prefix("ah-snapfail-")
        .tempdir_in("/tmp")
        .expect("socket directory");
    let run = |name: &str, sandboxed: bool, log: &mut Log| {
        let recorder = raw_recorder::RawRecorder::start(
            sockets.path().join(name),
            raw_recorder::Answer::Success,
        );
        let mut command = scenario.snapshot_command(&owned.mountpoint, &["--fs-snapshots", "zfs"]);
        command
            .arg("--recorder-socket")
            .arg(recorder.socket())
            .env_remove("container")
            .env_remove("AH_SESSION_TOKEN")
            .env_remove("AH_DAEMON_SESSION_URL")
            .env_remove(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV);
        if sandboxed {
            command.env(ah_local_db::daemon_db_key::AGENT_SANDBOX_ENV, "1");
        }
        let out = command.reliable_output().expect("ah agent fs snapshot");
        log.output(name, &out);
        log.note(format!("requests: {:?}", recorder.requests()));
        (out, recorder)
    };

    let before = scenario.snapshots();
    let (out, recorder) = run("sandboxed", true, &mut log);
    let taken = scenario.snapshots_since(&before);
    if !taken.is_empty() {
        log.fail(format!(
            "without a route the hook must take nothing: {}, {taken:?}",
            out.status
        ));
    }
    let failures = recorder.failures();
    if failures.len() != 1 || failures[0].is_empty() {
        log.fail(format!(
            "the recorder must hear once that no snapshot was taken: {failures:?}"
        ));
    }

    let (out, recorder) = run("unsandboxed", false, &mut log);
    let taken = scenario.snapshots_since(&before);
    let selectors: Vec<u8> = recorder.requests().iter().map(|(selector, _)| *selector).collect();
    if !out.status.success() || taken.len() != 1 || selectors != [raw_recorder::SNAPSHOT_TAKEN] {
        log.fail(format!(
            "the control must take one snapshot and report only that: {}, {taken:?}, \
             {selectors:?}",
            out.status
        ));
    }
}

/// S4 (collection): retained snapshots past the bounds, whose owners — the
/// short-lived hook processes that took them — are dead, are collected by the
/// next process that takes a retained snapshot. No `ah` daemon runs.
#[test]
fn retained_snapshots_past_the_bounds_are_collected_without_an_ah_daemon() {
    const TEST: &str = "retained_snapshots_past_the_bounds_are_collected_without_an_ah_daemon";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    let scenario = Scenario::new(pool, "gc");
    let root = scenario.pool.mount.clone();

    // Four snapshots by four processes that exit: four dead owners, with
    // already-expired leases. The GC is off while they are taken.
    for n in 0..4 {
        let out = scenario
            .snapshot_command(
                &root,
                &["--fs-snapshots", "zfs", "--label", &format!("old-{n}")],
            )
            .env("AH_ZFS_LEASE_TTL_SECS", "1")
            .reliable_output()
            .expect("seed snapshot");
        log.output(&format!("seed snapshot {n}"), &out);
        if !out.status.success() {
            log.fail("could not seed a retained snapshot");
        }
    }
    let seeded = scenario.snapshots();
    if seeded.len() != 4 {
        log.fail(format!("expected 4 seeded snapshots, found {seeded:?}"));
    }

    // ZFS creation times have one-second resolution: make the caller's own
    // snapshot strictly the newest.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    // One more allocation with the GC enabled and a count bound of one:
    // everything beyond the newest (this caller's own, whose owner is alive)
    // is past the bound.
    let out = scenario
        .snapshot_command(&root, &["--fs-snapshots", "zfs", "--label", "trigger"])
        .env("AH_LEAK_GC_ENABLED", "1")
        .env("AH_LEAK_GC_RETAINED_MAX_PER_DATASET", "1")
        .env("AH_LEAK_GC_RETAINED_MIN_AGE_SECS", "0")
        .env("AH_LOG_LEVEL", "warn")
        .reliable_output()
        .expect("triggering snapshot");
    log.output("triggering snapshot", &out);
    if !out.status.success() {
        log.fail("the triggering snapshot failed");
    }
    let remaining = scenario.snapshots();
    log.note(format!("remaining: {remaining:?}"));
    if remaining.len() != 1 {
        log.fail(format!(
            "the opportunistic leak GC pass must leave only the newest retained snapshot; {} \
             remain (unfixed code only ever grows the count)",
            remaining.len()
        ));
    }
    if seeded.iter().any(|old| remaining.iter().any(|r| r.name == old.name)) {
        log.fail("an old snapshot survived instead of the caller's own");
    }
}

/// The unprivileged operator of the fleet host, first on `PATH`: `sudo` always
/// fails, and `zfs destroy`/`unmount` are denied as for a dataset with no ZFS
/// delegation (the host's home dataset; the test dataset itself is delegated,
/// so the denial is simulated). Every other `zfs` subcommand is the real one.
fn unprivileged_operator(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let bin = dir.join("unprivileged-bin");
    std::fs::create_dir_all(&bin).expect("shim dir");
    let real_zfs = which::which("zfs").expect("zfs");
    for (name, body) in [
        (
            "sudo",
            "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n".to_string(),
        ),
        (
            "zfs",
            format!(
                "#!/bin/sh\ncase \"$1\" in destroy|unmount) echo \"cannot destroy: permission \
                 denied\" >&2; exit 1;; esac\nexec {} \"$@\"\n",
                real_zfs.display()
            ),
        ),
    ] {
        let path = bin.join(name);
        std::fs::write(&path, body).expect("shim");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    bin
}

fn path_with(first: &Path) -> std::ffi::OsString {
    let mut paths = vec![first.to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    std::env::join_paths(paths).expect("PATH")
}

/// E: as an unprivileged user without sudo, `ah gc zfs-snapshots --apply`
/// destroys the retained snapshots the (root) snapshots daemon created,
/// through that daemon, and exits 0; a run in which destroys fail exits
/// non-zero and says so.
#[test]
fn gc_zfs_snapshots_destroys_daemon_created_snapshots_without_root() {
    const TEST: &str = "gc_zfs_snapshots_destroys_daemon_created_snapshots_without_root";
    let mut log = Log::new(TEST);
    let Some(pool) = require_pool(TEST, &mut log) else {
        return;
    };
    // SAFETY: a read-only libc query.
    if unsafe { libc::geteuid() } == 0 {
        log.note("SKIPPED: runs as root; the scenario is the unprivileged operator");
        ci_skip_tracker::record_skipped_test(TEST, "runs as root");
        return;
    }
    let scenario = Scenario::new(pool, "gc-cli");
    let root = scenario.pool.mount.clone();
    let no_sudo = unprivileged_operator(scenario.scratch.path());

    let seed = |n: usize, log: &mut Log| {
        let out = scenario
            .snapshot_command(
                &root,
                &["--fs-snapshots", "zfs", "--label", &format!("gc-{n}")],
            )
            .env("AH_ZFS_LEASE_TTL_SECS", "1")
            .reliable_output()
            .expect("seed snapshot");
        log.output(&format!("seed {n}"), &out);
        if !out.status.success() {
            log.fail("could not seed a retained snapshot");
        }
    };
    let gc = |socket: Option<&Path>, log: &mut Log, what: &str| {
        // Let the one-second leases expire first.
        std::thread::sleep(std::time::Duration::from_secs(2));
        let mut command = scenario.ah();
        command
            .args([
                "gc",
                "zfs-snapshots",
                "--include-session-snapshots",
                "--min-age-hours",
                "0",
                "--apply",
                "--dataset-prefix",
            ])
            .arg(&scenario.pool.dataset)
            .env("PATH", path_with(&no_sudo));
        if let Some(socket) = socket {
            command.env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket);
        }
        let out = command.reliable_output().expect("ah gc zfs-snapshots");
        log.output(what, &out);
        out
    };

    // Injected failure first: no daemon answers (a socket path with nothing
    // behind it), so destruction falls back to `zfs destroy` / `sudo -n zfs`,
    // which an unprivileged user cannot do to root-created snapshots.
    seed(0, &mut log);
    let dead_socket = scenario.scratch.path().join("no-daemon.sock");
    let out = gc(
        Some(&dead_socket),
        &mut log,
        "gc without a reachable daemon",
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.success() {
        log.fail("a gc run whose destroys failed exited 0");
    }
    if !stdout.contains("FAILED:") || !stdout.contains("0 destroyed, 1 failed") {
        log.fail("the failed run's output must say plainly that it failed, with counts");
    }

    // Through the daemon: everything selected is destroyed.
    seed(1, &mut log);
    let before = scenario.snapshots();
    if before.len() != 2 {
        log.fail(format!("expected 2 seeded snapshots, found {before:?}"));
    }
    let out = gc(None, &mut log, "gc through the snapshots daemon");
    if !out.status.success() {
        log.fail("gc through the snapshots daemon failed");
    }
    let after = scenario.snapshots();
    if !after.is_empty() {
        log.fail(format!(
            "gc --apply left daemon-created snapshots: {after:?}"
        ));
    }
}
