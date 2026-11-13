// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What a running session's agent runs, and whether a new launch would run
//! something else (`specs/Live-Upgrades.md` § Detecting a pending upgrade).
//!
//! The process that launches the agent writes an [`AgentRecord`] to the file
//! its runner names in [`AGENT_FILE_ENV`]: the executable it resolved through
//! the agents' one launch-resolution table
//! ([`crate::binary_resolver::launch_resolution`]), that file's identity, and
//! the inputs it resolved from. A daemon later reads the record and asks the
//! same table, fed those inputs, what a new launch resolves now
//! ([`AgentRecord::pending`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use ah_domain_types::AgentSoftware;
use serde::{Deserialize, Serialize};

use crate::binary_resolver::{LaunchResolution, launch_resolution, resolve_launch_executable};

/// The environment variable a runner sets in its child's environment: the
/// path the agent record is written to.
pub const AGENT_FILE_ENV: &str = "AH_RUNNER_AGENT_FILE";

/// The environment variable that tells a launch its executable is **pinned**
/// through the agent's launch override (a rollback runs the previous
/// executable, `specs/Live-Upgrades.md` § Failure and rollback): its value is
/// what the override held before the pin, empty when it was not set. The
/// launch then records the pinned file as what runs and the original as the
/// input a new launch resolves from, so the session's pending-upgrade check
/// still sees a newer executable than the one it was rolled back to.
pub const AGENT_PIN_ORIGINAL_ENV: &str = "AH_RUNNER_AGENT_PIN_ORIGINAL";

/// The identity of an executable file: what tells an install that overwrote
/// the same path (`npm i -g` behind a stable `cli.js`, `cargo install`) from
/// the file a session started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIdentity {
    pub size: u64,
    /// Modification time, nanoseconds since the Unix epoch.
    pub modified_unix_nanos: Option<u128>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inode: Option<u64>,
}

impl FileIdentity {
    /// The identity of the file at `path` (links followed).
    pub fn of(path: &Path) -> std::io::Result<Self> {
        let metadata = std::fs::metadata(path)?;
        let modified_unix_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|elapsed| elapsed.as_nanos());
        #[cfg(unix)]
        let (device, inode) = {
            use std::os::unix::fs::MetadataExt;
            (Some(metadata.dev()), Some(metadata.ino()))
        };
        #[cfg(not(unix))]
        let (device, inode) = (None, None);
        Ok(Self {
            size: metadata.len(),
            modified_unix_nanos,
            device,
            inode,
        })
    }
}

impl FileIdentity {
    /// Whether `now`, the identity of `canonical` (the recorded canonical
    /// path), is still the recorded file. A Nix store path never changes in
    /// place, so it is, whatever deduplicating the store with hard links
    /// (the store's own deduplication) does to its inode; elsewhere every recorded
    /// field must match, the inode included: an npm package keeps a fixed
    /// modification time, so a reinstall of the same size changes only that.
    pub fn same_file(&self, canonical: &Path, now: &FileIdentity) -> bool {
        canonical.starts_with("/nix/store") || self == now
    }
}

/// Write `bytes` to `path`, readable by the owner only, replacing what was
/// there in one step: through a fresh, exclusively created temporary file in
/// the same directory, which a link planted in a shared directory cannot
/// redirect, and two writers cannot interleave in.
pub fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;

    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Create `dir` (and its parents) readable by the owner only, and refuse a
/// directory another user owns: the runners directory may fall back to a
/// shared `/tmp`.
pub fn create_owner_only_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        // The directory and its parent, as they are (no link followed): both
        // this user's, and the parent writable by no one else, so neither can
        // be swapped for another directory after this check.
        let owned = |path: &Path| -> std::io::Result<std::fs::Metadata> {
            let metadata = std::fs::symlink_metadata(path)?;
            if !metadata.is_dir() || metadata.uid() != uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("{} is not a directory of this user", path.display()),
                ));
            }
            Ok(metadata)
        };
        if let Some(parent) = dir.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            if owned(parent)?.permissions().mode() & 0o022 != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("{} is writable by other users", parent.display()),
                ));
            }
        }
        if owned(dir)?.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir)
    }
}

/// What a launch resolved the agent from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedResolution {
    pub override_env_var: String,
    /// The override's value, when it was set.
    pub override_value: Option<String>,
    /// The real user home whose preferred directories were searched.
    pub home: Option<PathBuf>,
    pub path: Option<String>,
}

/// The inputs of a launch's resolution, as the agent's environment has them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolutionInputs {
    pub override_value: Option<OsString>,
    pub home: Option<PathBuf>,
    pub path: Option<OsString>,
}

impl ResolutionInputs {
    /// This process's own environment, as a launch from it resolves.
    pub fn of_process(resolution: &LaunchResolution) -> Self {
        Self {
            override_value: std::env::var_os(resolution.override_env_var),
            home: ah_core::resolve_real_user_home(),
            path: std::env::var_os("PATH"),
        }
    }
}

/// The agent file (`{session_id}.agent.json` in the runners directory).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecord {
    /// The agent's command name (`claude`, `codex`, `agy`, …).
    pub software: String,
    pub executable: PathBuf,
    pub canonical_executable: PathBuf,
    pub identity: FileIdentity,
    /// The version the launcher detected; absent when it detected none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub resolution: RecordedResolution,
}

/// What a new launch of a recorded agent would run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewLaunch {
    /// The same file the session runs.
    Same,
    /// Another file (or the same path, rewritten): an upgrade is pending.
    Changed { executable: PathBuf },
    /// Nothing resolves (the agent was uninstalled): not an upgrade.
    NotInstalled,
    /// The record names an agent this build has no launch resolution for.
    Unknown,
}

impl AgentRecord {
    /// The record of a launch of `agent` from `inputs`, or `None` when the
    /// agent has no local executable or nothing resolves.
    pub fn resolve(
        agent: AgentSoftware,
        inputs: ResolutionInputs,
        version: Option<String>,
    ) -> Option<Self> {
        Self::resolve_spawned(agent, inputs, None, version)
    }

    /// [`Self::resolve`], recording `spawned` as what runs when it is given:
    /// a runner that spawns the agent itself runs the command it was handed,
    /// which may be a pinned path no new launch would resolve. `inputs` stay
    /// what a new launch resolves from.
    pub fn resolve_spawned(
        agent: AgentSoftware,
        inputs: ResolutionInputs,
        spawned: Option<&Path>,
        version: Option<String>,
    ) -> Option<Self> {
        let resolution = launch_resolution(agent)?;
        let executable = match spawned {
            Some(spawned) => spawned.to_path_buf(),
            None => resolve_launch_executable(
                &resolution,
                inputs.override_value.clone(),
                inputs.home.clone(),
                inputs.path.clone(),
            )?,
        };
        let canonical_executable = executable.canonicalize().ok()?;
        let identity = FileIdentity::of(&canonical_executable).ok()?;
        let lossy = |value: &OsString| value.to_string_lossy().into_owned();
        Some(Self {
            software: agent.cli_arg().to_string(),
            executable,
            canonical_executable,
            identity,
            version: version.map(|version| version.trim().to_string()).filter(|v| !v.is_empty()),
            resolution: RecordedResolution {
                override_env_var: resolution.override_env_var.to_string(),
                override_value: inputs.override_value.as_ref().map(lossy),
                home: inputs.home,
                path: inputs.path.as_ref().map(lossy),
            },
        })
    }

    /// Whether a new launch, resolved from the recorded inputs now, would run
    /// the recorded file.
    pub fn new_launch(&self) -> NewLaunch {
        match self.new_launch_executable() {
            Some(resolved) => self.compare_new_launch(resolved),
            None => NewLaunch::Unknown,
        }
    }

    /// What a new launch from the recorded inputs resolves now (`Some(None)`:
    /// nothing), or `None` for an agent this build has no launch resolution
    /// for. Records with the same `software` and `resolution` resolve alike,
    /// so a caller checking many sessions may resolve once per distinct pair
    /// (Codex's resolution runs every `codex` on `PATH`).
    pub fn new_launch_executable(&self) -> Option<Option<PathBuf>> {
        let agent = self.software.parse::<AgentSoftware>().ok()?;
        let resolution = launch_resolution(agent)?;
        Some(resolve_launch_executable(
            &resolution,
            self.resolution.override_value.clone().map(OsString::from),
            self.resolution.home.clone(),
            self.resolution.path.clone().map(OsString::from),
        ))
    }

    /// [`Self::new_launch`] without executing anything the record names or
    /// its inputs find: the daemon's recheck (`specs/Live-Upgrades.md`
    /// § Detecting a pending upgrade, the security requirement). Codex is
    /// compared against the first `codex` on the recorded `PATH`, not the
    /// newest of several, and the recorded file still being one of them,
    /// unchanged, is no upgrade (so a newer one installed elsewhere on
    /// `PATH` is missed; only the ranked resolution sees it).
    pub fn new_launch_without_running(&self) -> NewLaunch {
        let Some(agent) = self.software.parse::<AgentSoftware>().ok() else {
            return NewLaunch::Unknown;
        };
        let Some(resolution) = launch_resolution(agent) else {
            return NewLaunch::Unknown;
        };
        let path = self.resolution.path.clone().map(OsString::from);
        let resolved = crate::binary_resolver::resolve_launch_executable_without_running(
            &resolution,
            self.resolution.override_value.clone().map(OsString::from),
            self.resolution.home.clone(),
            path.clone(),
        );
        let new_launch = self.compare_new_launch(resolved.clone());
        // Codex's launch picks the newest of the `codex` on `PATH` by running
        // them, which this check may not do, so the first on `PATH` need not
        // be what a launch runs. When the new resolution is such a `PATH`
        // candidate, the session's file still being one of them, unchanged,
        // is no upgrade; a preferred directory or the override still decides
        // alone, as it does for a launch.
        if matches!(new_launch, NewLaunch::Changed { .. })
            && crate::binary_resolver::ranks_path_candidates_by_running(&resolution)
        {
            let candidates =
                crate::binary_resolver::path_candidates_without_running(&resolution, path);
            let from_path = resolved.as_ref().is_some_and(|resolved| candidates.contains(resolved));
            let recorded_still_there = candidates.iter().any(|candidate| {
                candidate.canonicalize().is_ok_and(|canonical| {
                    canonical == self.canonical_executable
                        && FileIdentity::of(&canonical)
                            .is_ok_and(|identity| self.identity.same_file(&canonical, &identity))
                })
            });
            if from_path && recorded_still_there {
                return NewLaunch::Same;
            }
        }
        new_launch
    }

    /// Whether `resolved`, what a new launch resolves now
    /// ([`Self::new_launch_executable`]), is the recorded file.
    pub fn compare_new_launch(&self, resolved: Option<PathBuf>) -> NewLaunch {
        let Some(executable) = resolved else {
            return NewLaunch::NotInstalled;
        };
        let Ok(canonical) = executable.canonicalize() else {
            return NewLaunch::NotInstalled;
        };
        let same_file = canonical == self.canonical_executable
            && FileIdentity::of(&canonical)
                .is_ok_and(|identity| self.identity.same_file(&canonical, &identity));
        if same_file {
            NewLaunch::Same
        } else {
            NewLaunch::Changed { executable }
        }
    }

    /// Write the record to `path`, readable by the owner only, replacing what
    /// was there in one step.
    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        write_owner_only(path, &bytes)
    }

    /// The record at `path`.
    ///
    /// The file is the agent's to write, so what is there is not trusted to
    /// be a record: no link is followed, it is opened without blocking (a
    /// FIFO put in its place cannot stall the reader), it must be a regular
    /// file, and at most [`MAX_RECORD_BYTES`] of it are read.
    pub fn read(path: &Path) -> std::io::Result<Self> {
        use std::io::Read;

        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is not a regular file", path.display()),
            ));
        }
        if metadata.len() > MAX_RECORD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is larger than an agent record", path.display()),
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_RECORD_BYTES).read_to_end(&mut bytes)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
    }
}

/// For the process that launches `agent`: when its runner named an agent
/// file ([`AGENT_FILE_ENV`]) that no launch has claimed yet, record what this
/// launch resolves from this process's environment.
///
/// The runner creates the file empty ([`create_claim`]), and the first launch
/// in its process tree that finds it so writes it: the inner `ah <agent>` the
/// runner starts (directly, or through its command supervisor). The agent
/// and everything it starts inherit the variable, but find the file written,
/// so a nested `ah` launch inside the session, or a re-run inside a local
/// sandbox, never overwrites the session's record. A launch that resolves
/// nothing still claims the file, with a record no reader takes for one.
///
/// Best effort: a launch never fails because its record could not be
/// written; the session then has no pending upgrade.
pub fn record_this_launch(agent: AgentSoftware, version: Option<String>) {
    let Some(path) = std::env::var_os(AGENT_FILE_ENV).filter(|value| !value.is_empty()) else {
        return;
    };
    let path = PathBuf::from(path);
    if !is_unclaimed(&path) {
        return;
    }
    let record = launch_resolution(agent).and_then(|resolution| {
        let mut inputs = ResolutionInputs::of_process(&resolution);
        match std::env::var_os(AGENT_PIN_ORIGINAL_ENV) {
            // Pinned: what runs is what the override names; a new launch would
            // resolve from what the override held before.
            Some(original) => {
                let pinned = inputs.override_value.take();
                inputs.override_value = Some(original).filter(|value| !value.is_empty());
                AgentRecord::resolve_spawned(
                    agent,
                    inputs,
                    pinned.as_deref().map(Path::new),
                    version,
                )
            }
            None => AgentRecord::resolve(agent, inputs, version),
        }
    });
    let bytes = match &record {
        Some(record) => serde_json::to_vec_pretty(record).map_err(std::io::Error::other),
        None => {
            tracing::debug!(
                agent = agent.cli_arg(),
                "no local executable to record for this launch"
            );
            Ok(UNRESOLVED_CLAIM.to_vec())
        }
    };
    if let Err(error) = bytes.and_then(|bytes| write_owner_only(&path, &bytes)) {
        tracing::warn!(
            path = %path.display(),
            %error,
            "could not write this launch's agent record; the session will show no pending upgrade"
        );
    }
}

/// The largest agent record [`AgentRecord::read`] reads: far above any real
/// one (paths, and a `PATH`), and small enough that a file grown in its place
/// costs nothing.
pub const MAX_RECORD_BYTES: u64 = 64 * 1024;

/// What a launch that resolved no local executable writes to claim the
/// file: valid JSON that is not an [`AgentRecord`].
const UNRESOLVED_CLAIM: &[u8] = b"{}\n";

/// Close the claim at `path` without a record, when it is still open: what a
/// runner that spawns something other than `ah` writes when it records
/// nothing, and what a launch that records nothing (an agent in a
/// devcontainer or VM) writes, so that no later launch under it claims the
/// session's file.
pub fn close_claim(path: &Path) -> std::io::Result<()> {
    if is_unclaimed(path) {
        write_owner_only(path, UNRESOLVED_CLAIM)?;
    }
    Ok(())
}

/// [`close_claim`] of the agent file this process's runner named, if any:
/// for a launch that records nothing.
pub fn decline_this_launch() {
    let Some(path) = std::env::var_os(AGENT_FILE_ENV).filter(|value| !value.is_empty()) else {
        return;
    };
    let path = PathBuf::from(path);
    if let Err(error) = close_claim(&path) {
        tracing::warn!(path = %path.display(), %error, "could not close the agent file");
    }
}

/// Create `path` empty, for the first launch to claim
/// ([`record_this_launch`]). The runner calls this before it starts anything.
pub fn create_claim(path: &Path) -> std::io::Result<()> {
    write_owner_only(path, b"")
}

/// Whether `path` is an agent file no launch has written yet: it exists and
/// is empty.
fn is_unclaimed(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn stub(path: &Path, body: &str) {
        ah_test_process_tree::write_executable(path, body).expect("stub executable");
    }

    fn inputs(home: &Path, path: &Path) -> ResolutionInputs {
        ResolutionInputs {
            override_value: None,
            home: Some(home.to_path_buf()),
            path: Some(path.as_os_str().to_os_string()),
        }
    }

    /// The record names the canonical file behind a profile link, and a new
    /// launch from the same inputs runs the same file.
    #[test]
    fn a_record_resolves_through_links_and_matches_itself() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = dir.path().join("profile-bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let store = dir.path().join("store-claude-a");
        stub(&store, "#!/bin/sh\n");
        std::os::unix::fs::symlink(&store, bin.join("claude")).unwrap();

        let record = AgentRecord::resolve(
            AgentSoftware::Claude,
            inputs(&home, &bin),
            Some(" 2.1.312 ".to_string()),
        )
        .expect("a record");
        assert_eq!(record.software, "claude");
        assert_eq!(record.executable, bin.join("claude"));
        assert_eq!(record.canonical_executable, store.canonicalize().unwrap());
        assert_eq!(record.version.as_deref(), Some("2.1.312"));
        assert_eq!(record.resolution.override_env_var, "AH_CLAUDE_BINARY");
        assert_eq!(record.new_launch(), NewLaunch::Same);

        let file = dir.path().join("s.agent.json");
        record.write(&file).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(AgentRecord::read(&file).unwrap(), record);
    }

    /// A profile switch (the link now names another file), an install that
    /// rewrote the same file, and an uninstall each read as what they are.
    #[test]
    fn a_new_launch_tells_a_switch_an_in_place_install_and_an_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = dir.path().join("profile-bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let old = dir.path().join("store-claude-a");
        stub(&old, "#!/bin/sh\n");
        let link = bin.join("claude");
        std::os::unix::fs::symlink(&old, &link).unwrap();
        let record =
            AgentRecord::resolve(AgentSoftware::Claude, inputs(&home, &bin), None).unwrap();

        let new = dir.path().join("store-claude-b");
        stub(&new, "#!/bin/sh\n");
        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&new, &link).unwrap();
        assert_eq!(
            record.new_launch(),
            NewLaunch::Changed {
                executable: link.clone()
            }
        );

        std::fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&old, &link).unwrap();
        assert_eq!(record.new_launch(), NewLaunch::Same);
        // Rewritten in place: same path, another file.
        std::fs::remove_file(&old).unwrap();
        stub(&old, "#!/bin/sh\n# a newer build\n");
        assert_eq!(
            record.new_launch(),
            NewLaunch::Changed {
                executable: link.clone()
            }
        );

        std::fs::remove_file(&link).unwrap();
        assert_eq!(record.new_launch(), NewLaunch::NotInstalled);
    }

    /// The first launch that finds the runner's claim empty records itself;
    /// a launch under it (the agent's own `ah`, a sandbox re-run) finds the
    /// file written and leaves it; with no file named, or none created,
    /// nothing is written.
    #[test]
    #[serial_test::serial(env)]
    fn the_first_launch_claims_the_record() {
        use crate::test_support::EnvVarGuard;

        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("claude-pinned");
        stub(&agent, "#!/bin/sh\n");
        let other = dir.path().join("claude-nested");
        stub(&other, "#!/bin/sh\n# another\n");
        let file = dir.path().join("s.agent.json");
        let _override = EnvVarGuard::set("AH_CLAUDE_BINARY", agent.to_str().unwrap());

        let _unset = EnvVarGuard::remove(AGENT_FILE_ENV);
        record_this_launch(AgentSoftware::Claude, None);
        assert!(!file.exists(), "no file named, nothing written");

        let _named = EnvVarGuard::set(AGENT_FILE_ENV, file.to_str().unwrap());
        record_this_launch(AgentSoftware::Claude, None);
        assert!(!file.exists(), "no claim created, nothing written");

        create_claim(&file).unwrap();
        record_this_launch(AgentSoftware::Claude, None);
        let record = AgentRecord::read(&file).expect("the launch recorded itself");
        assert_eq!(record.executable, agent);
        assert_eq!(record.resolution.override_value.as_deref(), agent.to_str());
        assert_eq!(record.new_launch(), NewLaunch::Same);

        {
            let _nested = EnvVarGuard::set("AH_CLAUDE_BINARY", other.to_str().unwrap());
            record_this_launch(AgentSoftware::Claude, None);
        }
        assert_eq!(
            AgentRecord::read(&file).unwrap(),
            record,
            "a nested launch leaves the claimed record"
        );

        // A launch that resolves nothing still claims the file, with a
        // record no reader takes for one.
        create_claim(&file).unwrap();
        record_this_launch(AgentSoftware::CloudCodex, None);
        assert!(std::fs::metadata(&file).unwrap().len() > 0);
        assert!(AgentRecord::read(&file).is_err());
        record_this_launch(AgentSoftware::Claude, None);
        assert!(AgentRecord::read(&file).is_err(), "claimed once");
    }

    /// A rollback pins the previous executable through the launch override and
    /// names the override it hides: the launch records the pinned file as what
    /// runs, and the hidden input as what a new launch resolves from, so the
    /// session still sees a newer executable as pending.
    #[test]
    fn a_pinned_launch_records_the_pin_as_what_runs_and_the_original_as_the_input() {
        use crate::test_support::EnvVarGuard;
        let dir = tempfile::tempdir().unwrap();
        let previous = dir.path().join("claude-previous");
        stub(&previous, "#!/bin/sh\n");
        let newer = dir.path().join("claude-newer");
        stub(&newer, "#!/bin/sh\n# newer\n");
        let file = dir.path().join("s.agent.json");
        let _pin = EnvVarGuard::set("AH_CLAUDE_BINARY", previous.to_str().unwrap());
        let _original = EnvVarGuard::set(AGENT_PIN_ORIGINAL_ENV, newer.to_str().unwrap());
        let _named = EnvVarGuard::set(AGENT_FILE_ENV, file.to_str().unwrap());
        create_claim(&file).unwrap();
        record_this_launch(AgentSoftware::Claude, None);
        let record = AgentRecord::read(&file).expect("the pinned launch recorded itself");
        assert_eq!(record.executable, previous, "what runs is the pin");
        assert_eq!(
            record.resolution.override_value.as_deref(),
            newer.to_str(),
            "a new launch resolves from what the pin hid"
        );
        assert_eq!(
            record.new_launch(),
            NewLaunch::Changed {
                executable: newer.clone()
            },
            "so the newer executable is still pending"
        );

        // An empty original is a launch override that was not set.
        let _unset = EnvVarGuard::set(AGENT_PIN_ORIGINAL_ENV, "");
        create_claim(&file).unwrap();
        record_this_launch(AgentSoftware::Claude, None);
        let record = AgentRecord::read(&file).unwrap();
        assert_eq!(record.executable, previous);
        assert_eq!(record.resolution.override_value, None);
    }

    /// A store deduplicated with hard links keeps a Nix path the same file;
    /// elsewhere a changed inode (a reinstall keeping size and modification
    /// time, as npm packages do) is another file.
    #[test]
    fn only_a_nix_store_path_survives_a_new_inode() {
        let recorded = FileIdentity {
            size: 10,
            modified_unix_nanos: Some(1),
            device: Some(1),
            inode: Some(100),
        };
        let relinked = FileIdentity {
            inode: Some(200),
            ..recorded.clone()
        };
        assert!(recorded.same_file(Path::new("/home/u/.local/bin/claude"), &recorded));
        assert!(!recorded.same_file(Path::new("/home/u/.local/bin/claude"), &relinked));
        assert!(recorded.same_file(Path::new("/nix/store/abc-claude/bin/claude"), &relinked));
    }

    /// The daemon's recheck runs nothing a record names
    /// (`specs/Live-Upgrades.md` § Detecting a pending upgrade, the security
    /// requirement). Every executable the records name, on `PATH` or as an
    /// override, leaves a mark when run, and no recheck leaves one:
    ///
    /// - Codex's recorded file still among the `codex` on `PATH`, unchanged,
    ///   is no upgrade, whichever is first; rewritten, it is one, against the
    ///   first on `PATH`;
    /// - an override (Claude's, and Antigravity's taken as written) rewritten
    ///   in place is an upgrade.
    ///
    /// Codex's ranked resolution (an explicit `ah upgrade status`) does run
    /// the candidates, so the marks would have shown a recheck that did.
    #[test]
    fn the_recheck_never_runs_what_the_record_names() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let mark = dir.path().join("ran");
        let marking = format!(
            "#!/bin/sh\necho \"$0\" >> '{}'\necho 'codex-cli 0.1.0'\n",
            mark.display()
        );
        let rewritten = format!("{marking}# rewritten\n");
        let inputs = |override_value: Option<&Path>, path: Option<OsString>| ResolutionInputs {
            override_value: override_value.map(|value| value.as_os_str().to_os_string()),
            home: Some(home.clone()),
            path,
        };

        let first = dir.path().join("first");
        let second = dir.path().join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        stub(&first.join("codex"), &marking);
        stub(&second.join("codex"), &marking);
        let path = std::env::join_paths([&first, &second]).unwrap();
        let codex = AgentRecord::resolve_spawned(
            AgentSoftware::Codex,
            inputs(None, Some(path.clone())),
            Some(&second.join("codex")),
            None,
        )
        .expect("a record of the second codex");
        assert_eq!(codex.new_launch_without_running(), NewLaunch::Same);
        std::fs::remove_file(second.join("codex")).unwrap();
        stub(&second.join("codex"), &rewritten);
        assert_eq!(
            codex.new_launch_without_running(),
            NewLaunch::Changed {
                executable: first.join("codex")
            }
        );

        let pinned = dir.path().join("claude-pinned");
        stub(&pinned, &marking);
        let claude = AgentRecord::resolve(
            AgentSoftware::Claude,
            inputs(Some(&pinned), Some(path.clone())),
            None,
        )
        .unwrap();
        assert_eq!(claude.new_launch_without_running(), NewLaunch::Same);
        std::fs::remove_file(&pinned).unwrap();
        stub(&pinned, &rewritten);
        assert_eq!(
            claude.new_launch_without_running(),
            NewLaunch::Changed {
                executable: pinned.clone()
            }
        );

        let agy = dir.path().join("agy-pinned");
        stub(&agy, &marking);
        let antigravity = AgentRecord::resolve(
            AgentSoftware::AntiGravity,
            inputs(Some(&agy), Some(path.clone())),
            None,
        )
        .unwrap();
        std::fs::remove_file(&agy).unwrap();
        stub(&agy, &rewritten);
        assert_eq!(
            antigravity.new_launch_without_running(),
            NewLaunch::Changed { executable: agy }
        );
        assert!(!mark.exists(), "no recheck ran anything");

        let _ = codex.new_launch();
        assert!(mark.exists(), "the ranked resolution runs the candidates");
    }

    /// What an agent puts where its record goes cannot stall or flood the
    /// reader: a FIFO (no writer ever comes), a link (to `/dev/zero`, say)
    /// and a file larger than any record are refused at once.
    #[test]
    fn a_planted_agent_file_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("fifo.agent.json");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: `c_path` is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        assert!(AgentRecord::read(&fifo).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));

        let link = dir.path().join("link.agent.json");
        std::os::unix::fs::symlink("/dev/zero", &link).unwrap();
        assert!(AgentRecord::read(&link).is_err());

        let big = dir.path().join("big.agent.json");
        std::fs::write(&big, vec![b' '; (MAX_RECORD_BYTES + 1) as usize]).unwrap();
        assert!(AgentRecord::read(&big).is_err());
    }

    /// An agent without a local executable has no record.
    #[test]
    fn a_cloud_agent_has_no_record() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            AgentRecord::resolve(
                AgentSoftware::CloudCodex,
                inputs(dir.path(), dir.path()),
                None
            ),
            None
        );
    }
}
