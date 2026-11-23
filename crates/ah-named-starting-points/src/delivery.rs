// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delivering a prepared starting point to a target that offers no reusable
//! images (`specs/Named-Starting-Points.md` § "Transport without images";
//! campaign milestone NSP7, serving NSP-AREQ7).
//!
//! A **target** (a local VM, a cloud instance launched from a plain base
//! image, …) declares whether it offers reusable images
//! ([`TargetDeclaration`]). [`choose_delivery`] turns the declaration into
//! the delivery path: a target that offers images gets the image path (the
//! starting point's layers), one that offers none gets the **bundle path**,
//! and a target that declares nothing is refused, because guessing would
//! either launch an image the target cannot hold or ship gigabytes to one
//! that has the image already.
//!
//! On the bundle path the session's starting point (the contracted closure's
//! repositories, the software their build needs and the session's cache
//! artifact) travels as one bundle written by the backend's own `export`
//! (schema revision 3, `delivery`), so Agent Harbor never interprets what is
//! in it (NSP-AREQ4):
//!
//! 1. [`export_delivery`] asks the session's backend for a delivery bundle of
//!    the session's artifact over the session's working tree.
//! 2. [`deliver`] verifies the bundle on the executor with the backend's
//!    `inspect` (its digest and the backend's own validity check, writing
//!    nothing), and checks that the bundle is the session's: its tenant, the
//!    backend identity and the artifacts. Then, on the target, it prepares
//!    the roots the manifest records (the backend's bundles may be
//!    path-locked: the target gets exactly those directories, or is
//!    refused), copies the bundle over, checks its digest again there (the
//!    copy is what is unpacked), unpacks it into a staging directory outside
//!    every root and runs the bundle's restore entry, which verifies what it
//!    restores (the backend's validity check, on the target) before it
//!    writes into a root.
//!
//! The target is reached through a [`TargetChannel`]: a shell that runs as
//! the target's administrator and a way to copy a file there.
//! [`SshTarget`] is one over SSH (a local VM, or any host reachable that
//! way); [`LocalTarget`] is this machine itself. A cloud adapter supplies
//! its own over its enrolled channel.

use crate::contraction::PreparedSession;
use crate::prepare::Publication;
use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::protocol::{
    BundleBackend, BundleManifest, BundleRoot, DELIVERY_SCHEMA_VERSION, DeliveryParams, ErrorCode,
    ExportParams, InspectParams, ProtocolError, RestoreEntry, RootRole,
};
use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What a target says about itself that decides how a starting point
/// reaches it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TargetDeclaration {
    /// The target's name, for diagnostics (a VM name, `aws-ec2/<region>`).
    pub name: String,
    /// Whether the target offers reusable images (it can boot an image built
    /// once and launched many times). `None`: the target declares nothing,
    /// and no starting point is delivered to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reusable_images: Option<bool>,
}

impl TargetDeclaration {
    /// A target that offers reusable images.
    pub fn with_images(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            reusable_images: Some(true),
        }
    }

    /// A target that offers none (a plain base system).
    pub fn without_images(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            reusable_images: Some(false),
        }
    }

    /// A target that declares nothing.
    pub fn undeclared(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            reusable_images: None,
        }
    }
}

/// How a starting point reaches a target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeliveryPath {
    /// The starting point's image (its layers) is launched on the target.
    Image,
    /// The starting point is exported as a bundle, delivered, verified and
    /// unpacked on the target.
    Bundle,
}

/// The delivery path that follows from a target's declaration: images when
/// it offers them, a bundle when it offers none. A target that declares
/// nothing is refused ([`DeliveryError::UndeclaredTarget`]).
pub fn choose_delivery(target: &TargetDeclaration) -> Result<DeliveryPath, DeliveryError> {
    match target.reusable_images {
        Some(true) => Ok(DeliveryPath::Image),
        Some(false) => Ok(DeliveryPath::Bundle),
        None => Err(DeliveryError::UndeclaredTarget {
            target: target.name.clone(),
        }),
    }
}

/// Why a delivery was refused or failed. Every refusal before the copy
/// leaves the target untouched.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// The target declares neither images nor their absence.
    #[error(
        "the target {target} does not declare whether it offers reusable images \
         (`reusable_images`), so neither an image nor a bundle is delivered to it"
    )]
    UndeclaredTarget {
        /// The target.
        target: String,
    },
    /// A bundle was asked for a target that offers images.
    #[error("the target {target} offers reusable images; it gets the image path, not a bundle")]
    TargetOffersImages {
        /// The target.
        target: String,
    },
    /// The session's backend cannot write a delivery bundle.
    #[error("the backend {backend} cannot deliver to a target without images: {reason}")]
    BackendCannotDeliver {
        /// The backend.
        backend: String,
        /// Why.
        reason: String,
    },
    /// The backend refused or failed.
    #[error("the backend's {operation} failed: {error}")]
    Backend {
        /// `export` or `inspect`.
        operation: &'static str,
        /// Its error.
        error: ProtocolError,
    },
    /// The bundle failed its digest or the backend's validity check
    /// (`bundle-invalid`), on the executor or on the target.
    #[error("the bundle is invalid: {reason}")]
    BundleInvalid {
        /// Why.
        reason: String,
    },
    /// The bundle is valid but not the session's (another tenant, another
    /// backend, other artifacts).
    #[error("the bundle is not this session's: {reason}")]
    ForeignBundle {
        /// What differs.
        reason: String,
    },
    /// The target cannot take the bundle (a missing command, a root it
    /// cannot create).
    #[error("the target {target} cannot take the bundle: {reason}")]
    TargetRefused {
        /// The target.
        target: String,
        /// Why.
        reason: String,
    },
    /// Reaching the target failed.
    #[error("the target {target}: {reason}")]
    Channel {
        /// The target.
        target: String,
        /// What failed.
        reason: String,
    },
    /// The bundle's restore entry refused or failed on the target.
    #[error("restoring the bundle on {target} failed (exit {status}): {output}")]
    RestoreFailed {
        /// The target.
        target: String,
        /// The entry's exit status.
        status: i32,
        /// The tail of its output.
        output: String,
    },
}

/// The starting point a session receives, as a delivery needs it: who it is
/// for, which backend serves it, which artifact the session gets, and the
/// session's working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionDelivery {
    /// The tenant the publication was prepared for.
    pub tenant: String,
    /// The publication's backend identity (`describe` when it was prepared).
    pub backend: BundleBackend,
    /// The publication's artifact: what the session would get without
    /// contraction. Never delivered to a contracted session.
    pub publication_artifact: String,
    /// The session's artifact (contracted, rebuilt or unchanged).
    pub session_artifact: String,
    /// The session's working tree (the contracted closure's checkouts).
    pub workspace_root: PathBuf,
}

impl SessionDelivery {
    /// The delivery of a session prepared by [`crate::prepare::Preparer`]
    /// from `publication` ([`crate::contraction::Preparer::start_session`]),
    /// whose working tree is `workspace_root`.
    pub fn for_session(
        publication: &Publication,
        session: &PreparedSession,
        workspace_root: impl Into<PathBuf>,
    ) -> Self {
        Self {
            tenant: publication.tenant.clone(),
            backend: BundleBackend {
                name: publication.backend.name.clone(),
                version: publication.backend.version.clone(),
                mode: publication.backend.mode,
            },
            publication_artifact: publication.artifact.clone(),
            session_artifact: session.artifact.identity.clone(),
            workspace_root: workspace_root.into(),
        }
    }

    /// The artifacts a delivery carries: the session's own artifact only. A
    /// contracted session's bundle therefore holds only the contracted
    /// closure's artifacts (NSP-AREQ6, NSP-AREQ7).
    pub fn artifacts(&self) -> Vec<String> {
        vec![self.session_artifact.clone()]
    }
}

/// A delivery bundle written by [`export_delivery`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryBundle {
    /// The bundle file on the executor.
    pub path: PathBuf,
    /// `sha256:<hex>` of its bytes, as `export` reported it.
    pub digest: String,
}

/// Ask `backend` for the delivery bundle of `delivery` at `destination`
/// (which must not exist).
pub fn export_delivery(
    backend: &dyn CacheBackend,
    delivery: &SessionDelivery,
    destination: &Path,
) -> Result<DeliveryBundle, DeliveryError> {
    let described = backend.describe().map_err(|error| DeliveryError::Backend {
        operation: "describe",
        error,
    })?;
    if described.schema_version < DELIVERY_SCHEMA_VERSION {
        return Err(DeliveryError::BackendCannotDeliver {
            backend: described.name,
            reason: format!(
                "it speaks cache backend schema revision {}, and delivery needs {DELIVERY_SCHEMA_VERSION}",
                described.schema_version
            ),
        });
    }
    let identity = BundleBackend {
        name: described.name.clone(),
        version: described.version.clone(),
        mode: described.mode,
    };
    if identity != delivery.backend {
        return Err(DeliveryError::ForeignBundle {
            reason: format!(
                "the session's starting point was prepared by {} and this backend is {}",
                describe_backend(&delivery.backend),
                describe_backend(&identity)
            ),
        });
    }
    let exported = backend
        .export(ExportParams {
            artifacts: delivery.artifacts(),
            destination: destination.display().to_string(),
            delivery: Some(DeliveryParams {
                workspace_root: delivery.workspace_root.display().to_string(),
            }),
        })
        .map_err(|error| match error.code {
            ErrorCode::DeliveryUnsupported => DeliveryError::BackendCannotDeliver {
                backend: described.name.clone(),
                reason: error.message,
            },
            _ => DeliveryError::Backend {
                operation: "export",
                error,
            },
        })?;
    Ok(DeliveryBundle {
        path: PathBuf::from(exported.bundle),
        digest: exported.digest,
    })
}

fn describe_backend(backend: &BundleBackend) -> String {
    format!("{} {} ({})", backend.name, backend.version, backend.mode)
}

/// The output of a script run on a target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetOutput {
    /// The exit status (`-1` when killed by a signal).
    pub status: i32,
    /// Its standard output.
    pub stdout: String,
    /// Its standard error.
    pub stderr: String,
}

/// How a delivery reaches a target.
pub trait TargetChannel {
    /// What the target declares.
    fn declaration(&self) -> &TargetDeclaration;
    /// The account that runs the session's builds on the target, when it is
    /// not the administrator the scripts run as. [`deliver`] then gives it the
    /// roots it prepares and runs the restore as it, so the session's builds
    /// own what they write to. `None` (the default): the roots and the
    /// restore are the administrator's.
    fn session_account(&self) -> Option<&str> {
        None
    }
    /// Run a bash script as the target's administrator (the restore writes
    /// software and roots outside any user's home) and return its output.
    /// `Err` only when the target could not be reached.
    fn run(&mut self, script: &str) -> Result<TargetOutput, DeliveryError>;
    /// Copy the local file `local` to the absolute path `remote` on the
    /// target (its parent exists), readable by the administrator.
    fn put(&mut self, local: &Path, remote: &str) -> Result<(), DeliveryError>;
    /// Create (or replace) the file `remote` on the target (its parent
    /// exists) holding `contents`, readable and writable by the
    /// administrator only: whatever `remote` named is removed first and the
    /// file is created new (exclusively, under `umask 077`), so a symbolic
    /// link left at that path is never followed. The contents travel
    /// on the channel's standard input, never on a command line, so a
    /// secret written this way (a session's enrollment payload) is never in
    /// any process's arguments.
    fn write(&mut self, contents: &[u8], remote: &str) -> Result<(), DeliveryError>;
}

/// The SHA-256 of the file `path` on the target, as `sha256:<hex>` (the form
/// [`ah_cache_algebra::digest::file_address`] gives on the executor), so a
/// copy is checked where it landed.
pub fn remote_sha256(target: &mut dyn TargetChannel, path: &str) -> Result<String, DeliveryError> {
    let digest = target.run(&format!(
        "set -euo pipefail\nsha256sum {} | cut -d' ' -f1\n",
        shell_quote(path)
    ))?;
    let hex = digest.stdout.trim();
    if digest.status != 0 || hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DeliveryError::Channel {
            target: target.declaration().name.clone(),
            reason: format!(
                "sha256sum {path} failed (exit {}): {}",
                digest.status,
                last_lines(&format!("{}{}", digest.stdout, digest.stderr), 5)
            ),
        });
    }
    Ok(format!("sha256:{hex}"))
}

/// A target reached over SSH: the user logs in with a key and has
/// passwordless `sudo` (a cloud image's default user, a VM's build user).
///
/// With a known-hosts file the host key is pinned: `ssh` reads no
/// configuration file (`-F /dev/null`), checks the key strictly against
/// that file alone (no global file, no host-key updates), under
/// `host_key_alias` when one is given (so the pin names the instance, not
/// whatever address it has), and offers only `key`.
#[derive(Clone, Debug)]
pub struct SshTarget {
    /// What the target declares.
    pub declaration: TargetDeclaration,
    /// Host name or address.
    pub host: String,
    /// Port.
    pub port: u16,
    /// User.
    pub user: String,
    /// The private key file.
    pub key: PathBuf,
    /// A known-hosts file to check the host key against; `None` accepts the
    /// key it is offered (a VM this program just booted on a loopback
    /// port).
    pub known_hosts: Option<PathBuf>,
    /// The name the pinned host key is recorded under in `known_hosts`
    /// (`HostKeyAlias`); `None` looks it up by host and port.
    pub host_key_alias: Option<String>,
    /// The account that runs the session's builds
    /// ([`TargetChannel::session_account`]); `None` keeps the roots the
    /// administrator's.
    pub session_account: Option<String>,
}

impl SshTarget {
    fn ssh(&self) -> Command {
        let mut command = Command::new("ssh");
        if self.known_hosts.is_some() {
            // Pinned: no configuration file can add a host, an identity or a
            // proxy (as `ah_remote_exec::pinned` does for a session's guest).
            command.args(["-F", "/dev/null"]);
        }
        command.args(["-i"]).arg(&self.key).args([
            "-p",
            &self.port.to_string(),
            "-o",
            "BatchMode=yes",
            "-o",
            "LogLevel=ERROR",
            "-o",
            "ConnectTimeout=10",
        ]);
        match &self.known_hosts {
            Some(file) => {
                command
                    .args(["-o", "StrictHostKeyChecking=yes", "-o"])
                    .arg(format!("UserKnownHostsFile={}", file.display()))
                    .args([
                        "-o",
                        "GlobalKnownHostsFile=/dev/null",
                        "-o",
                        "UpdateHostKeys=no",
                        "-o",
                        "IdentitiesOnly=yes",
                        "-o",
                        "IdentityAgent=none",
                    ]);
                if let Some(alias) = &self.host_key_alias {
                    command.arg("-o").arg(format!("HostKeyAlias={alias}"));
                }
            }
            None => {
                command.args([
                    "-o",
                    "StrictHostKeyChecking=no",
                    "-o",
                    "UserKnownHostsFile=/dev/null",
                ]);
            }
        }
        command.arg(format!("{}@{}", self.user, self.host));
        command
    }

    fn channel_error(&self, reason: impl Into<String>) -> DeliveryError {
        DeliveryError::Channel {
            target: self.declaration.name.clone(),
            reason: reason.into(),
        }
    }
}

impl TargetChannel for SshTarget {
    fn declaration(&self) -> &TargetDeclaration {
        &self.declaration
    }

    fn session_account(&self) -> Option<&str> {
        self.session_account.as_deref()
    }

    fn run(&mut self, script: &str) -> Result<TargetOutput, DeliveryError> {
        let mut command = self.ssh();
        command.arg("sudo -n bash -s");
        let output = run_with_stdin(&mut command, script.as_bytes())
            .map_err(|error| self.channel_error(format!("ssh: {error}")))?;
        // ssh reports its own failure to connect as 255.
        if output.status == 255 && output.stdout.is_empty() {
            return Err(self.channel_error(format!("ssh failed: {}", output.stderr.trim())));
        }
        Ok(output)
    }

    fn put(&mut self, local: &Path, remote: &str) -> Result<(), DeliveryError> {
        let file = std::fs::File::open(local)
            .map_err(|error| self.channel_error(format!("{}: {error}", local.display())))?;
        let output = self
            .cat_to(remote, false)
            .stdin(Stdio::from(file))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
            .map_err(|error| self.channel_error(format!("ssh: {error}")))?;
        if !output.status.success() {
            return Err(self.channel_error(format!(
                "copying {} to {remote} failed ({}): {}",
                local.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }

    fn write(&mut self, contents: &[u8], remote: &str) -> Result<(), DeliveryError> {
        let output = run_with_stdin(&mut self.cat_to(remote, true), contents)
            .map_err(|error| self.channel_error(format!("ssh: {error}")))?;
        if output.status != 0 {
            return Err(self.channel_error(format!(
                "writing {remote} failed (exit {}): {}",
                output.status,
                output.stderr.trim()
            )));
        }
        Ok(())
    }
}

impl SshTarget {
    /// `ssh … sudo -n sh -c 'cat > remote'`: the command whose standard
    /// input becomes `remote`. When `private`, whatever `remote` named is
    /// removed and the file is created owner-only and exclusively
    /// (`set -C`, POSIX `noclobber`: `O_EXCL`), so root never writes a
    /// secret through a symbolic link planted in a directory another account
    /// owns (`/var/lib/ah` belongs to `ah-enroll`).
    fn cat_to(&self, remote: &str, private: bool) -> Command {
        let mut command = self.ssh();
        let quoted = shell_quote(remote);
        let inner = if private {
            format!("umask 077 && rm -f -- {quoted} && set -C && cat > {quoted}")
        } else {
            format!("cat > {quoted}")
        };
        // ssh joins its arguments into one line for the remote login shell:
        // the inner command is quoted once for `sh -c` and once for that shell.
        command.arg(format!("sudo -n sh -c {}", shell_quote(&inner)));
        command
    }
}

/// This machine as a target: scripts run with `bash` as the current user
/// (who must be able to write the roots), files are copied in place.
#[derive(Clone, Debug)]
pub struct LocalTarget {
    /// What it declares.
    pub declaration: TargetDeclaration,
}

impl TargetChannel for LocalTarget {
    fn declaration(&self) -> &TargetDeclaration {
        &self.declaration
    }

    fn run(&mut self, script: &str) -> Result<TargetOutput, DeliveryError> {
        let mut command = Command::new("bash");
        command.arg("-s");
        run_with_stdin(&mut command, script.as_bytes()).map_err(|error| DeliveryError::Channel {
            target: self.declaration.name.clone(),
            reason: format!("bash: {error}"),
        })
    }

    fn put(&mut self, local: &Path, remote: &str) -> Result<(), DeliveryError> {
        std::fs::copy(local, remote)
            .map(|_| ())
            .map_err(|error| DeliveryError::Channel {
                target: self.declaration.name.clone(),
                reason: format!("copying {} to {remote}: {error}", local.display()),
            })
    }

    fn write(&mut self, contents: &[u8], remote: &str) -> Result<(), DeliveryError> {
        // The trait's contract: whatever `remote` named goes, and the file is
        // created new (`create_new` is `O_EXCL`, which never follows a link).
        match std::fs::remove_file(remote) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(DeliveryError::Channel {
                    target: self.declaration.name.clone(),
                    reason: format!("replacing {remote}: {error}"),
                });
            }
            _ => {}
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        // Owner-only mode bits exist on Unix only, and this crate is built for
        // Windows too (where the file keeps the ACL its directory gives it).
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        options
            .open(remote)
            .and_then(|mut file| file.write_all(contents))
            .map_err(|error| DeliveryError::Channel {
                target: self.declaration.name.clone(),
                reason: format!("writing {remote}: {error}"),
            })
    }
}

fn run_with_stdin(command: &mut Command, input: &[u8]) -> std::io::Result<TargetOutput> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    // The script is small; write it all, then close stdin so bash runs it.
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input)?;
    }
    let output = child.reliable_wait_with_output()?;
    Ok(TargetOutput {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// A POSIX shell single-quoted word.
pub fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Where on the target a delivery stages the bundle: outside every root, so
/// a refused bundle leaves nothing in one, and removed after the restore.
pub const DEFAULT_TARGET_STAGING: &str = "/var/tmp/ah-delivery";

/// What a delivery did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryReport {
    /// The verified manifest of the delivered bundle.
    pub manifest: BundleManifest,
    /// The roots prepared on the target before the restore.
    pub prepared_roots: Vec<BundleRoot>,
    /// The restore entry's output (its last lines).
    pub restore_output: String,
    /// The account that owns the roots and ran the restore
    /// ([`TargetChannel::session_account`]), if any.
    pub owner: Option<String>,
}

/// Deliver `bundle` (written by [`export_delivery`] for `delivery`) to
/// `target`, staging it under `staging` on the target.
///
/// Every check that can refuse runs before anything is written to the
/// target's roots: the declaration, the backend's `inspect` on the
/// executor, the tenant, backend and artifact checks, the target's commands
/// and roots, the digest of the copy on the target; the restore entry then
/// verifies the contents (the backend's own check) before it restores.
/// When the target names a session account, the prepared roots are its and
/// the restore runs as it, so the session's builds own what was restored.
pub fn deliver(
    backend: &dyn CacheBackend,
    delivery: &SessionDelivery,
    bundle: &DeliveryBundle,
    target: &mut dyn TargetChannel,
    staging: &str,
) -> Result<DeliveryReport, DeliveryError> {
    let target_name = target.declaration().name.clone();
    let owner = target.session_account().map(str::to_string);
    if let Some(account) = owner.as_deref().filter(|a| !plain_account(a)) {
        return Err(DeliveryError::TargetRefused {
            target: target_name,
            reason: format!("the session account {account:?} is not a plain account name"),
        });
    }
    match choose_delivery(target.declaration())? {
        DeliveryPath::Bundle => {}
        DeliveryPath::Image => {
            return Err(DeliveryError::TargetOffersImages {
                target: target_name,
            });
        }
    }
    let manifest = backend
        .inspect(InspectParams {
            bundle: bundle.path.display().to_string(),
            digest: bundle.digest.clone(),
        })
        .map_err(|error| match error.code {
            ErrorCode::BundleInvalid => DeliveryError::BundleInvalid {
                reason: error.message,
            },
            _ => DeliveryError::Backend {
                operation: "inspect",
                error,
            },
        })?;
    check_is_the_sessions(&manifest, delivery)?;
    let restore = manifest.restore.clone().ok_or_else(|| DeliveryError::BackendCannotDeliver {
        backend: manifest.backend.name.clone(),
        reason: "the bundle has no restore entry: it is imported by a backend, not delivered"
            .to_string(),
    })?;
    if !safe_entry(&restore.entry) {
        return Err(DeliveryError::BundleInvalid {
            reason: format!(
                "the restore entry {:?} is not a path inside the bundle",
                restore.entry
            ),
        });
    }
    // The roots become `mkdir -p` and `ls` arguments run as the target's
    // administrator: each must be a normalized absolute path below `/`, so a
    // `..` cannot walk the checks below out of the directory they name.
    if let Some(root) = manifest.roots.iter().find(|root| !normal_absolute(&root.path)) {
        return Err(DeliveryError::BundleInvalid {
            reason: format!(
                "the {} root {:?} is not a normalized absolute path below /",
                role_name(root.role),
                root.path
            ),
        });
    }
    if !normal_absolute(staging)
        || manifest
            .roots
            .iter()
            .any(|root| path_within(staging, &root.path) || path_within(&root.path, staging))
    {
        return Err(DeliveryError::TargetRefused {
            target: target_name,
            reason: format!(
                "the staging directory {staging} is not a normalized absolute path below / \
                 outside every root"
            ),
        });
    }

    // Target preparation: the commands the restore needs, and every root
    // the manifest records, created before the restore (the bundle may be
    // path-locked: these exact directories or nothing).
    let prepared = target.run(&preparation_script(
        &manifest,
        &restore,
        staging,
        owner.as_deref(),
    ))?;
    if prepared.status != 0 {
        return Err(DeliveryError::TargetRefused {
            target: target_name,
            reason: last_lines(&format!("{}{}", prepared.stdout, prepared.stderr), 20),
        });
    }

    let staged = format!("{staging}/bundle");
    if let Err(error) = target.put(&bundle.path, &staged) {
        let _ = target.run(&cleanup_script(staging));
        return Err(error);
    }
    // The copy is what is unpacked: its digest is checked on the target.
    let found = match remote_sha256(target, &staged) {
        Ok(found) => found,
        Err(error) => {
            let _ = target.run(&cleanup_script(staging));
            return Err(error);
        }
    };
    if found != bundle.digest {
        let _ = target.run(&cleanup_script(staging));
        return Err(DeliveryError::BundleInvalid {
            reason: format!(
                "the copy on {target_name} has the digest {found}, not the {} it was exported with",
                bundle.digest
            ),
        });
    }

    let restored = target.run(&restore_script(
        staging,
        &staged,
        &restore,
        owner.as_deref(),
    ))?;
    let output = last_lines(&format!("{}{}", restored.stdout, restored.stderr), 40);
    let _ = target.run(&cleanup_script(staging));
    if restored.status != 0 {
        return Err(DeliveryError::RestoreFailed {
            target: target_name,
            status: restored.status,
            output,
        });
    }
    Ok(DeliveryReport {
        prepared_roots: manifest.roots.clone(),
        manifest,
        restore_output: output,
        owner,
    })
}

/// Refuse a valid bundle that is not the session's: another tenant's,
/// another backend's (name, version or mode), or of other artifacts.
fn check_is_the_sessions(
    manifest: &BundleManifest,
    delivery: &SessionDelivery,
) -> Result<(), DeliveryError> {
    if manifest.tenant != delivery.tenant {
        return Err(DeliveryError::ForeignBundle {
            reason: format!(
                "it was produced for the tenant {}, and the session is {}'s",
                manifest.tenant, delivery.tenant
            ),
        });
    }
    if manifest.backend != delivery.backend {
        return Err(DeliveryError::ForeignBundle {
            reason: format!(
                "it was written by {}, and the session's starting point is {}'s",
                describe_backend(&manifest.backend),
                describe_backend(&delivery.backend)
            ),
        });
    }
    let mut expected = delivery.artifacts();
    expected.sort();
    if manifest.artifacts != expected {
        return Err(DeliveryError::ForeignBundle {
            reason: format!(
                "it holds the artifacts {:?}, and the session's are {expected:?}",
                manifest.artifacts
            ),
        });
    }
    Ok(())
}

fn safe_entry(entry: &str) -> bool {
    !entry.is_empty()
        && !entry.starts_with('/')
        && entry.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Whether `path` is absolute, below `/` and normalized: no empty, `.` or
/// `..` component and no trailing `/`.
fn normal_absolute(path: &str) -> bool {
    path.strip_prefix('/').is_some_and(|rest| {
        !rest.is_empty()
            && rest.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
    })
}

/// The commands [`deliver`] itself runs on the target, whatever the bundle's
/// restore entry needs besides.
const DELIVERY_COMMANDS: [&str; 7] = ["bash", "sh", "tar", "sha256sum", "cut", "mkdir", "ls"];

/// The commands a delivery to a session account adds.
const SESSION_ACCOUNT_COMMANDS: [&str; 4] = ["chown", "id", "runuser", "stat"];

/// Whether `account` is a plain POSIX account name (it is passed to `id`
/// and `chown`): letters, digits, `_`, `-` and `.`, not starting with `-`.
fn plain_account(account: &str) -> bool {
    !account.is_empty()
        && !account.starts_with('-')
        && account.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

/// Whether `path` is `root` or below it.
fn path_within(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    path == root || path.starts_with(&format!("{root}/"))
}

/// The script that checks the target's commands, refuses a root that holds
/// anything (the restore would mix with it) or cannot be created, creates
/// the roots and the staging directory. It writes nothing when it refuses.
///
/// With a session `owner`, the account must exist and its commands be
/// present, and a software root that exists already must be the account's
/// (a restore as the account can add only to a store it owns; another
/// account's store is never taken over). Everything the preparation creates
/// is then the account's: each root from the topmost directory created for
/// it (so a store's state directory beside the store root can be created as
/// well), an existing empty root, and the staging directory. The restore then
/// runs as the account ([`restore_script`]), so every file it writes is
/// owned by the account that runs the session's builds, as it was recorded:
/// changing a restored output's ownership afterwards would change its
/// metadata, and a build cache that checks recorded outputs by metadata would
/// no longer trust them.
fn preparation_script(
    manifest: &BundleManifest,
    restore: &RestoreEntry,
    staging: &str,
    owner: Option<&str>,
) -> String {
    let mut script = String::from("set -uo pipefail\nfail() { echo \"$*\" >&2; exit 3; }\n");
    let own = DELIVERY_COMMANDS.iter().map(|command| command.to_string());
    let account_commands = owner
        .into_iter()
        .flat_map(|_| SESSION_ACCOUNT_COMMANDS.iter().map(|command| command.to_string()));
    let mut commands: Vec<String> =
        own.chain(account_commands).chain(restore.requires.iter().cloned()).collect();
    commands.sort();
    commands.dedup();
    for command in &commands {
        let _ = writeln!(
            script,
            "command -v {q} >/dev/null 2>&1 || fail 'the command {c} is missing (the delivery needs it)'",
            q = shell_quote(command),
            c = command.replace('\'', "")
        );
    }
    if let Some(account) = owner {
        let _ = writeln!(
            script,
            "id -u {q} >/dev/null 2>&1 || fail 'the session account {a} does not exist'",
            q = shell_quote(account),
            a = account.replace('\'', "")
        );
    }
    // First every check, then every creation, so a refusal creates nothing.
    // A software root (`/nix/store`) may hold software already: a restore
    // adds to it. Every other root must be absent or empty.
    for root in &manifest.roots {
        let q = shell_quote(&root.path);
        let must_be_empty = if root.role == RootRole::Software {
            match owner {
                Some(account) => format!(
                    "[ \"$(stat -c %U {q})\" = {a} ] || fail 'the software root {p} exists and \
                     belongs to another account than {u}'; ",
                    a = shell_quote(account),
                    u = account.replace('\'', ""),
                    p = root.path.replace('\'', "")
                ),
                None => String::new(),
            }
        } else {
            format!(
                "[ -z \"$(ls -A {q})\" ] || fail 'the {role} root {p} is not empty'; ",
                role = role_name(root.role),
                p = root.path.replace('\'', "")
            )
        };
        let _ = writeln!(
            script,
            "if [ -e {q} ] || [ -L {q} ]; then \
               [ -d {q} ] && [ ! -L {q} ] || fail 'the {role} root {p} exists and is not a directory'; \
               {must_be_empty}\
             else \
               r={q}; p=\"$r\"; while [ ! -e \"$p\" ]; do p=$(dirname \"$p\"); done; \
               [ -d \"$p\" ] || fail \"the {role} root $r cannot be created: $p is not a directory\"; \
               [ -w \"$p\" ] || fail \"the {role} root $r cannot be created: $p is not writable\"; \
             fi",
            role = role_name(root.role),
            p = root.path.replace('\'', "")
        );
    }
    for root in &manifest.roots {
        let q = shell_quote(&root.path);
        let p = root.path.replace('\'', "");
        match owner {
            None => {
                let _ = writeln!(script, "mkdir -p {q} || fail 'creating {p} failed'");
            }
            Some(account) => {
                let _ = writeln!(
                    script,
                    "t=''; c={q}; while [ ! -e \"$c\" ]; do t=\"$c\"; c=$(dirname \"$c\"); done; \
                     mkdir -p {q} || fail 'creating {p} failed'; \
                     if [ -n \"$t\" ]; then chown -R -P {a}: \"$t\"; else chown -P {a}: {q}; fi \
                     || fail 'handing {p} to {u} failed'",
                    a = shell_quote(account),
                    u = account.replace('\'', "")
                );
            }
        }
    }
    let _ = writeln!(
        script,
        "rm -rf {s} && mkdir -p {s} && chmod 0700 {s} || fail 'cannot create the staging directory {p}'",
        s = shell_quote(staging),
        p = staging.replace('\'', "")
    );
    if let Some(account) = owner {
        let _ = writeln!(
            script,
            "chown {a}: {s} || fail 'handing the staging directory to {u} failed'",
            a = shell_quote(account),
            s = shell_quote(staging),
            u = account.replace('\'', "")
        );
    }
    script
}

fn role_name(role: RootRole) -> &'static str {
    match role {
        RootRole::Workspace => "workspace",
        RootRole::Store => "store",
        RootRole::ActionCache => "action-cache",
        RootRole::Software => "software",
        RootRole::Home => "home",
    }
}

/// Unpack the staged bundle and run its restore entry, as the session
/// `owner` when there is one (`runuser`: the staging directory and the roots
/// are the owner's, [`preparation_script`]), else as the administrator.
fn restore_script(
    staging: &str,
    staged: &str,
    restore: &RestoreEntry,
    owner: Option<&str>,
) -> String {
    let steps = format!(
        "set -euo pipefail\n\
         mkdir -p {u}\n\
         tar -xf {b} -C {u}\n\
         rm -f {b}\n\
         cd {u}\n\
         exec bash {e}\n",
        u = shell_quote(&format!("{staging}/unpacked")),
        b = shell_quote(staged),
        e = shell_quote(&format!("./{}", restore.entry))
    );
    match owner {
        None => steps,
        // The steps are one single-quoted word given to `bash -c`: nothing in
        // them is expanded by this shell, and unlike a here-document there is
        // no delimiter line a path could contain. Stdin is `/dev/null`: this
        // shell reads its own script from stdin (`sudo -n bash -s`), and the
        // restore must not consume it.
        Some(account) => format!(
            "set -euo pipefail\n\
             chown {a}: {b}\n\
             exec runuser -u {a} -- bash -c {s} </dev/null\n",
            a = shell_quote(account),
            b = shell_quote(staged),
            s = shell_quote(&steps),
        ),
    }
}

fn cleanup_script(staging: &str) -> String {
    format!("rm -rf {}\n", shell_quote(staging))
}

fn last_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cache_algebra::protocol::CacheMode;

    fn manifest(roots: Vec<BundleRoot>) -> BundleManifest {
        BundleManifest {
            backend: BundleBackend {
                name: "b".into(),
                version: "1".into(),
                mode: CacheMode::WholeWorkspace,
            },
            tenant: "acme".into(),
            artifacts: vec!["a".into()],
            repositories: vec!["r".into()],
            software: true,
            roots,
            restore: Some(RestoreEntry {
                entry: "restore.sh".into(),
                requires: vec!["bash".into(), "sh".into()],
            }),
            activate: None,
        }
    }

    fn run(script: &str) -> TargetOutput {
        let mut target = LocalTarget {
            declaration: TargetDeclaration::without_images("local"),
        };
        target.run(script).expect("bash")
    }

    /// The preparation creates absent roots and accepts empty ones, and
    /// refuses (creating nothing) a root that holds a file, a root that is
    /// a file, one under a file, and a missing command.
    #[test]
    fn target_preparation_creates_roots_or_refuses_creating_nothing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().display().to_string();
        let root = |role, name: &str| BundleRoot {
            role,
            path: format!("{base}/{name}"),
        };
        let restore = |m: &BundleManifest| m.restore.clone().expect("restore");
        std::fs::create_dir_all(dir.path().join("empty")).expect("empty");
        let good = manifest(vec![
            root(RootRole::Workspace, "a/b/workspace"),
            root(RootRole::Store, "empty"),
        ]);
        let out = run(&preparation_script(
            &good,
            &restore(&good),
            &format!("{base}/stage"),
            None,
        ));
        assert_eq!(out.status, 0, "{out:?}");
        assert!(dir.path().join("a/b/workspace").is_dir());
        assert!(dir.path().join("stage").is_dir());

        std::fs::create_dir_all(dir.path().join("full")).expect("full");
        std::fs::write(dir.path().join("full/x"), "x").expect("x");
        std::fs::write(dir.path().join("file"), "x").expect("file");
        for (bad, says) in [
            (root(RootRole::ActionCache, "full"), "is not empty"),
            (root(RootRole::Store, "file"), "is not a directory"),
            (root(RootRole::Home, "file/below"), "cannot be created"),
        ] {
            let m = manifest(vec![root(RootRole::Workspace, "fresh"), bad]);
            let out = run(&preparation_script(
                &m,
                &restore(&m),
                &format!("{base}/stage2"),
                None,
            ));
            assert_eq!(out.status, 3, "{out:?}");
            assert!(out.stderr.contains(says), "{says}: {out:?}");
            assert!(
                !dir.path().join("fresh").exists(),
                "a refusal created a root"
            );
            assert!(
                !dir.path().join("stage2").exists(),
                "a refusal created the staging"
            );
        }
        let mut missing = manifest(vec![root(RootRole::Workspace, "fresh")]);
        missing.restore.as_mut().expect("restore").requires = vec!["no-such-command-nsp7".into()];
        let out = run(&preparation_script(
            &missing,
            &restore(&missing),
            &format!("{base}/stage3"),
            None,
        ));
        assert_eq!(out.status, 3);
        assert!(
            out.stderr.contains("no-such-command-nsp7 is missing"),
            "{out:?}"
        );
        assert!(!dir.path().join("fresh").exists());
    }

    /// NSP10: with a session account, the preparation refuses (creating
    /// nothing) an account the target does not have and an existing software
    /// root of another account; otherwise everything it creates (each root
    /// from its topmost created directory, and the staging directory) is the
    /// account's, and the restore runs as the account.
    #[test]
    fn a_session_account_must_exist_and_owns_what_is_prepared() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().display().to_string();
        let m = manifest(vec![
            BundleRoot {
                role: RootRole::Workspace,
                path: format!("{base}/top/ws"),
            },
            BundleRoot {
                role: RootRole::Software,
                path: format!("{base}/sw/store"),
            },
        ]);
        let restore = m.restore.clone().expect("restore");
        let out = run(&preparation_script(
            &m,
            &restore,
            &format!("{base}/stage"),
            Some("no-such-account-nsp10"),
        ));
        assert_eq!(out.status, 3, "{out:?}");
        assert!(
            out.stderr.contains("session account no-such-account-nsp10 does not exist"),
            "{out:?}"
        );
        assert!(!dir.path().join("top").exists(), "a refusal created a root");

        // An existing software root of another account (this host's own
        // store, or `/` itself when it has none: both root's) is refused.
        let me = run("id -un").stdout.trim().to_string();
        let foreign = if Path::new("/nix/store").is_dir() {
            "/nix/store"
        } else {
            "/"
        };
        if run(&format!("stat -c %U {foreign}")).stdout.trim() != me {
            let mut theirs = m.clone();
            theirs.roots[1].path = foreign.to_string();
            let out = run(&preparation_script(
                &theirs,
                &restore,
                &format!("{base}/stage"),
                Some(&me),
            ));
            assert_eq!(out.status, 3, "{out:?}");
            assert!(out.stderr.contains("belongs to another account"), "{out:?}");
            assert!(!dir.path().join("top").exists(), "a refusal created a root");
        }

        // The account running this test exists; giving it what is prepared
        // succeeds (a chown to another account needs root, which the VM test
        // exercises).
        let out = run(&preparation_script(
            &m,
            &restore,
            &format!("{base}/stage"),
            Some(&me),
        ));
        assert_eq!(out.status, 0, "{out:?}");
        for created in ["top", "top/ws", "sw", "sw/store", "stage"] {
            let owner = run(&format!("stat -c %U '{base}/{created}'"));
            assert_eq!(owner.stdout.trim(), me, "{created}: {owner:?}");
        }

        let script = restore_script(
            &format!("{base}/stage"),
            &format!("{base}/stage/bundle"),
            &restore,
            Some(&me),
        );
        let runas = format!("runuser -u '{me}' -- ");
        assert!(
            script.contains(&format!("exec {runas}bash -c '")),
            "{script}"
        );
        assert!(script.trim_end().ends_with("</dev/null"), "{script}");

        // The steps survive as one word whatever the paths hold: run the
        // script (without `runuser`, which needs root) against a staging
        // directory whose name holds a newline, a quote and a line that a
        // here-document would have taken as its delimiter.
        let odd = dir.path().join("st'age\nAH_DELIVERY_RESTORE\n$(touch pwned)");
        std::fs::create_dir_all(odd.join("src")).expect("staging");
        std::fs::write(odd.join("src/restore.sh"), "pwd > \"$RESTORED_AT\"\n").expect("entry");
        let staged = odd.join("bundle.tar");
        let tar = Command::new("tar")
            .arg("-cf")
            .arg(&staged)
            .arg("-C")
            .arg(odd.join("src"))
            .arg("restore.sh")
            .status()
            .expect("tar");
        assert!(tar.success());
        let restored_at = dir.path().join("restored-at");
        let odd_script = restore_script(
            &odd.display().to_string(),
            &staged.display().to_string(),
            &restore,
            Some(&me),
        );
        assert!(odd_script.contains(&runas), "{odd_script}");
        let out = run(&format!(
            "cd {}\nexport RESTORED_AT={}\n{}",
            shell_quote(&base),
            shell_quote(&restored_at.display().to_string()),
            odd_script.replace(&runas, "")
        ));
        assert_eq!(out.status, 0, "{out:?}");
        assert_eq!(
            std::fs::read_to_string(&restored_at).expect("the entry ran").trim_end(),
            odd.join("unpacked").display().to_string()
        );
        assert!(!staged.exists(), "the staged bundle is removed");
        assert!(!dir.path().join("pwned").exists());
        let plain = restore_script(
            &format!("{base}/stage"),
            &format!("{base}/stage/bundle"),
            &restore,
            None,
        );
        assert!(!plain.contains("runuser"), "{plain}");

        assert!(plain_account("ubuntu") && plain_account("build_user-1.x"));
        for bad in ["", "-R", "a b", "a;b", "a'b", "root:root"] {
            assert!(!plain_account(bad), "{bad}");
        }
    }

    #[test]
    fn restore_entries_and_staging_are_confined() {
        for good in ["ah-restore.sh", "bin/restore"] {
            assert!(safe_entry(good), "{good}");
        }
        for bad in ["", "/bin/sh", "../x", "a/../b", "a//b", "./x"] {
            assert!(!safe_entry(bad), "{bad}");
        }
        for good in ["/a", "/var/tmp/ah-delivery", "/nix/store"] {
            assert!(normal_absolute(good), "{good}");
        }
        for bad in ["", "/", "a", "/a/", "/a/../b", "/a/./b", "//a", "/a//b"] {
            assert!(!normal_absolute(bad), "{bad}");
        }
        assert!(path_within("/a/b", "/a"));
        assert!(path_within("/a", "/a/"));
        assert!(!path_within("/ab", "/a"));
    }
}
