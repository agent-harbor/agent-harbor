// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LU-M6, slice 3c: an eager agent upgrade end to end against the real
//! daemon (`specs/Live-Upgrades.md` § Policy, § Stop and resume, § Failure and
//! rollback; `milestones/Live-Upgrades.milestones.org` LU-M6).
//!
//! `runner_upgrade_resume_lu_m6.rs` drives the runners with a stand-in daemon
//! that sends `PrepareUpgrade` by hand. Here nothing is sent by hand: the real
//! `ah` daemon is started by a real `ah claude --detach`, the session runs
//! under the real runner and recorder (the real session watcher pins the native
//! session in the ledger, the real hook command reports the turn ends), a newer
//! agent is installed, and the daemon's own eager trigger
//! (`crates/ah-cli/src/upgrade_eager.rs`) asks the runner. The tests then read
//! the result where a consumer reads it.
//!
//! * `eager_upgrade_resumes_conversation_claude`: the conversation resumes in
//!   the new runner (same session id, the native session continued, not
//!   forked, runner generation +1, the new agent version); the daemon advanced
//!   the session epoch once and recorded `session.execution_profile_changed`
//!   under it; `ah upgrade status` shows no pending change afterwards; the
//!   daemon's recording of the session continues across the generations with
//!   no gap or duplicate and no terminal status; the viewer attached to the
//!   session rides through (placeholder, repaint, keystrokes reach the new
//!   agent) and the daemon's control link reaches the new runner
//!   (`ah session prompt`); the "request" the agent sends for the first turn
//!   after the upgrade carries the earlier turns.
//! * `eager_upgrade_rolls_back_when_the_new_agent_cannot_resume`: the same
//!   session and daemon with a newer agent that migrates the native session
//!   file and exits: the session stays on the agent it had, running, with the
//!   native session file restored, under a runner of generation +2; the daemon
//!   advanced the epoch twice and recorded the rollback form of the profile
//!   change; `ah upgrade status` shows the failed upgrade (and the change still
//!   pending, as a rolled-back session is not asked again); the session is
//!   still running for the daemon (a prompt through it reaches the restored
//!   agent). No viewer is attached in this variant: a viewer that reaches the
//!   failed new runner ends with the session, which is an open defect
//!   (`issues/2026-11-12-a-viewer-attached-when-the-new-runner-fails-and-stands-down-ends-with-the-session.org`)
//!   that this suite does not paper over.
//!
//! Stand-ins, and why each is allowed here:
//!
//! * The **agent** is a bash script (`agent_script`) behind the production
//!   `AH_CLAUDE_BINARY` seam, because no provider is reachable from the test
//!   world (no credentials, no network). It reproduces what the upgrade
//!   depends on in Claude Code: `--version`; a composer drawn on the terminal;
//!   a transcript in the agent's own project directory (one JSON record per
//!   turn, with the session id, working directory and timestamp the session
//!   watcher checks, held open as Claude Code holds its transcript); the
//!   `Stop`-hook equivalent, which is the real hook command `ah agent
//!   turn-boundary started|ended` run at each turn's edges; `--resume <id>`,
//!   which continues the transcript under its id; `/exit`, which ends it. In
//!   place of the model, the turn writes "the request" it would send, which
//!   is the whole transcript, to a log: that is where the test reads that the
//!   conversation came across (the spec's test row says "the mock LLM
//!   receives the earlier turns"; the LLM mock arrives with the real agents).
//!   The script uses shell builtins only: a native recorder's command
//!   tracing intercepts an external command, which is not what is under test.
//!   The two "installed versions" are two files of the scratch world reached
//!   through a link, as an installed agent is; installing is moving the link.
//! * Nothing else is a stand-in: the daemon, the launcher, both runners, the
//!   recorder, the session watcher, the viewer, the hook command and the
//!   `ah upgrade status` command are the real binary of this build. The
//!   installed build of `ah` is not changed (no activation store governs the
//!   scratch world), so the runner's build does not move: the profile change
//!   is the agent's alone.
//!
//! @tag live-upgrades
//! @tag integration

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::{SESSION_EXECUTION_PROFILE_CHANGED_EVENT, SessionExecutionProfileChanged};
use ah_local_db::SessionEpochStore;
use ah_process_output::ReliableOutput;
use ah_rest_api_contract::SessionEvent;
use ah_rest_server::ahr_events::{events_ahr_path, reconstruct_session_events};

#[path = "common/attached_viewer.rs"]
mod attached_viewer;
#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_daemon.rs"]
mod private_daemon;
#[path = "common/scratch_home.rs"]
mod scratch_home;

use attached_viewer::Viewer;
use failure_log::FailureLog;
use scratch_home::ScratchWorld;

const SUITE: &str = "eager-upgrade-real-daemon-lu-m6";
const PROMPT: &str = "do the first task";
const OLD_VERSION: &str = "2.1.312";
const NEW_VERSION: &str = "2.1.320";
/// Long enough for the daemon's eager tick (30 s), the checkpoint, the stop
/// and the resume on a loaded host; every wait returns as soon as its fact holds.
const PATIENCE: Duration = Duration::from_secs(150);

/// How the newer agent behaves.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Agent {
    /// Resumes the conversation it is given.
    Good,
    /// Migrates the native session file it is asked to resume, and exits:
    /// the new agent that cannot resume what the old one wrote.
    MigratesThenExits,
}

/// The stand-in `claude` of one installed version (see the header).
///
/// The stand-in of the version the session starts on also performs the
/// install of the newer one (`install`: the link, and the file it moves to),
/// as its first act. The daemon looks at a session's agent for the first time
/// some seconds after the session registers and then holds that judgement for
/// 10 minutes, so an install the test made after its own waits could miss the
/// first look on a loaded host and stall the test; an install the agent makes
/// as it starts follows the agent record (written before the agent starts) by
/// milliseconds on any host.
fn agent_script(
    dir: &Path,
    version: &str,
    agent: Agent,
    install: Option<(&Path, &Path)>,
) -> String {
    let (link, new) = match install {
        Some((link, new)) => (link.display().to_string(), new.display().to_string()),
        None => (String::new(), String::new()),
    };
    let migrates = if agent == Agent::MigratesThenExits {
        "1"
    } else {
        "0"
    };
    r#"#!/usr/bin/env bash
D='@DIR@'; V='@VERSION@'; MIGRATES='@MIGRATES@'; LINK='@LINK@'; NEW='@NEW@'
export TZ=UTC
if [ "$1" = "--version" ]; then echo "$V (Claude Code)"; exit 0; fi
echo "$$" >> "$D/agent.pids"
{ echo START; for a in "$@"; do echo "arg:$a"; done; echo "exe:$0"; echo "version:$V"; echo "session:$AH_SESSION_ID"; } >> "$D/agent.log"
# `ah claude … -- <prompt>` starts a conversation; `--resume <id>` continues one.
resume=""; prompt=""; prev=""; after=0
for a in "$@"; do
  if [ "$prev" = "--resume" ]; then resume="$a"
  elif [ "$after" = 1 ]; then case "$a" in -*) ;; *) prompt="$a";; esac; fi
  [ "$a" = "--" ] && after=1
  prev="$a"
done
if [ -n "$LINK" ] && [ -z "$resume" ]; then
  ln -s "$NEW" "$LINK.staged" && mv -T "$LINK.staged" "$LINK" && echo "installed:$NEW" >> "$D/agent.log"
fi
cfg="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
enc=${PWD//[^A-Za-z0-9]/-}
if [ -n "$resume" ]; then id="$resume"; else read -r id < /proc/sys/kernel/random/uuid; fi
dir="$cfg/projects/$enc"; [ -d "$dir" ] || mkdir -p "$dir"
T="$dir/$id.jsonl"
{ echo "native:$id"; echo "transcript:$T"; } >> "$D/agent.log"
if [ "$MIGRATES" = 1 ] && [ -n "$resume" ]; then
  echo '{"migrated":"'"$V"'"}' >> "$T"
  echo "migrated-and-exiting" >> "$D/agent.log"
  exit 1
fi
exec 3>>"$T"
mark=""; n=0
if [ -n "$resume" ]; then
  [ -f "$T" ] && while IFS= read -r l; do n=$((n+1)); done < "$T"
  mark=" RESUMED-CONVERSATION turns=$n"
fi
draw() { printf '\033[2J\033[H────────────────────────\r\n❯ \r\n────────────────────────\r\n  ? for shortcuts%s\r\n' "$mark"; }
turn() {
  "$AH_BIN" agent turn-boundary started
  read -r u < /proc/sys/kernel/random/uuid
  printf -v ts '%(%Y-%m-%dT%H:%M:%S.000Z)T' -1
  printf '{"parentUuid":null,"isSidechain":false,"userType":"external","cwd":"%s","sessionId":"%s","version":"%s","type":"user","message":{"role":"user","content":"%s"},"uuid":"%s","timestamp":"%s"}\n' "$PWD" "$id" "$V" "$1" "$u" "$ts" >&3
  { echo "REQUEST version=$V resumed=${resume:+1}"; while IFS= read -r l; do echo "$l"; done < "$T"; echo "END"; } >> "$D/requests.log"
  "$AH_BIN" agent turn-boundary ended
}
draw
[ -n "$prompt" ] && { turn "$prompt"; draw; }
while IFS= read -r line; do
  echo "got:$line" >> "$D/agent.log"
  if [ "$line" = "/exit" ]; then printf 'bye\r\n'; exit 0; fi
  turn "$line"; draw
done
"#
    .replace("@DIR@", &dir.display().to_string())
    .replace("@VERSION@", version)
    .replace("@MIGRATES@", migrates)
    .replace("@LINK@", &link)
    .replace("@NEW@", &new)
}

/// The agent's launches, as argument lists, from its log.
fn agent_launches(log: &str) -> Vec<Vec<String>> {
    let mut launches: Vec<Vec<String>> = Vec::new();
    for line in log.lines() {
        if line == "START" {
            launches.push(Vec::new());
        } else if let (Some(arg), Some(current)) = (line.strip_prefix("arg:"), launches.last_mut())
        {
            current.push(arg.to_string());
        }
    }
    launches
}

/// The values of the log lines `key:<value>`, in order.
fn log_values(log: &str, key: &str) -> Vec<String> {
    log.lines()
        .filter_map(|line| line.strip_prefix(&format!("{key}:")))
        .map(str::to_string)
        .collect()
}

fn wait_for(what: &str, timeout: Duration, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !ready() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn manifest_json(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// Whether the process has ended (gone, or a zombie nobody has reaped yet).
fn process_ended(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state == "Z" || state == "X"),
    }
}

/// Stops the runners of the world, which the daemon's launch started outside
/// the test's process tree: by the pid each manifest names, and only when that
/// process still runs a command of this world (a recycled pid is left alone).
/// Dropped before the world, so the runners end before the daemon does.
struct Runners {
    root: PathBuf,
    dir: PathBuf,
}

impl Runners {
    fn pids(&self) -> Vec<u32> {
        let mut pids = Vec::new();
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json")
                || name.ends_with(".agent.json")
                || name.ends_with(".handoff.json")
            {
                continue;
            }
            if let Some(pid) = manifest_json(&entry.path())
                .and_then(|manifest| manifest["pid"].as_u64())
                .and_then(|pid| u32::try_from(pid).ok())
            {
                pids.push(pid);
            }
        }
        pids
    }

    fn belongs_to_the_world(&self, pid: u32) -> bool {
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|cmdline| {
            String::from_utf8_lossy(&cmdline).contains(&*self.root.to_string_lossy())
        })
    }
}

impl Drop for Runners {
    fn drop(&mut self) {
        let ours: Vec<u32> = self
            .pids()
            .into_iter()
            .filter(|pid| !process_ended(*pid) && self.belongs_to_the_world(*pid))
            .collect();
        for pid in &ours {
            // SAFETY: signals a runner this test's daemon started (checked above).
            unsafe { libc::kill(*pid as i32, libc::SIGTERM) };
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while ours.iter().any(|pid| !process_ended(*pid)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        for pid in ours.iter().filter(|pid| !process_ended(**pid)) {
            // SAFETY: as above.
            unsafe { libc::kill(*pid as i32, libc::SIGKILL) };
        }
    }
}

/// A running session of a world with its own daemon.
struct Lab {
    // Dropped first: the runners end before the world's daemon is stopped.
    _runners: Runners,
    world: ScratchWorld,
    log: FailureLog,
    agent_dir: PathBuf,
    repo: PathBuf,
    link: PathBuf,
    v1: PathBuf,
    v2: PathBuf,
    runtime: PathBuf,
    runners: PathBuf,
    session: String,
    native: String,
    transcript: PathBuf,
}

impl Drop for Lab {
    /// A failed test keeps what the agent, the runners and the daemon said.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let kept = |extension: &str| self.log.path().with_extension(extension);
        let _ = std::fs::copy(self.agent_dir.join("agent.log"), kept("agent.log"));
        let _ = std::fs::copy(self.agent_dir.join("requests.log"), kept("requests.log"));
        let _ = std::fs::copy(self.world.ah_home().join("daemon.log"), kept("daemon.log"));
        let _ = std::fs::copy(
            self.world.ah_home().join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME),
            kept("ledger.jsonl"),
        );
        let runners = kept("runners");
        let _ = std::fs::create_dir_all(&runners);
        for entry in std::fs::read_dir(&self.runners).into_iter().flatten().flatten() {
            if entry.path().is_file() {
                let _ = std::fs::copy(entry.path(), runners.join(entry.file_name()));
            }
        }
        let dump: Vec<String> = self
            .agent_events()
            .into_iter()
            .map(|(idx, event)| format!("{idx}: {event}"))
            .collect();
        let _ = std::fs::write(kept("events.txt"), dump.join("\n"));
        let _ = std::fs::copy(
            self.world.path().join("viewer.stderr"),
            kept("viewer.stderr"),
        );
        let _ = std::io::Write::write_fmt(
            &mut std::io::stderr().lock(),
            format_args!("logs kept next to {}\n", self.log.path().display()),
        );
    }
}

impl Lab {
    /// A world whose agent is `OLD_VERSION`, with `new_agent` installable as
    /// `NEW_VERSION`, an eager policy, and a session running under the daemon
    /// the launch started, its native session listed in the ledger.
    fn start(name: &str, new_agent: Agent) -> Lab {
        let world = ScratchWorld::new("ah-eag-").expect("scratch world");
        let log = FailureLog::new(SUITE, name);
        let root = world.path().to_path_buf();
        let agent_dir = root.join("agent");
        let repo = root.join("repo");
        let runtime = root.join("x");
        let (v1, v2) = (root.join("v1/claude"), root.join("v2/claude"));
        for dir in [
            &agent_dir,
            &repo,
            &runtime,
            v1.parent().unwrap(),
            v2.parent().unwrap(),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // The session sockets live in the runtime directory, which is private.
        std::fs::set_permissions(
            &runtime,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.invalid")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.invalid")
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["commit", "-q", "--allow-empty", "-m", "init"]);
        let link = root.join("claude");
        for (path, version, agent, install) in [
            (&v1, OLD_VERSION, Agent::Good, Some((&link, &v2))),
            (&v2, NEW_VERSION, new_agent, None),
        ] {
            let install = install.map(|(link, new)| (link.as_path(), new.as_path()));
            std::fs::write(path, agent_script(&agent_dir, version, agent, install)).unwrap();
            std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        }
        std::os::unix::fs::symlink(&v1, &link).unwrap();
        // The policy the fleet sets (`specs/Configuration.md` § `[upgrades]`).
        std::fs::write(
            world.ah_home().join("config.toml"),
            "[upgrades]\nagent-policy = \"eager\"\n",
        )
        .unwrap();
        let runners = world.ah_home().join("s").join("runners");
        let mut lab = Lab {
            _runners: Runners {
                root: root.clone(),
                dir: runners.clone(),
            },
            world,
            log,
            agent_dir,
            repo,
            link,
            v1,
            v2,
            runtime,
            runners,
            session: String::new(),
            native: String::new(),
            transcript: PathBuf::new(),
        };
        lab.launch();
        lab
    }

    /// `ah` of this world: its daemon namespace, runtime directory and agent.
    fn ah(&self) -> Command {
        let mut command = self.world.command(env!("CARGO_BIN_EXE_ah"));
        command
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env("AH_CLAUDE_BINARY", &self.link)
            .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
            .env("AH_LOG_LEVEL", "info")
            .current_dir(&self.repo)
            .stdin(Stdio::null());
        // Nothing of an enclosing agent session's `AH_*` reaches the world,
        // except what this world sets for it: an inherited runtime root would
        // make the launch an installed build, and an inherited state
        // directory would put the world's files in the developer's.
        let set_here: Vec<std::ffi::OsString> =
            command.get_envs().map(|(name, _)| name.to_os_string()).collect();
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("AH_") && !set_here.contains(&name) {
                command.env_remove(&name);
            }
        }
        command
    }

    fn agent_log(&self) -> String {
        std::fs::read_to_string(self.agent_dir.join("agent.log")).unwrap_or_default()
    }

    fn requests(&self) -> Vec<String> {
        std::fs::read_to_string(self.agent_dir.join("requests.log"))
            .unwrap_or_default()
            .split("END\n")
            .filter(|block| !block.trim().is_empty())
            .map(str::to_string)
            .collect()
    }

    fn manifest(&self, generation: Option<u64>) -> PathBuf {
        match generation {
            None => self.runners.join(format!("{}.json", self.session)),
            Some(generation) => self.runners.join(format!("{}.{generation}.json", self.session)),
        }
    }

    fn manifest_state(&self, generation: Option<u64>, state: &str) -> bool {
        manifest_json(&self.manifest(generation)).is_some_and(|manifest| manifest["state"] == state)
    }

    /// `ah claude --detach`: the real launch, which starts the daemon, the
    /// session's runner and the stand-in agent.
    fn launch(&mut self) {
        let output = self
            .ah()
            .args(["claude", "--detach", "--no-viewer", "--no-sandbox"])
            .args(["--working-copy", "in-place", "--cwd"])
            .arg(&self.repo)
            .arg(PROMPT)
            .reliable_output()
            .expect("run ah claude --detach");
        self.log.output("ah claude --detach", &output);
        assert!(
            output.status.success(),
            "ah claude --detach failed; log: {}",
            self.log.path().display()
        );
        wait_for("the agent to start", PATIENCE, || {
            self.agent_log().contains("native:")
        });
        let log = self.agent_log();
        self.session = log_values(&log, "session").remove(0);
        self.native = log_values(&log, "native").remove(0);
        self.transcript = PathBuf::from(log_values(&log, "transcript").remove(0));
        wait_for("the first turn to be requested", PATIENCE, || {
            !self.requests().is_empty()
        });
        wait_for("the old runner's manifest", PATIENCE, || {
            self.manifest_state(None, "running")
        });
    }

    /// The real watcher's entry for this session's native session.
    fn ledger_lists_the_native_session(&self) -> bool {
        let ledger =
            self.world.ah_home().join(ah_agents::recorded_native_sessions::LEDGER_FILE_NAME);
        std::fs::read_to_string(ledger).unwrap_or_default().lines().any(|line| {
            serde_json::from_str::<serde_json::Value>(line).is_ok_and(|entry| {
                entry["session_id"] == self.session.as_str()
                    && entry["native_session_id"] == self.native.as_str()
            })
        })
    }

    /// This session in `ah upgrade status --json`.
    fn upgrade_status(&self) -> serde_json::Value {
        let output = self
            .ah()
            .args(["upgrade", "status", "--json"])
            .reliable_output()
            .expect("run ah upgrade status");
        assert!(
            output.status.success(),
            "ah upgrade status failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).expect("upgrade status is JSON");
        report["sessions"]
            .as_array()
            .and_then(|sessions| sessions.iter().find(|s| s["session_id"] == self.session.as_str()))
            .cloned()
            .unwrap_or_else(|| panic!("the session is not in the status: {report}"))
    }

    fn recordings(&self) -> PathBuf {
        self.world.ah_home().join("recordings")
    }

    /// The daemon's recording of the session: `(event index, text)` of each
    /// event it holds, in order.
    fn agent_events(&self) -> Vec<(u32, String)> {
        let path = events_ahr_path(&self.recordings(), &self.session);
        let Ok(mut reader) = ah_recorder::AhrReader::new(&path) else {
            return Vec::new();
        };
        reader
            .read_all_events()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|event| match event {
                ah_recorder::AhrEvent::AgentEvent {
                    event_idx, payload, ..
                } => Some((event_idx, String::from_utf8_lossy(&payload).into_owned())),
                _ => None,
            })
            .collect()
    }

    fn events(&self) -> Vec<SessionEvent> {
        reconstruct_session_events(&events_ahr_path(&self.recordings(), &self.session))
            .unwrap_or_default()
    }

    /// The payloads of the observations the daemon recorded under `name`.
    fn observations(&self, name: &str) -> Vec<serde_json::Value> {
        self.events()
            .iter()
            .filter_map(|event| match event {
                SessionEvent::SessionActivityObservation(o) if o.name == name.as_bytes() => {
                    serde_json::from_slice(&o.payload).ok()
                }
                _ => None,
            })
            .collect()
    }

    fn profile_changes(&self) -> Vec<SessionExecutionProfileChanged> {
        self.observations(SESSION_EXECUTION_PROFILE_CHANGED_EVENT)
            .into_iter()
            .map(|payload| serde_json::from_value(payload).expect("a profile change"))
            .collect()
    }

    /// The daemon's durable epoch of the session.
    async fn epoch(&self) -> i64 {
        let pool = ah_local_db::connection::open_sqlite_read_only(
            &self.world.ah_home().join("daemon.sqlite"),
        )
        .await
        .expect("open the daemon's database");
        SessionEpochStore::new(&pool)
            .current(&self.session)
            .await
            .expect("the epoch")
            .value()
    }

    /// The viewer of the launch, on a pseudo-terminal, painting the agent.
    fn attach_viewer(&self) -> Viewer {
        let viewer = Viewer::start(&self.world, &self.runtime, &self.session, 150_000);
        self.wait_for_screen(&viewer, "for shortcuts");
        viewer
    }

    /// Wait until the viewer has drawn `needle`; a timeout keeps the screen.
    fn wait_for_screen(&self, viewer: &Viewer, needle: &str) {
        let deadline = Instant::now() + PATIENCE;
        while !viewer.screen_text().contains(needle) {
            if Instant::now() >= deadline {
                let _ = std::fs::write(
                    self.log.path().with_extension("screen.txt"),
                    viewer.screen_text(),
                );
                panic!("timed out waiting for the viewer to draw {needle:?}");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The session's status as the daemon's row reads it (`ah session show`).
    fn row_status(&self) -> String {
        let output = self
            .ah()
            .args(["session", "show", &self.session])
            .reliable_output()
            .expect("run ah session show");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("Status:"))
            .map(|status| status.trim().to_string())
            .unwrap_or_else(|| panic!("no status in: {}", String::from_utf8_lossy(&output.stdout)))
    }

    /// The launch's stored report, whose `finished` state is what
    /// `session.finished` is published with.
    fn report_state(&self) -> String {
        let path = self
            .world
            .ah_home()
            .join("session-reports")
            .join(format!("{}.json", self.session));
        manifest_json(&path).map_or_else(
            || "unreadable".to_string(),
            |report| report["state"].as_str().unwrap_or("none").to_string(),
        )
    }

    /// The pid the run directory's owner marker names.
    fn owner_marker_pid(&self) -> Option<u32> {
        let marker = self
            .world
            .ah_home()
            .join("detached-runs")
            .join(&self.session)
            .join("ah-review-run.owner");
        std::fs::read_to_string(marker).ok()?.split_whitespace().next()?.parse().ok()
    }

    /// The session is still running as far as the row, the launch's report and
    /// the run directory's owner go: nothing settled it, and the owner is a
    /// runner that lives.
    fn assert_still_running(&self, owner: u32) {
        assert_eq!(self.row_status(), "running", "the session's row");
        assert_eq!(
            self.report_state(),
            "running",
            "no session.finished was published"
        );
        assert_eq!(
            self.owner_marker_pid(),
            Some(owner),
            "the run directory's owner"
        );
        assert!(!process_ended(owner), "the owner lives");
    }

    /// The canonical path of an installed agent file, as the daemon names it.
    fn canonical(path: &Path) -> String {
        std::fs::canonicalize(path).unwrap().display().to_string()
    }

    /// Whether the daemon's recording holds a terminal status for the session.
    fn recorded_an_end(&self) -> bool {
        self.events().iter().any(|event| match event {
            SessionEvent::SessionEnded(_) => true,
            SessionEvent::Status(status) => status.status.is_terminal(),
            _ => false,
        })
    }
}

/// The recording's events carry the daemon's own event indexes: they run
/// without a gap or a repeat, whatever runner produced them.
fn assert_indexes_continue(events: &[(u32, String)]) {
    for pair in events.windows(2) {
        assert_eq!(
            pair[1].0,
            pair[0].0 + 1,
            "the recording's event indexes jump or repeat: {} then {}",
            pair[0].0,
            pair[1].0
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eager_upgrade_resumes_conversation_claude() {
    let lab = Lab::start("eager-resume", Agent::Good);
    let old_pid = manifest_json(&lab.manifest(None)).unwrap()["pid"].as_u64().unwrap() as u32;
    // The agent installed the newer one as it started (see `agent_script`),
    // before anything read the session through the daemon.
    assert!(
        lab.agent_log().contains("installed:"),
        "the install happened: {}",
        lab.agent_log()
    );
    let pending = lab.upgrade_status();
    assert_eq!(pending["policy"], "eager", "{pending}");
    assert_eq!(
        pending["agent_upgrade"]["version"], NEW_VERSION,
        "the install is a pending agent upgrade: {pending}"
    );

    // The real session watcher has pinned the native session in the ledger.
    wait_for("the native session in the ledger", PATIENCE, || {
        lab.ledger_lists_the_native_session()
    });
    let transcript_before = std::fs::read_to_string(&lab.transcript).unwrap();
    let mut viewer = lab.attach_viewer();

    // The daemon's own eager trigger asks the runner: the viewer is told, the
    // new runner resumes the conversation.
    lab.wait_for_screen(&viewer, "the conversation resumes");
    wait_for("the new runner to confirm the resume", PATIENCE, || {
        lab.manifest_state(Some(2), "resumed")
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    lab.wait_for_screen(&viewer, "RESUMED-CONVERSATION");

    // The same session, the next generation.
    let first = manifest_json(&lab.manifest(None)).expect("the old manifest stays");
    let second = manifest_json(&lab.manifest(Some(2))).unwrap();
    assert_eq!(second["session_id"], lab.session.as_str());
    assert_eq!(second["runner_generation"], 2);
    assert_ne!(second["pid"], first["pid"]);
    assert_eq!(first["state"], "final");
    // The session did not end: the row and the launch's report say running,
    // and the run directory belongs to the new runner, which lives.
    let new_pid = second["pid"].as_u64().unwrap() as u32;
    wait_for("the run directory to name the new runner", PATIENCE, || {
        lab.owner_marker_pid() == Some(new_pid)
    });
    lab.assert_still_running(new_pid);
    let last = first["last_emitted_frame_seq"]
        .as_u64()
        .expect("the old runner's last sequence");
    assert_eq!(
        second["adopted"]["last_emitted_frame_seq"].as_u64(),
        Some(last)
    );

    // The native session continued: the new agent, the same conversation, no
    // prompt, nothing pinned or forked.
    let log = lab.agent_log();
    let launches = agent_launches(&log);
    assert_eq!(launches.len(), 2, "the agent started twice: {launches:?}");
    assert!(launches[0].iter().any(|a| a == PROMPT), "{:?}", launches[0]);
    let resume = launches[1].iter().position(|a| a == "--resume").expect("--resume");
    assert_eq!(
        launches[1][resume + 1],
        lab.native,
        "the pinned native session"
    );
    assert!(
        !launches[1].iter().any(|a| a == PROMPT),
        "no prompt: {:?}",
        launches[1]
    );
    assert!(
        !launches[1].iter().any(|a| a == "--session-id"),
        "pins and forks nothing"
    );
    assert_eq!(log_values(&log, "version"), [OLD_VERSION, NEW_VERSION]);
    assert_eq!(
        log_values(&log, "native"),
        [lab.native.clone(), lab.native.clone()]
    );
    assert_eq!(
        log_values(&log, "session"),
        [lab.session.clone(), lab.session.clone()]
    );
    assert!(
        log_values(&log, "exe").iter().all(|exe| exe == &lab.link.display().to_string()),
        "both launches resolve the agent through the install: {log}"
    );
    assert!(
        std::fs::read_to_string(&lab.transcript)
            .unwrap()
            .starts_with(&transcript_before),
        "the transcript only grew"
    );

    // The viewer rides through, and what it types reaches the new agent.
    assert!(viewer.still_running(), "the viewer outlives the hand-over");
    assert!(!viewer.screen_text().contains("ended."));
    viewer.type_bytes(b"second task\r");
    wait_for(
        "the viewer's line to reach the resumed agent",
        PATIENCE,
        || lab.agent_log().contains("got:second task"),
    );
    // The daemon reaches the new runner too: a prompt through the daemon.
    let prompt = lab
        .ah()
        .args(["session", "prompt", &lab.session, "--message", "third task"])
        .reliable_output()
        .expect("run ah session prompt");
    assert!(
        prompt.status.success(),
        "ah session prompt reaches the new runner: {}",
        String::from_utf8_lossy(&prompt.stderr)
    );
    wait_for(
        "the daemon's prompt to reach the resumed agent",
        PATIENCE,
        || lab.agent_log().contains("got:third task"),
    );
    // The first turn, then one request per line sent after it.
    wait_for("the third request", PATIENCE, || lab.requests().len() >= 3);
    assert_eq!(lab.requests().len(), 3);
    // The request of the first turn after the upgrade carries the earlier turn,
    // under the new agent; the next carries both.
    let requests = lab.requests();
    assert!(requests[1].starts_with(&format!("REQUEST version={NEW_VERSION} resumed=1")));
    assert!(
        requests[1].contains(PROMPT) && requests[1].contains("second task"),
        "{}",
        requests[1]
    );
    assert!(
        requests[2].contains(PROMPT)
            && requests[2].contains("second task")
            && requests[2].contains("third task"),
        "{}",
        requests[2]
    );
    // One native session file, the one the conversation began in.
    let transcripts: Vec<_> = std::fs::read_dir(lab.transcript.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|x| x == "jsonl"))
        .collect();
    assert_eq!(
        transcripts.len(),
        1,
        "the conversation was not forked: {transcripts:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&lab.transcript).unwrap().lines().count(),
        3
    );

    // The daemon recorded the transition: the epoch advanced once, at the
    // fence, and the agent's profile change is under it.
    wait_for("the daemon to record the profile change", PATIENCE, || {
        !lab.profile_changes().is_empty()
    });
    assert_eq!(lab.epoch().await, 1, "one fence advanced the epoch once");
    let fenced = lab.observations("session.upgrade.fenced");
    assert_eq!(fenced.len(), 1, "{fenced:?}");
    assert_eq!(fenced[0]["epoch"], 1);
    assert_eq!(fenced[0]["generation"], 1);
    assert_eq!(lab.observations("session.upgrade.completed").len(), 1);
    let changes = lab.profile_changes();
    assert_eq!(
        changes.len(),
        1,
        "the runner's build did not move: {changes:?}"
    );
    let mut change = serde_json::to_value(&changes[0]).unwrap();
    // The runner does not learn the new agent's version (it reports `?`), and
    // the daemon records what it does not know as `null`, never a guess
    // (§ Version transitions are a light profile transition): the event may
    // carry the new version once a runner reports it, and must then be right.
    let to_version = change["to"]["version"].take();
    assert!(
        to_version.is_null() || to_version == NEW_VERSION,
        "the new version is unknown or right: {to_version}"
    );
    assert_eq!(
        change,
        serde_json::json!({
            "kind": "version",
            "subject": "agent",
            "from": { "version": OLD_VERSION, "executable": Lab::canonical(&lab.v1) },
            "to": { "version": null, "executable": Lab::canonical(&lab.v2) },
            "epoch": 1,
        })
    );

    // No pending change is left, and none failed.
    let after = lab.upgrade_status();
    assert!(
        after.get("agent_upgrade").is_none(),
        "no pending change: {after}"
    );
    assert!(
        after.get("agent_upgrade_failed").is_none(),
        "no failure: {after}"
    );

    // The session never ended, and the daemon's events run on across the
    // generations in order with no gap or duplicate.
    assert!(
        !lab.recorded_an_end(),
        "the daemon recorded no end of the session"
    );
    let events = lab.agent_events();
    assert_indexes_continue(&events);
    let position = |needle: &str| events.iter().position(|(_, text)| text.contains(needle));
    let fence = position("session.upgrade.fenced").expect("the fence");
    let adoption = position("session.upgrade.completed").expect("the adoption");
    assert!(fence < adoption, "the fence precedes the adoption");
    assert!(
        events.len() > adoption + 1,
        "events of the new generation follow the adoption: {events:?}"
    );

    // The runner that ends the session settles it: the agent's own exit ends
    // the row `completed`, finishes the launch's report (`session.finished`)
    // and releases the run directory.
    let prompt = lab
        .ah()
        .args(["session", "prompt", &lab.session, "--message", "/exit"])
        .reliable_output()
        .expect("run ah session prompt");
    assert!(
        prompt.status.success(),
        "{}",
        String::from_utf8_lossy(&prompt.stderr)
    );
    wait_for("the adopted runner to settle the launch", PATIENCE, || {
        lab.report_state() == "finished"
    });
    wait_for("the run directory to be released", PATIENCE, || {
        lab.owner_marker_pid().is_none()
    });
    assert_eq!(lab.row_status(), "completed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn eager_upgrade_rolls_back_when_the_new_agent_cannot_resume() {
    let lab = Lab::start("eager-rollback", Agent::MigratesThenExits);
    let old_pid = manifest_json(&lab.manifest(None)).unwrap()["pid"].as_u64().unwrap() as u32;
    assert!(
        lab.agent_log().contains("installed:"),
        "the install happened: {}",
        lab.agent_log()
    );
    wait_for("the native session in the ledger", PATIENCE, || {
        lab.ledger_lists_the_native_session()
    });
    let transcript_before = std::fs::read_to_string(&lab.transcript).unwrap();

    // The new agent migrates the native session file and exits: the old
    // runner restores the file and starts a runner of its own build as
    // generation +2, which resumes with the agent the session had.
    wait_for("the rollback runner to run the session", PATIENCE, || {
        lab.manifest_state(Some(3), "resumed") || lab.manifest_state(Some(3), "running")
    });
    wait_for("the daemon to record the rollback", PATIENCE, || {
        !lab.observations("session.upgrade.rolled_back").is_empty()
    });
    wait_for("the old runner to exit", PATIENCE, || {
        process_ended(old_pid)
    });
    // The rollback is not the session's end either: the row and the report say
    // running, and the run directory belongs to the rollback runner.
    let rollback_pid =
        manifest_json(&lab.manifest(Some(3))).unwrap()["pid"].as_u64().unwrap() as u32;
    wait_for(
        "the run directory to name the rollback runner",
        PATIENCE,
        || lab.owner_marker_pid() == Some(rollback_pid),
    );
    lab.assert_still_running(rollback_pid);

    let log = lab.agent_log();
    assert_eq!(
        log_values(&log, "version"),
        [OLD_VERSION, NEW_VERSION, OLD_VERSION],
        "the old agent, the new one that failed, the old one again: {log}"
    );
    let launches = agent_launches(&log);
    assert_eq!(launches.len(), 3, "{launches:?}");
    for launch in &launches[1..] {
        let resume = launch.iter().position(|a| a == "--resume").expect("--resume");
        assert_eq!(launch[resume + 1], lab.native);
    }
    assert!(log.contains("migrated-and-exiting"));
    assert_eq!(
        std::fs::read_to_string(&lab.transcript).unwrap(),
        transcript_before,
        "the native session file is what the old agent wrote, not what the new one migrated"
    );

    // The daemon: the epoch advanced at the fence and again at the rollback,
    // and the profile change is the rollback form.
    assert_eq!(
        lab.epoch().await,
        2,
        "the fence and the rollback each advanced it"
    );
    let rolled_back = lab.observations("session.upgrade.rolled_back");
    assert_eq!(rolled_back.len(), 1, "{rolled_back:?}");
    let reason = rolled_back[0]["reason"].as_str().expect("a reason").to_string();
    assert!(
        lab.observations("session.upgrade.completed").is_empty(),
        "no adoption"
    );
    wait_for(
        "the daemon to record the rollback's profile change",
        PATIENCE,
        || !lab.profile_changes().is_empty(),
    );
    let changes = lab.profile_changes();
    assert_eq!(changes.len(), 1, "{changes:?}");
    assert!(changes[0].rollback, "{changes:?}");
    assert_eq!(changes[0].epoch, 2);
    assert_eq!(changes[0].reason.as_deref(), Some(reason.as_str()));
    assert_eq!(
        changes[0].from.executable.as_deref(),
        Some(Lab::canonical(&lab.v2).as_str()),
        "from what failed"
    );
    assert_eq!(
        changes[0].to.executable.as_deref(),
        Some(Lab::canonical(&lab.v1).as_str()),
        "to the restored source"
    );

    // The session shows the failed upgrade, and the change is still pending:
    // a rolled-back session is not asked again.
    wait_for("the status to show the failed upgrade", PATIENCE, || {
        lab.upgrade_status()["agent_upgrade_failed"] == reason.as_str()
    });
    assert_eq!(
        lab.upgrade_status()["agent_upgrade"]["version"],
        NEW_VERSION
    );
    assert!(
        !lab.recorded_an_end(),
        "the daemon recorded no end of the session"
    );
    assert_indexes_continue(&lab.agent_events());

    // The session runs on the old agent, and the daemon reaches its runner.
    let prompt = lab
        .ah()
        .args([
            "session",
            "prompt",
            &lab.session,
            "--message",
            "after the rollback",
        ])
        .reliable_output()
        .expect("run ah session prompt");
    assert!(
        prompt.status.success(),
        "ah session prompt reaches the rollback runner: {}",
        String::from_utf8_lossy(&prompt.stderr)
    );
    wait_for("the line to reach the restored agent", PATIENCE, || {
        lab.agent_log().contains("got:after the rollback")
    });
    assert_eq!(
        agent_launches(&lab.agent_log()).len(),
        3,
        "the daemon asks once per change"
    );
}
