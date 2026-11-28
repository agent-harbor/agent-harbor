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
    /// `process_alive` tells whether a pid still runs.
    pub fn check_predecessor(
        &self,
        process_alive: impl Fn(u32) -> bool,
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
        if manifest.runner_generation + 1 != self.runner_generation {
            return Err(HandoffError::WrongGeneration(format!(
                "this runner is generation {}, its predecessor's manifest {} is generation {}",
                self.runner_generation,
                path.display(),
                manifest.runner_generation
            )));
        }
        if !manifest.is_final() && process_alive(manifest.pid) {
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

/// The manifest at `path`, read like a hand-off file's input is: no link
/// followed, a regular file, bounded.
fn read_predecessor(path: &Path) -> Result<PredecessorManifest, HandoffError> {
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
            next.check_predecessor(|_| true).is_ok(),
            "final: alive or not"
        );

        manifest(dir.path(), serde_json::json!({"pid": 7}));
        assert!(
            matches!(
                next.check_predecessor(|_| true),
                Err(HandoffError::PredecessorRunning(_))
            ),
            "alive and not final"
        );
        assert!(
            next.check_predecessor(|_| false).is_ok(),
            "died mid-upgrade"
        );

        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "final", "runner_generation": 2}),
        );
        assert!(matches!(
            next.check_predecessor(|_| false),
            Err(HandoffError::WrongGeneration(_))
        ));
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
            next.check_predecessor(|_| false)
                .unwrap_err()
                .to_string()
                .contains("another session")
        );
        manifest(
            dir.path(),
            serde_json::json!({"pid": 7, "state": "final", "session_socket": "/elsewhere.sock"}),
        );
        assert!(
            next.check_predecessor(|_| false)
                .unwrap_err()
                .to_string()
                .contains("another session socket")
        );
        manifest(dir.path(), serde_json::json!({"pid": 0, "state": "final"}));
        assert!(
            next.check_predecessor(|_| false)
                .unwrap_err()
                .to_string()
                .contains("no process")
        );

        // The socket path may hold a socket or nothing, never a file; the
        // recording a regular file or nothing, never a link.
        manifest(dir.path(), serde_json::json!({"pid": 7, "state": "final"}));
        std::fs::write(&next.session_socket, b"precious").unwrap();
        assert!(
            next.check_predecessor(|_| false)
                .unwrap_err()
                .to_string()
                .contains("not a socket")
        );
        std::fs::remove_file(&next.session_socket).unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"x").unwrap();
        std::os::unix::fs::symlink(&target, next.recording.as_ref().unwrap()).unwrap();
        assert!(
            next.check_predecessor(|_| false)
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
}
