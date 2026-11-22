// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore keygen

//! An AWS session's starting point: the session base image where the
//! account and region hold it, a plain base image and a bundle where they do
//! not (campaign milestone NSP10, deliverable 3;
//! `specs/Cloud-VM-Adapters.md` § "Targets without a session image";
//! `specs/Named-Starting-Points.md` § "Transport without images").
//!
//! [`declare_aws_target`] turns the launcher's session image lookup into the
//! target's declaration: a matching image (or an explicit `ami-…`) declares
//! `reusable_images = true`, a lookup that answered with none declares
//! `false`, and a lookup that failed is an error, never a declaration.
//! [`launch_aws_session`] then follows [`choose_delivery`] on that
//! declaration and nothing else:
//!
//! - **Image path**: the session image is launched with the session's BI1
//!   payload, as every enrolled AWS session is; no bundle is made.
//! - **Bundle path**: the session's delivery bundle is exported first (an
//!   export that fails or is refused launches nothing), then the plain base
//!   image is launched ([`AwsEc2Orchestrator::launch_plain_base`]) with a
//!   client key and a host key minted for this launch alone; only the
//!   client's public key and the host key pair go into the in-band user
//!   data. Once the instance has an address, the launcher reaches it over
//!   SSH as the image's administrator with the host key pinned (never
//!   trust-on-first-use) and delivers the bundle over that channel
//!   ([`deliver`]), which hands the restored roots to the administrator,
//!   the account that runs the session's builds. A failure after the launch
//!   terminates the instance.

use crate::delivery::{
    DeliveryError, DeliveryPath, DeliveryReport, SessionDelivery, SshTarget, TargetChannel as _,
    TargetDeclaration, choose_delivery, deliver, export_delivery,
};
use ah_cache_algebra::CacheBackend;
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::aws::{AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_images::{PLAIN_BASE_ADMIN_USER, SessionImageLookup};
use ah_cloud_vm::aws_plain_base::PlainBaseAccess;
use ah_process_output::ReliableOutput as _;
use ah_vm::{VmCreateOptions, VmError, VmOrchestrator as _};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Why an AWS session's launch or delivery failed.
#[derive(Debug, thiserror::Error)]
pub enum AwsDeliveryError {
    /// The AWS launcher refused or failed (a lookup, a launch, a describe).
    #[error("the AWS launcher: {0}")]
    Launcher(#[from] VmError),
    /// The export or the delivery failed.
    #[error(transparent)]
    Delivery(#[from] DeliveryError),
    /// The plain base launch's SSH access could not be minted.
    #[error("the plain base launch's SSH access: {0}")]
    Access(String),
    /// The launched instance did not become reachable in time.
    #[error("the instance {instance_id} did not become reachable: {reason}")]
    Unreachable {
        /// The instance.
        instance_id: String,
        /// The last thing that failed.
        reason: String,
    },
    /// A failure after the plain base instance was launched; the instance
    /// was terminated (or its termination failed, as `terminated` says).
    #[error("{error} (the instance {instance_id} was launched; termination: {terminated})")]
    AfterLaunch {
        /// The instance.
        instance_id: String,
        /// `ok`, or why terminating it failed.
        terminated: String,
        /// What failed.
        error: Box<AwsDeliveryError>,
    },
}

/// The target an AWS launch declares for `region`, from the session image
/// lookup of `image_ref` ([`AwsEc2Orchestrator::find_session_image`]): with
/// the image found, `reusable_images = true`; when the lookup answered that
/// the account and region hold none, `false`. The lookup is returned with
/// it (the image to launch, or the candidates that were passed over).
pub fn declare_aws_target(
    orchestrator: &AwsEc2Orchestrator,
    region: &str,
    image_ref: &str,
    launch: &AwsLaunchOptions,
) -> Result<(TargetDeclaration, SessionImageLookup), AwsDeliveryError> {
    let name = format!("aws-ec2/{region}");
    let lookup = orchestrator.find_session_image(image_ref, launch)?;
    let declaration = match &lookup {
        SessionImageLookup::Found(_) => TargetDeclaration::with_images(name),
        SessionImageLookup::Absent { .. } => TargetDeclaration::without_images(name),
    };
    Ok((declaration, lookup))
}

/// What launching an AWS session asks for: the instance, the BI1 payload of
/// the image path, the tags and the idempotency token, the launch options.
/// `vm.image` is the session image reference (`default`,
/// `agent-harbor-base-…` or an `ami-…`).
#[derive(Clone, Debug)]
pub struct AwsSessionRequest<'a> {
    /// The region the orchestrator launches in, for the declaration's name.
    pub region: &'a str,
    /// The instance's options; `image` is the session image reference.
    pub vm: VmCreateOptions<'a>,
    /// The session's enrollment payload (image path only).
    pub bootstrap: &'a BootstrapPayload,
    /// The lease tags.
    pub tags: &'a BTreeMap<String, String>,
    /// `RunInstances`' `ClientToken`.
    pub idempotency_token: Option<&'a str>,
    /// Per-launch options over `[cloud.aws]`.
    pub launch: &'a AwsLaunchOptions,
}

/// How the bundle path delivers the starting point.
pub struct PlainBaseDelivery<'a> {
    /// The session's cache backend (it writes the bundle).
    pub backend: &'a dyn CacheBackend,
    /// The session's delivery.
    pub delivery: &'a SessionDelivery,
    /// A directory on the executor for this launch alone: the minted keys,
    /// the host-key pin and the bundle. It is created readable by its owner
    /// only. The bundle is removed after the delivery; a failed launch
    /// removes everything it wrote there. A delivered launch keeps the
    /// client key and the pin, which the returned [`SshTarget`] uses for the
    /// session's builds; the caller removes the directory when the session
    /// ends.
    pub work_dir: &'a Path,
    /// The instance's SSH port: 22 on EC2.
    pub ssh_port: u16,
    /// How long the instance may take to get an address and accept the
    /// pinned SSH connection.
    pub reachable_within: Duration,
    /// Where the bundle is staged on the instance
    /// ([`crate::delivery::DEFAULT_TARGET_STAGING`]).
    pub staging: &'a str,
}

/// What [`launch_aws_session`] did.
#[derive(Debug)]
pub enum AwsSessionLaunch {
    /// The session image was launched; no bundle was made.
    Image {
        /// The declaration that chose it.
        declaration: TargetDeclaration,
        /// The instance.
        instance_id: String,
        /// The session image.
        image_id: String,
    },
    /// The plain base image was launched and the starting point delivered
    /// to it as a bundle.
    PlainBase {
        /// The declaration that chose it.
        declaration: TargetDeclaration,
        /// Why the session image lookup found none.
        lookup_reason: String,
        /// The instance.
        instance_id: String,
        /// The plain base image.
        image_id: String,
        /// The pinned channel the delivery used (the session's builds use
        /// it too).
        target: Box<SshTarget>,
        /// The delivery.
        report: Box<DeliveryReport>,
    },
}

/// Launch an AWS session's instance and give it the session's starting
/// point, by the path the target's declaration chooses (module docs).
pub fn launch_aws_session(
    orchestrator: &AwsEc2Orchestrator,
    request: &AwsSessionRequest<'_>,
    plain: &PlainBaseDelivery<'_>,
) -> Result<AwsSessionLaunch, AwsDeliveryError> {
    let (declaration, lookup) = declare_aws_target(
        orchestrator,
        request.region,
        request.vm.image,
        request.launch,
    )?;
    match (choose_delivery(&declaration)?, lookup) {
        (DeliveryPath::Image, SessionImageLookup::Found(image)) => {
            let vm = VmCreateOptions {
                image: &image.image_id,
                ..request.vm.clone()
            };
            let instance_id = orchestrator.create_vm_with_launch_options(
                &vm,
                request.bootstrap,
                request.tags,
                request.idempotency_token,
                request.launch,
            )?;
            Ok(AwsSessionLaunch::Image {
                declaration,
                instance_id,
                image_id: image.image_id,
            })
        }
        (DeliveryPath::Bundle, SessionImageLookup::Absent { reason }) => {
            launch_plain_base_with_bundle(orchestrator, request, plain, declaration, reason)
        }
        // `declare_aws_target` declares from the lookup, so the two agree.
        (path, lookup) => Err(AwsDeliveryError::Launcher(VmError::OperationFailed(
            format!("the declaration chose the {path:?} path, but the lookup says {lookup:?}"),
        ))),
    }
}

fn launch_plain_base_with_bundle(
    orchestrator: &AwsEc2Orchestrator,
    request: &AwsSessionRequest<'_>,
    plain: &PlainBaseDelivery<'_>,
    declaration: TargetDeclaration,
    lookup_reason: String,
) -> Result<AwsSessionLaunch, AwsDeliveryError> {
    create_private_dir(plain.work_dir)?;
    // Export before launching: an export that fails or is refused costs no
    // instance, and the instance does not wait for it.
    let bundle_path = plain.work_dir.join(BUNDLE_FILE);
    let bundle =
        export_delivery(plain.backend, plain.delivery, &bundle_path).inspect_err(|_| {
            discard_launch_files(plain.work_dir);
        })?;
    let access = MintedAccess::mint(plain.work_dir, request.vm.name.unwrap_or("session"))
        .inspect_err(|_| discard_launch_files(plain.work_dir))?;
    let launched = orchestrator
        .launch_plain_base(
            &request.vm,
            &access.access,
            request.tags,
            request.idempotency_token,
            request.launch,
        )
        .inspect_err(|_| discard_launch_files(plain.work_dir))?;
    let instance_id = launched.instance_id.clone();
    let delivered = (|| {
        let host = wait_for_address(orchestrator, &instance_id, plain.reachable_within)?;
        let mut target = SshTarget {
            declaration: declaration.clone(),
            host,
            port: plain.ssh_port,
            user: PLAIN_BASE_ADMIN_USER.to_string(),
            key: access.client_key.clone(),
            known_hosts: Some(access.known_hosts.clone()),
            host_key_alias: Some(access.alias.clone()),
            session_account: Some(PLAIN_BASE_ADMIN_USER.to_string()),
        };
        wait_for_ssh(&mut target, &instance_id, plain.reachable_within)?;
        let report = deliver(
            plain.backend,
            plain.delivery,
            &bundle,
            &mut target,
            plain.staging,
        )?;
        Ok::<_, AwsDeliveryError>((target, report))
    })();
    let _ = std::fs::remove_file(&bundle.path);
    match delivered {
        Ok((target, report)) => Ok(AwsSessionLaunch::PlainBase {
            declaration,
            lookup_reason,
            instance_id,
            image_id: launched.image.image_id,
            target: Box::new(target),
            report: Box::new(report),
        }),
        Err(error) => {
            discard_launch_files(plain.work_dir);
            let terminated = match orchestrator.delete_vm(&instance_id, true) {
                Ok(()) => "ok".to_string(),
                Err(e) => format!("failed: {e}"),
            };
            Err(AwsDeliveryError::AfterLaunch {
                instance_id,
                terminated,
                error: Box::new(error),
            })
        }
    }
}

/// The bundle's file name in the launch's work directory.
const BUNDLE_FILE: &str = "session.bundle";
/// The minted client key's file name (and `<name>.pub`).
const CLIENT_KEY_FILE: &str = "id_ed25519";
/// The minted host key's file name (and `<name>.pub`); the private half is
/// removed as soon as it is read.
const HOST_KEY_FILE: &str = "host_ed25519_key";
/// The host-key pin's file name.
const KNOWN_HOSTS_FILE: &str = "known_hosts";

/// Remove what a failed launch wrote in `dir`: the bundle, both key pairs
/// and the pin. The client's private key in particular must not outlive a
/// launch that delivered nothing. Best effort: a file that is not there was
/// never written.
fn discard_launch_files(dir: &Path) {
    for name in [
        BUNDLE_FILE,
        CLIENT_KEY_FILE,
        "id_ed25519.pub",
        HOST_KEY_FILE,
        "host_ed25519_key.pub",
        KNOWN_HOSTS_FILE,
    ] {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// The SSH access minted for one plain base launch, in its work directory.
struct MintedAccess {
    access: PlainBaseAccess,
    client_key: PathBuf,
    known_hosts: PathBuf,
    alias: String,
}

impl MintedAccess {
    /// Mint the client key and the host key in `dir`, and pin the host key
    /// under an alias naming the launch (`ah-plain-<name>`, reduced to a
    /// plain token), so the pin does not depend on the address.
    fn mint(dir: &Path, name: &str) -> Result<Self, AwsDeliveryError> {
        let token: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let alias = format!("ah-plain-{token}");
        let client_key = dir.join(CLIENT_KEY_FILE);
        let authorized_key = mint_ed25519(&client_key, &alias)?;
        let host_key = dir.join(HOST_KEY_FILE);
        let host_public_key = mint_ed25519(&host_key, &alias)?;
        let host_private_key = std::fs::read_to_string(&host_key)
            .map_err(|e| AwsDeliveryError::Access(format!("{}: {e}", host_key.display())))?;
        // The instance holds the host key from now on; the launcher keeps
        // only the public half it pins.
        let _ = std::fs::remove_file(&host_key);
        let mut fields = host_public_key.split_whitespace();
        let (Some(kind), Some(key)) = (fields.next(), fields.next()) else {
            return Err(AwsDeliveryError::Access(
                "ssh-keygen wrote no host public key line".to_string(),
            ));
        };
        let known_hosts = dir.join(KNOWN_HOSTS_FILE);
        std::fs::write(&known_hosts, format!("{alias} {kind} {key}\n"))
            .map_err(|e| AwsDeliveryError::Access(format!("{}: {e}", known_hosts.display())))?;
        Ok(Self {
            access: PlainBaseAccess {
                authorized_key,
                host_private_key,
                host_public_key,
            },
            client_key,
            known_hosts,
            alias,
        })
    }
}

/// Mint an ed25519 key pair at `path` (and `<path>.pub`) with `ssh-keygen`,
/// no passphrase; returns the public key line. The same invocation as
/// `ah_remote_exec::pinned::mint_ed25519_keypair`, synchronous, as the
/// delivery is.
fn mint_ed25519(path: &Path, comment: &str) -> Result<String, AwsDeliveryError> {
    let public = PathBuf::from(format!("{}.pub", path.display()));
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(&public);
    let output = Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
        .arg(path)
        .stdin(Stdio::null())
        .reliable_output()
        .map_err(|e| AwsDeliveryError::Access(format!("starting ssh-keygen: {e}")))?;
    if !output.status.success() {
        return Err(AwsDeliveryError::Access(format!(
            "ssh-keygen failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    std::fs::read_to_string(&public)
        .map(|line| line.trim().to_string())
        .map_err(|e| AwsDeliveryError::Access(format!("{}: {e}", public.display())))
}

fn create_private_dir(dir: &Path) -> Result<(), AwsDeliveryError> {
    let created = std::fs::create_dir_all(dir);
    // Owner-only mode bits exist on Unix only (`std::os::unix`), and the
    // Windows build compiles this crate too: a missing `unix` module there
    // failed the Windows x64 release job (release dry run 44977765846,
    // "could not find `unix` in `os`"). On Windows the directory keeps the ACL
    // it inherits from its parent, which is how every Windows per-user
    // directory is protected.
    #[cfg(unix)]
    let created = created.and_then(|()| {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
    });
    created.map_err(|e| AwsDeliveryError::Access(format!("{}: {e}", dir.display())))
}

/// The instance's address once EC2 reports it running: the public IPv4
/// address, else the private one (a launcher inside the VPC).
fn wait_for_address(
    orchestrator: &AwsEc2Orchestrator,
    instance_id: &str,
    within: Duration,
) -> Result<String, AwsDeliveryError> {
    let deadline = Instant::now() + within;
    loop {
        let described = orchestrator
            .describe_instances(vec![("InstanceId.1".to_string(), instance_id.to_string())]);
        let last = match described {
            Ok(instances) => match instances.iter().find(|i| i.instance_id == instance_id) {
                Some(i) if i.state == "running" => {
                    match i.public_ip.clone().or_else(|| i.private_ip.clone()) {
                        Some(address) => return Ok(address),
                        None => "running without an address".to_string(),
                    }
                }
                Some(i)
                    if matches!(
                        i.state.as_str(),
                        "terminated" | "shutting-down" | "stopped" | "stopping"
                    ) =>
                {
                    return Err(AwsDeliveryError::Unreachable {
                        instance_id: instance_id.to_string(),
                        reason: format!("it is {}", i.state),
                    });
                }
                Some(i) => format!("state {}", i.state),
                None => "not listed".to_string(),
            },
            Err(e) => e.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(AwsDeliveryError::Unreachable {
                instance_id: instance_id.to_string(),
                reason: last,
            });
        }
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// Wait until the pinned SSH connection works and cloud-init has finished
/// (so the authorized key and the host key are in place). A host presenting
/// another key never passes: the connection is refused and retried until
/// the deadline.
fn wait_for_ssh(
    target: &mut SshTarget,
    instance_id: &str,
    within: Duration,
) -> Result<(), AwsDeliveryError> {
    const READY: &str = "ah-plain-base-ready";
    let deadline = Instant::now() + within;
    loop {
        let last = match target.run(&format!(
            "cloud-init status --wait >/dev/null 2>&1; echo {READY}"
        )) {
            Ok(out) if out.stdout.contains(READY) => return Ok(()),
            Ok(out) => format!("exit {}: {}", out.status, out.stderr.trim()),
            Err(e) => e.to_string(),
        };
        if Instant::now() >= deadline {
            return Err(AwsDeliveryError::Unreachable {
                instance_id: instance_id.to_string(),
                reason: last,
            });
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::create_private_dir;

    /// The directory is created with its parents, and creating it again (the
    /// work directory of a second delivery) succeeds.
    #[test]
    fn private_dir_is_created_with_parents_and_is_idempotent() {
        let root = tempfile::tempdir().expect("scratch directory");
        let dir = root.path().join("a").join("b");
        create_private_dir(&dir).expect("first creation");
        assert!(dir.is_dir());
        create_private_dir(&dir).expect("second creation of the same directory");
    }

    /// On Unix the directory is owner-only whatever the umask, including when it
    /// already existed with wider permissions. Windows has no mode bits, which is
    /// why the permission step is gated to Unix.
    #[cfg(unix)]
    #[test]
    fn private_dir_is_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("scratch directory");
        let dir = root.path().join("keys");
        std::fs::create_dir(&dir).expect("pre-existing directory");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("widen");
        create_private_dir(&dir).expect("create_private_dir");
        let mode = std::fs::metadata(&dir).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}
