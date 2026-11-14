// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hand-off file a runner leaves for its replacement
//! (`specs/Live-Upgrades.md` § Stop and resume, steps 4 and 5).
//!
//! The old runner is the only process that holds everything the new one must
//! inherit: the launch environment (secrets included), the workspace, sandbox
//! and mounts it provisioned, the account selection, and the files it owns.
//! It writes them here, 0600, and starts `ah agent record --adopt <file>`.
//! The new runner reads the file, checks that it really is the next
//! generation of a runner that no longer writes ([`Handoff::check_predecessor`]),
//! and adopts what the file names instead of provisioning it again.
//!
//! The file holds secrets and is named by a command line, so it is read the
//! way [`crate::agent_record::AgentRecord::read`] reads the agent's own file:
//! no link followed, a regular file, bounded, and here also owned by this user
//! and readable by no one else.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The schema word of a hand-off file.
pub const HANDOFF_SCHEMA: &str = "agent-harbor.runner-handoff.v1";

/// The most a hand-off file may hold: an environment and an argv, not data.
pub const MAX_HANDOFF_BYTES: u64 = 4 * 1024 * 1024;

/// The state word of a manifest whose runner has stopped writing.
pub const MANIFEST_STATE_FINAL: &str = "final";

/// The state word of a manifest whose runner writes the session.
pub const MANIFEST_STATE_RUNNING: &str = "running";

/// The state word of a new runner's manifest once its resumed agent is
/// confirmed (`specs/Live-Upgrades.md` § Stop and resume, step 6).
pub const MANIFEST_STATE_RESUMED: &str = "resumed";

/// What a runner hands to the next generation of the same session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    /// [`HANDOFF_SCHEMA`].
    pub schema: String,
    pub session_id: String,
    /// The adopting runner's generation: its predecessor's plus one.
    pub runner_generation: u64,
    /// The manifest of the runner being replaced; its final state is what
    /// lets the new runner start ([`Handoff::check_predecessor`]).
    pub predecessor_manifest: PathBuf,
    /// The launch environment, secrets included, as `KEY`/`VALUE` pairs.
    pub environment: Vec<(String, String)>,
    /// What the old runner provisioned and the new one adopts.
    pub adopted: AdoptedResources,
    /// The session socket the old runner released without unlinking.
    pub session_socket: PathBuf,
    /// The `.ahr` the new runner opens for append.
    pub recording: Option<PathBuf>,
    /// The agent's terminal size at the hand-off.
    pub pty_cols: u16,
    pub pty_rows: u16,
    /// What the new runner starts: the agent's resume command and the launch's
    /// agent flags, with initial-prompt and identity arguments removed.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// The old runner's recorder settings, so the successor is the same kind
    /// of recorder with the same daemon link.
    #[serde(default)]
    pub recorder: RecorderLaunch,
    /// Where the adopting runner writes its generation manifest, which the old
    /// runner watches for `resumed`. Absent: the runners directory's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_manifest: Option<PathBuf>,
    /// Set when this hand-off is a **rollback** (`specs/Live-Upgrades.md`
    /// § Failure and rollback): the old runner takes the session back from a
    /// new runner that failed to resume it, and starts a runner of its own
    /// build as generation `+2` (the failed one held `+1`). The code of the
    /// failure that led to it, which the rollback runner reports in
    /// `session.upgrade.rolled_back`. Its `predecessor_manifest` is the old
    /// runner's, two generations behind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback_reason: Option<String>,
    /// The frame sequence the adopting runner continues after, when the
    /// predecessor's manifest does not say it (a rollback: the failed new
    /// runner may have used numbers after the old runner's last).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continue_after: Option<u64>,
    /// The agent executable the adopting runner must run, for a rollback: the
    /// launch resolves the agent from this variable before anything else, so
    /// the resume runs the previous executable and not what a new launch would
    /// resolve now. It is applied after [`Self::environment`] and is not part
    /// of the environment a later hand-off carries on: the next upgrade
    /// resolves the agent afresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_pin: Option<AgentPin>,
}

/// An environment variable that pins the agent's executable for one runner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPin {
    /// The agent's launch override variable (`AH_CLAUDE_BINARY`, ...).
    pub env_var: String,
    /// The executable it names.
    pub value: String,
    /// What the launch override held before the pin (none: it was not set),
    /// which a launch records as the input a *new* launch resolves from
    /// (`crate::agent_record::AGENT_PIN_ORIGINAL_ENV`), so a pinned session
    /// still sees a newer executable as pending.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
}

impl AgentPin {
    /// The `NAME=value` entries the pin adds to a launch's environment: the
    /// override itself, then the original input it hides.
    pub fn assignments(&self) -> [String; 2] {
        [
            format!("{}={}", self.env_var, self.value),
            format!(
                "{}={}",
                crate::agent_record::AGENT_PIN_ORIGINAL_ENV,
                self.original.as_deref().unwrap_or_default()
            ),
        ]
    }
}

/// The settings of the old runner's `ah agent record` that its successor
/// repeats (`specs/Live-Upgrades.md` § Stop and resume, step 4). Everything a
/// launch derives again for itself (sockets it binds, the monitor, the files
/// it places) is left out; so is anything naming the old agent version.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecorderLaunch {
    /// `--passthrough`.
    #[serde(default)]
    pub passthrough: bool,
    /// `--headless`.
    #[serde(default)]
    pub headless: bool,
    /// `--task-manager-socket`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_manager_socket: Option<String>,
    /// `--agent-software`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_software: Option<String>,
    /// `--agent-model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_model: Option<String>,
    /// `--no-monitoring`.
    #[serde(default)]
    pub no_monitoring: bool,
    /// `--non-interactive`.
    #[serde(default)]
    pub non_interactive: bool,
    /// `--hooks-available`.
    #[serde(default)]
    pub hooks_available: bool,
    /// `--process-timeouts-mode`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_timeouts_mode: Option<String>,
    /// `--brotli-q`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brotli_q: Option<u32>,
    /// The old runner delivered its events on the task manager's socket
    /// directly (`AH_TASK_MANAGER_DIRECT_SOCKET=1`). That variable is one the
    /// successor's spawn withholds with the rest of the session's, so the
    /// choice travels here.
    #[serde(default)]
    pub direct_events: bool,
}

/// The identities of what the session's launch provisioned.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptedResources {
    /// The workspace the agent runs in; the new runner starts there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    /// The sandbox's identity, when the launch ran one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    /// The mounts' identities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<String>,
    /// The account and credential selection of the session's relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Why a hand-off file cannot be adopted.
#[derive(Debug, thiserror::Error)]
pub enum HandoffError {
    #[error("hand-off file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("hand-off file {path} is not usable: {reason}")]
    Invalid { path: PathBuf, reason: String },
    #[error("the runner being replaced is still running: {0}")]
    PredecessorRunning(String),
    #[error("not the next generation: {0}")]
    WrongGeneration(String),
    #[error("this generation was already adopted: {0}")]
    AlreadyAdopted(String),
}

/// The part of a runner manifest the adoption needs.
#[derive(Debug, Clone, Deserialize)]
pub struct PredecessorManifest {
    pub pid: u32,
    /// The runner process's start time (`/proc/<pid>/stat` field 22), where
    /// the platform has one: with `pid` it names the process, so a pid that
    /// another process now holds is not the runner.
    #[serde(default)]
    pub process_start_ticks: Option<u64>,
    /// The session the manifest belongs to, when it says.
    #[serde(default)]
    pub session_id: Option<String>,
    /// The session socket the runner served, when it says.
    #[serde(default)]
    pub session_socket: Option<String>,
    /// Absent in a manifest written before generations: generation 1.
    #[serde(default = "first_generation")]
    pub runner_generation: u64,
    /// [`MANIFEST_STATE_FINAL`] once the runner has stopped writing.
    #[serde(default)]
    pub state: Option<String>,
    /// The last frame sequence the runner emitted, which the next generation
    /// continues from.
    #[serde(default)]
    pub last_emitted_frame_seq: Option<u64>,
}

fn first_generation() -> u64 {
    1
}

impl PredecessorManifest {
    /// Whether the runner wrote its final state.
    pub fn is_final(&self) -> bool {
        self.state.as_deref() == Some(MANIFEST_STATE_FINAL)
    }
}

impl Handoff {
    /// Write the file at `path`, owner-only and in one step.
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        crate::agent_record::write_owner_only(path, &bytes)
    }

    /// Read the hand-off file at `path`, refusing anything but a regular file
    /// this user owns and no one else can read, within [`MAX_HANDOFF_BYTES`].
    pub fn read(path: &Path) -> Result<Self, HandoffError> {
        use std::io::Read;

        let io = |source| HandoffError::Io {
            path: path.to_path_buf(),
            source,
        };
        let invalid = |reason: String| HandoffError::Invalid {
            path: path.to_path_buf(),
            reason,
        };

        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path).map_err(io)?;
        let metadata = file.metadata().map_err(io)?;
        if !metadata.is_file() {
            return Err(invalid("not a regular file".into()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            // SAFETY: `geteuid` has no preconditions and cannot fail.
            if metadata.uid() != unsafe { libc::geteuid() } {
                return Err(invalid("owned by another user".into()));
            }
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err(invalid("readable by users other than its owner".into()));
            }
        }
        if metadata.len() > MAX_HANDOFF_BYTES {
            return Err(invalid(format!("larger than {MAX_HANDOFF_BYTES} bytes")));
        }
        let mut bytes = Vec::new();
        file.take(MAX_HANDOFF_BYTES).read_to_end(&mut bytes).map_err(io)?;
        let handoff: Self =
            serde_json::from_slice(&bytes).map_err(|error| invalid(error.to_string()))?;
        if handoff.schema != HANDOFF_SCHEMA {
            return Err(invalid(format!("unknown schema `{}`", handoff.schema)));
        }
        if handoff.session_id.is_empty() {
            return Err(invalid("names no session".into()));
        }
        if handoff.command.is_empty() {
            return Err(invalid("names no command to start".into()));
        }
        if let Some((key, _)) =
            handoff.environment.iter().find(|(key, _)| key.is_empty() || key.contains('='))
        {
            return Err(invalid(format!(
                "the environment variable name `{key}` is not one"
            )));
        }
        // The runner enters the workspace before it opens the other two, so a
        // relative path would land inside what the agent can write; and these
        // are paths the runner unlinks, appends to and binds.
        let paths = [
            ("predecessor_manifest", Some(&handoff.predecessor_manifest)),
            ("session_socket", Some(&handoff.session_socket)),
            ("recording", handoff.recording.as_ref()),
            ("runner_manifest", handoff.runner_manifest.as_ref()),
            ("workspace", handoff.adopted.workspace.as_ref()),
        ];
        for (name, path) in paths {
            if path.is_some_and(|path| !path.is_absolute()) {
                return Err(invalid(format!("{name} is not an absolute path")));
            }
        }
        Ok(handoff)
    }

    /// Check that this is the next generation of a runner that has stopped
    /// writing: its manifest says `final`, or its process is gone (a runner
    /// that died mid-upgrade, whose hand-off the daemon completes). Only one
    /// generation writes the `.ahr` and the session socket at a time.
    /// `process_alive` tells whether the process with this pid and start time
    /// (when the manifest has one) still runs.
    pub fn check_predecessor(
        &self,
        process_alive: impl Fn(u32, Option<u64>) -> bool,
    ) -> Result<PredecessorManifest, HandoffError> {
        let path = &self.predecessor_manifest;
        let manifest = read_predecessor(path)?;
        // The hand-off names what this runner unlinks and appends to, so what
        // it names must be what the runner being replaced served.
        if manifest.session_id.as_deref().is_some_and(|id| id != self.session_id) {
            return Err(HandoffError::Invalid {
                path: path.clone(),
                reason: format!(
                    "the predecessor's manifest belongs to another session than `{}`",
                    self.session_id
                ),
            });
        }
        if manifest
            .session_socket
            .as_deref()
            .is_some_and(|socket| Path::new(socket) != self.session_socket)
        {
            return Err(HandoffError::Invalid {
                path: path.clone(),
                reason: "the predecessor served another session socket than the hand-off names"
                    .into(),
            });
        }
        self.check_files_are_what_they_should_be()?;
        // A rollback follows the failed runner that held the generation in
        // between, whose manifest is not the predecessor's.
        let step = if self.rollback_reason.is_some() { 2 } else { 1 };
        if manifest.runner_generation + step != self.runner_generation {
            return Err(HandoffError::WrongGeneration(format!(
                "this runner is generation {}, its predecessor's manifest {} is generation {}",
                self.runner_generation,
                path.display(),
                manifest.runner_generation
            )));
        }
        if !manifest.is_final() && process_alive(manifest.pid, manifest.process_start_ticks) {
            return Err(HandoffError::PredecessorRunning(format!(
                "process {} of {} has not written its final manifest",
                manifest.pid,
                path.display()
            )));
        }
        Ok(manifest)
    }
}

impl Handoff {
    /// The session socket path holds nothing or a socket, and the recording
    /// nothing or a regular file (no link): the runner removes the one and
    /// appends to the other, and must not be pointed at anything else.
    fn check_files_are_what_they_should_be(&self) -> Result<(), HandoffError> {
        let wrong = |path: &Path, reason: &str| HandoffError::Invalid {
            path: path.to_path_buf(),
            reason: reason.to_string(),
        };
        #[cfg(unix)]
        if let Ok(metadata) = std::fs::symlink_metadata(&self.session_socket) {
            use std::os::unix::fs::FileTypeExt;
            if !metadata.file_type().is_socket() {
                return Err(wrong(
                    &self.session_socket,
                    "the session socket path holds a file that is not a socket",
                ));
            }
        }
        if let Some(recording) = &self.recording {
            if let Ok(metadata) = std::fs::symlink_metadata(recording) {
                if !metadata.is_file() {
                    return Err(wrong(recording, "the recording is not a regular file"));
                }
            }
        }
        Ok(())
    }

    /// Claim this generation of the session for the calling runner, so that
    /// two runners started from one hand-off (a daemon retrying, or
    /// completing a hand-off a live runner already took) never both write the
    /// recording. The claim is the file `claim_path` holding the claimer's
    /// pid, created exclusively; one whose process is gone is taken over.
    /// `process_alive` tells whether a pid runs.
    pub fn claim(
        claim_path: &Path,
        pid: u32,
        process_alive: impl Fn(u32) -> bool,
    ) -> Result<(), HandoffError> {
        use std::io::Write;

        let io = |source| HandoffError::Io {
            path: claim_path.to_path_buf(),
            source,
        };
        for _ in 0..2 {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            match options.open(claim_path) {
                Ok(mut file) => {
                    file.write_all(pid.to_string().as_bytes()).map_err(io)?;
                    return Ok(());
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let holder = std::fs::read_to_string(claim_path)
                        .ok()
                        .and_then(|text| text.trim().parse::<u32>().ok());
                    if let Some(holder) = holder.filter(|holder| process_alive(*holder)) {
                        return Err(HandoffError::AlreadyAdopted(format!(
                            "{} is held by process {holder}",
                            claim_path.display()
                        )));
                    }
                    // Its holder is gone: the claim is stale.
                    std::fs::remove_file(claim_path).map_err(io)?;
                }
                Err(error) => return Err(io(error)),
            }
        }
        Err(HandoffError::AlreadyAdopted(format!(
            "{} was claimed again while it was being taken over",
            claim_path.display()
        )))
    }
}

/// The file name of `session_id`'s hand-off file beside its manifests:
/// `{id}.handoff.json`, the id encoded as a manifest's is
/// (`ah_core::task_manager_wire::runner_manifest_file_name`). No generation is
/// in it: there is one hand-off at a time, and a daemon completing a failed one
/// finds it by the session id alone.
pub fn handoff_file_name(session_id: &str) -> String {
    let manifest = ah_core::task_manager_wire::runner_manifest_file_name(session_id);
    let stem = manifest.strip_suffix(".json").unwrap_or(&manifest);
    format!("{stem}.handoff.json")
}

/// Rewrite the manifest at `path` as the final state of a runner that has
/// stopped writing: `state: "final"`, `last_emitted_frame_seq` when known, and
/// `ended_at_unix_ms`. Every other field stays as the runner wrote it. The
/// manifest is replaced in one step, owner-only.
pub fn finalize_manifest(
    path: &Path,
    last_emitted_frame_seq: Option<u64>,
    now_ms: u64,
) -> std::io::Result<()> {
    update_manifest(path, |object| {
        object.insert("state".into(), MANIFEST_STATE_FINAL.into());
        match last_emitted_frame_seq {
            Some(seq) => {
                object.insert("last_emitted_frame_seq".into(), seq.into());
            }
            None => {
                object.remove("last_emitted_frame_seq");
            }
        }
        object.insert("ended_at_unix_ms".into(), now_ms.into());
        Ok(())
    })
}

/// Move the manifest at `path` from `running` to `resumed`: the new runner's
/// word that the resumed agent is confirmed, which the old runner watches for
/// (`specs/Live-Upgrades.md` § Stop and resume, step 6). A manifest in any
/// other state is refused.
pub fn mark_manifest_resumed(path: &Path, now_ms: u64) -> std::io::Result<()> {
    update_manifest(path, |object| {
        match object.get("state").and_then(serde_json::Value::as_str) {
            Some(MANIFEST_STATE_RUNNING) => {}
            other => {
                return Err(std::io::Error::other(format!(
                    "a manifest in state {other:?} cannot move to {MANIFEST_STATE_RESUMED}"
                )));
            }
        }
        object.insert("state".into(), MANIFEST_STATE_RESUMED.into());
        object.insert("resumed_at_unix_ms".into(), now_ms.into());
        Ok(())
    })
}

/// The `state` word of the manifest at `path`; `None` when the file is not
/// there, is unreadable, or says none.
pub fn manifest_state(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.get("state")?.as_str().map(str::to_string)
}

/// Read the manifest at `path` as a JSON object, let `change` edit it, and
/// replace the file with the result in one step, owner-only.
fn update_manifest(
    path: &Path,
    change: impl FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let bytes = std::fs::read(path)?;
    let mut value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    let object = value.as_object_mut().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "the manifest is not an object",
        )
    })?;
    change(object)?;
    let bytes = serde_json::to_vec_pretty(&value).map_err(std::io::Error::other)?;
    crate::agent_record::write_owner_only(path, &bytes)
}

/// The manifest at `path`, read like a hand-off file's input is: no link
/// followed, a regular file, bounded.
pub fn read_predecessor(path: &Path) -> Result<PredecessorManifest, HandoffError> {
    use std::io::Read;

    let io = |source| HandoffError::Io {
        path: path.to_path_buf(),
        source,
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(io)?;
    let metadata = file.metadata().map_err(io)?;
    if !metadata.is_file() || metadata.len() > MAX_HANDOFF_BYTES {
        return Err(HandoffError::Invalid {
            path: path.to_path_buf(),
            reason: "not a regular manifest file".into(),
        });
    }
    let mut bytes = Vec::new();
    file.take(MAX_HANDOFF_BYTES).read_to_end(&mut bytes).map_err(io)?;
    let manifest: PredecessorManifest =
        serde_json::from_slice(&bytes).map_err(|error| HandoffError::Invalid {
            path: path.to_path_buf(),
            reason: error.to_string(),
        })?;
    if manifest.pid == 0 {
        // `kill(0, …)` would signal a process group, not tell a process.
        return Err(HandoffError::Invalid {
            path: path.to_path_buf(),
            reason: "the manifest names no process".into(),
        });
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handoff(dir: &Path, generation: u64) -> Handoff {
        Handoff {
            schema: HANDOFF_SCHEMA.into(),
            session_id: "s1".into(),
            runner_generation: generation,
            predecessor_manifest: dir.join("s1.json"),
            environment: vec![("TOKEN".into(), "secret".into())],
            adopted: AdoptedResources {
                workspace: Some(dir.join("ws")),
                ..AdoptedResources::default()
            },
            session_socket: dir.join("s1.sock"),
            recording: Some(dir.join("s1.ahr")),
            pty_cols: 120,
            pty_rows: 40,
            command: "claude".into(),
            args: vec!["--resume".into(), "abc".into()],
            recorder: RecorderLaunch {
                passthrough: true,
                headless: true,
                task_manager_socket: Some("/run/tm.sock".into()),
                agent_software: Some("claude".into()),
                ..RecorderLaunch::default()
            },
            runner_manifest: None,
            rollback_reason: None,
            continue_after: None,
            agent_pin: None,
        }
    }

    fn manifest(dir: &Path, body: serde_json::Value) {
        std::fs::write(dir.join("s1.json"), body.to_string()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_hand_off_file_round_trips_owner_only_and_refuses_anything_else() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.json");
        let written = handoff(dir.path(), 2);
        written.write(&path).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(Handoff::read(&path).unwrap(), written);

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let error = Handoff::read(&path).unwrap_err().to_string();
        assert!(
            error.contains("readable by users other than its owner"),
            "{error}"
        );

        let link = dir.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(Handoff::read(&link).is_err(), "a link is not followed");

        let mut wrong_schema = handoff(dir.path(), 2);
        wrong_schema.schema = "other".into();
        wrong_schema.write(&path).unwrap();
        assert!(Handoff::read(&path).unwrap_err().to_string().contains("unknown schema"));
    }

    #[test]
    fn the_predecessor_must_be_the_previous_generation_and_have_stopped_writing() {
        let dir = tempfile::tempdir().unwrap();
        let next = handoff(dir.path(), 2);

        manifest(dir.path(), serde_json::json!({"pid": 7, "state": "final"}));
        assert!(
            next.check_predecessor(|_, _| true).is_ok(),
            "final: alive or not"
        );

        manifest(dir.path(), serde_json::json!({"pid": 7}));
        assert!(
            matches!(
                next.check_predecessor(|_, _| true),
                Err(HandoffError::PredecessorRunning(_))
            ),
            "alive and not final"
        );
        assert!(
            next.check_predecessor(|_, _| false).is_ok(),
            "died mid-upgrade"
        );

        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "final", "runner_generation": 2}),
        );
        assert!(matches!(
            next.check_predecessor(|_, _| false),
            Err(HandoffError::WrongGeneration(_))
        ));
    }

    /// A rollback hand-off names the old runner's manifest, two generations
    /// behind the runner it starts: that, and only that, is accepted for it,
    /// and an ordinary hand-off still needs the generation just before.
    #[cfg(unix)]
    #[test]
    fn a_rollback_hand_off_follows_the_runner_two_generations_back() {
        let dir = tempfile::tempdir().unwrap();
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "final", "runner_generation": 1}),
        );
        let mut rollback = handoff(dir.path(), 3);
        rollback.rollback_reason = Some("successor-exited".into());
        assert!(rollback.check_predecessor(|_, _| false).is_ok());

        let mut wrong = handoff(dir.path(), 2);
        wrong.rollback_reason = Some("successor-exited".into());
        assert!(
            matches!(
                wrong.check_predecessor(|_, _| false),
                Err(HandoffError::WrongGeneration(_))
            ),
            "a rollback is not the next generation"
        );
        assert!(
            matches!(
                handoff(dir.path(), 3).check_predecessor(|_, _| false),
                Err(HandoffError::WrongGeneration(_))
            ),
            "and a hand-off that names no rollback may not skip one"
        );
    }

    #[cfg(unix)]
    #[test]
    fn what_the_hand_off_names_must_be_what_the_predecessor_served() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.json");

        let mut relative = handoff(dir.path(), 2);
        relative.recording = Some(PathBuf::from("rec.ahr"));
        relative.write(&path).unwrap();
        assert!(Handoff::read(&path).unwrap_err().to_string().contains("not an absolute path"));

        let mut bad_key = handoff(dir.path(), 2);
        bad_key.environment.push(("A=B".into(), "x".into()));
        bad_key.write(&path).unwrap();
        assert!(Handoff::read(&path).unwrap_err().to_string().contains("is not one"));

        let next = handoff(dir.path(), 2);
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "final", "session_id": "other"}),
        );
        assert!(
            next.check_predecessor(|_, _| false)
                .unwrap_err()
                .to_string()
                .contains("another session")
        );
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "final", "session_socket": "/elsewhere.sock"}),
        );
        assert!(
            next.check_predecessor(|_, _| false)
                .unwrap_err()
                .to_string()
                .contains("another session socket")
        );
        manifest(dir.path(), serde_json::json!({"pid": 0, "state": "final"}));
        assert!(
            next.check_predecessor(|_, _| false)
                .unwrap_err()
                .to_string()
                .contains("no process")
        );

        // The socket path may hold a socket or nothing, never a file; the
        // recording a regular file or nothing, never a link.
        manifest(dir.path(), serde_json::json!({"pid": 7, "state": "final"}));
        std::fs::write(&next.session_socket, b"precious").unwrap();
        assert!(
            next.check_predecessor(|_, _| false)
                .unwrap_err()
                .to_string()
                .contains("not a socket")
        );
        std::fs::remove_file(&next.session_socket).unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"x").unwrap();
        std::os::unix::fs::symlink(&target, next.recording.as_ref().unwrap()).unwrap();
        assert!(
            next.check_predecessor(|_, _| false)
                .unwrap_err()
                .to_string()
                .contains("not a regular file")
        );
    }

    #[test]
    fn a_generation_is_claimed_once_and_a_dead_claimant_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let claim = dir.path().join("s1.2.claim");
        Handoff::claim(&claim, 100, |_| true).unwrap();
        assert!(matches!(
            Handoff::claim(&claim, 200, |pid| pid == 100),
            Err(HandoffError::AlreadyAdopted(_))
        ));
        Handoff::claim(&claim, 200, |_| false).unwrap();
        assert_eq!(std::fs::read_to_string(&claim).unwrap(), "200");
    }

    /// A predecessor is a process, not a number: the manifest's pid with its
    /// start time. The same pid started at another time is some other process,
    /// so the runner is gone and the successor may start.
    #[test]
    fn a_reused_pid_is_not_the_predecessor() {
        let dir = tempfile::tempdir().unwrap();
        let next = handoff(dir.path(), 2);
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "process_start_ticks": 1000}),
        );
        // The process now at pid 7 started at tick 1000: the runner itself.
        let runner_itself = |pid: u32, ticks: Option<u64>| pid == 7 && ticks == Some(1000);
        assert!(matches!(
            next.check_predecessor(runner_itself),
            Err(HandoffError::PredecessorRunning(_))
        ));
        // Pid 7 now belongs to a process that started at tick 5000.
        let someone_else = |pid: u32, ticks: Option<u64>| pid == 7 && ticks == Some(5000);
        assert!(next.check_predecessor(someone_else).is_ok());
        // A manifest without a start time falls back to the pid alone.
        manifest(dir.path(), serde_json::json!({"pid": 7}));
        assert!(matches!(
            next.check_predecessor(|pid, ticks| pid == 7 && ticks.is_none()),
            Err(HandoffError::PredecessorRunning(_))
        ));
    }

    /// The recorder settings travel in the file; a file written before they
    /// existed reads as the defaults.
    #[test]
    fn the_recorder_settings_round_trip_and_default_when_absent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("handoff.json");
        let written = handoff(dir.path(), 2);
        written.write(&path).unwrap();
        let read = Handoff::read(&path).unwrap();
        assert!(read.recorder.passthrough && read.recorder.headless);
        assert_eq!(
            read.recorder.task_manager_socket.as_deref(),
            Some("/run/tm.sock")
        );

        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        value.as_object_mut().unwrap().remove("recorder");
        std::fs::remove_file(&path).unwrap();
        crate::agent_record::write_owner_only(&path, value.to_string().as_bytes()).unwrap();
        assert_eq!(
            Handoff::read(&path).unwrap().recorder,
            RecorderLaunch::default()
        );
    }

    #[test]
    fn the_hand_off_file_is_named_by_the_encoded_session_id() {
        assert_eq!(handoff_file_name("s1"), "s1.handoff.json");
        assert_eq!(handoff_file_name("a/b"), "a%2Fb.handoff.json");
    }

    /// The old runner's last word: `final`, with the frame sequence the next
    /// generation continues from, and nothing else of the manifest lost.
    #[cfg(unix)]
    #[test]
    fn the_final_manifest_keeps_the_runners_fields_and_adds_the_sequence() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "running", "session_id": "s1", "runner_generation": 1}),
        );
        let path = dir.path().join("s1.json");
        finalize_manifest(&path, Some(41), 1234).unwrap();
        let read = read_predecessor(&path).unwrap();
        assert!(read.is_final());
        assert_eq!(read.last_emitted_frame_seq, Some(41));
        assert_eq!((read.pid, read.runner_generation), (7, 1));
        assert_eq!(read.session_id.as_deref(), Some("s1"));
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["ended_at_unix_ms"], 1234);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // A runner that knows no sequence leaves the field out.
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "running"}),
        );
        finalize_manifest(&path, None, 5).unwrap();
        assert_eq!(
            read_predecessor(&path).unwrap().last_emitted_frame_seq,
            None
        );
        // A manifest that is not there cannot be finalized.
        assert!(finalize_manifest(&dir.path().join("none.json"), None, 5).is_err());
    }

    /// `resumed` is the new runner's confirmation: only a running manifest
    /// moves to it, and the state is readable by the watcher.
    #[test]
    fn a_running_manifest_moves_to_resumed_and_nothing_else_does() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s1.json");
        assert_eq!(manifest_state(&path), None, "no file, no state");
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "running"}),
        );
        assert_eq!(manifest_state(&path).as_deref(), Some("running"));
        mark_manifest_resumed(&path, 99).unwrap();
        assert_eq!(manifest_state(&path).as_deref(), Some("resumed"));
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            (value["pid"].as_u64(), value["resumed_at_unix_ms"].as_u64()),
            (Some(7), Some(99))
        );

        manifest(dir.path(), serde_json::json!({"pid": 7, "state": "final"}));
        assert!(
            mark_manifest_resumed(&path, 99).is_err(),
            "a final manifest is not resumed"
        );
        assert_eq!(manifest_state(&path).as_deref(), Some("final"));
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(manifest_state(&path), None);
    }
}
