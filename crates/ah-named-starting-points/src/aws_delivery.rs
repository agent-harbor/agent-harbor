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
//!
//! [`launch_aws_plain_session`] runs a session on the plain base instance
//! instead (CVA-AREQ3; `specs/Cloud-VM-Adapters.md` § "Running a session on
//! a plain base instance"): over the same pinned channel it turns the
//! instance into a session guest ([`crate::session_guest`]), delivers the
//! bundle if the session has one, hands over the session's BI1 payload
//! through the canonical transient handoff (never `UserData`), and removes
//! its SSH access. From enrollment on, the session is the image path's.

use crate::delivery::{
    DeliveryError, DeliveryPath, DeliveryReport, SessionDelivery, SshTarget, TargetChannel as _,
    TargetDeclaration, choose_delivery, deliver, export_delivery,
};
use crate::session_guest::{
    SESSION_GUEST_ACCOUNT, SessionGuestBinary, SessionGuestError, hand_over_bootstrap,
    provision_session_guest, revoke_authorized_key,
};
use ah_cache_algebra::CacheBackend;
use ah_cloud_bootstrap::BootstrapPayload;
use ah_cloud_vm::aws::{AwsEc2Orchestrator, AwsLaunchOptions, PlainBaseLaunch};
use ah_cloud_vm::aws_images::{Ec2Image, PLAIN_BASE_ADMIN_USER, SessionImageLookup};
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
    /// Turning the plain base instance into a session guest was refused or
    /// failed (before the launch: no `ah` configured for it).
    #[error(transparent)]
    SessionGuest(#[from] SessionGuestError),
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
            let instance_id = launch_session_image(orchestrator, request, &image)?;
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

/// The image path: `RunInstances` of the session image the lookup found,
/// with the session's BI1 payload as `UserData`.
fn launch_session_image(
    orchestrator: &AwsEc2Orchestrator,
    request: &AwsSessionRequest<'_>,
    image: &Ec2Image,
) -> Result<String, AwsDeliveryError> {
    let vm = VmCreateOptions {
        image: &image.image_id,
        ..request.vm.clone()
    };
    Ok(orchestrator.create_vm_with_resolved_image(
        &vm,
        image,
        request.bootstrap,
        request.tags,
        request.idempotency_token,
        request.launch,
    )?)
}

/// What [`start_aws_session`] launched.
#[derive(Debug)]
pub enum AwsSessionStart {
    /// The session image, with the session's BI1 payload in `UserData`.
    Image {
        /// The instance.
        instance_id: String,
        /// The session image.
        image_id: String,
    },
    /// The plain base image, turned into a session guest over SSH
    /// ([`launch_aws_plain_session`]).
    PlainBase {
        /// Why the session image lookup found none.
        lookup_reason: String,
        /// The session on the plain base instance.
        session: AwsPlainSession,
    },
}

impl AwsSessionStart {
    /// The launched instance.
    pub fn instance_id(&self) -> &str {
        match self {
            Self::Image { instance_id, .. } => instance_id,
            Self::PlainBase { session, .. } => &session.instance_id,
        }
    }
}

/// Start an enrolled AWS session's instance by the path its target declares
/// (CVA-AREQ3; `specs/Cloud-VM-Adapters.md` § "Running a session on a plain
/// base instance", "How a launch decides"): the session image when the
/// lookup of `request.vm.image` finds it (an explicit `ami-…` is found with
/// no request), the plain base image turned into a session guest when the
/// lookup answers that the account and region hold none. A lookup that
/// failed, or a reference that is neither an `ami-…` nor a session base
/// image reference, is an error and launches nothing.
///
/// The payload is checked against AWS's 8 KiB in-band limit before any EC2
/// request, whichever path follows. `plain` is used on the plain path only;
/// a session that names no starting point passes no bundle.
pub fn start_aws_session(
    orchestrator: &AwsEc2Orchestrator,
    request: &AwsSessionRequest<'_>,
    plain: &PlainSessionOptions<'_>,
) -> Result<AwsSessionStart, AwsDeliveryError> {
    ah_cloud_vm::aws::session_user_data_b64(request.bootstrap)?;
    let (declaration, lookup) = declare_aws_target(
        orchestrator,
        request.region,
        request.vm.image,
        request.launch,
    )?;
    match (choose_delivery(&declaration)?, lookup) {
        (DeliveryPath::Image, SessionImageLookup::Found(image)) => Ok(AwsSessionStart::Image {
            instance_id: launch_session_image(orchestrator, request, &image)?,
            image_id: image.image_id,
        }),
        (DeliveryPath::Bundle, SessionImageLookup::Absent { reason }) => {
            Ok(AwsSessionStart::PlainBase {
                lookup_reason: reason,
                session: launch_aws_plain_session(orchestrator, request, plain)?,
            })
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
    let reached = on_plain_base(
        orchestrator,
        request,
        &PlainChannel {
            work_dir: plain.work_dir,
            ssh_port: plain.ssh_port,
            reachable_within: plain.reachable_within,
        },
        &declaration,
        PLAIN_BASE_ADMIN_USER,
        false,
        |target, _| {
            Ok(deliver(
                plain.backend,
                plain.delivery,
                &bundle,
                target,
                plain.staging,
            )?)
        },
    );
    let _ = std::fs::remove_file(&bundle.path);
    let (launched, target, report) = reached?;
    Ok(AwsSessionLaunch::PlainBase {
        declaration,
        lookup_reason,
        instance_id: launched.instance_id,
        image_id: launched.image.image_id,
        target: Box::new(target),
        report: Box::new(report),
    })
}

/// How the launcher reaches a plain base instance.
struct PlainChannel<'a> {
    work_dir: &'a Path,
    ssh_port: u16,
    reachable_within: Duration,
}

/// Mint the launch's SSH access, launch the plain base image, wait for its
/// address and the pinned SSH connection, and run `then` over that channel
/// (as `session_account`). Any failure after `RunInstances` terminates the
/// instance and reports [`AwsDeliveryError::AfterLaunch`]; any failure
/// removes the keys, the pin and the bundle from `channel.work_dir`.
#[allow(clippy::too_many_arguments)]
fn on_plain_base<T>(
    orchestrator: &AwsEc2Orchestrator,
    request: &AwsSessionRequest<'_>,
    channel: &PlainChannel<'_>,
    declaration: &TargetDeclaration,
    session_account: &str,
    terminate_on_guest_shutdown: bool,
    then: impl FnOnce(&mut SshTarget, &MintedAccess) -> Result<T, AwsDeliveryError>,
) -> Result<(PlainBaseLaunch, SshTarget, T), AwsDeliveryError> {
    let access = MintedAccess::mint(channel.work_dir, request.vm.name.unwrap_or("session"))
        .inspect_err(|_| discard_launch_files(channel.work_dir))?;
    let launched = orchestrator
        .launch_plain_base(
            &request.vm,
            &access.access,
            request.tags,
            request.idempotency_token,
            request.launch,
            terminate_on_guest_shutdown,
        )
        .inspect_err(|_| discard_launch_files(channel.work_dir))?;
    let instance_id = launched.instance_id.clone();
    let reached = (|| {
        let host = wait_for_address(orchestrator, &instance_id, channel.reachable_within)?;
        let mut target = SshTarget {
            declaration: declaration.clone(),
            host,
            port: channel.ssh_port,
            user: PLAIN_BASE_ADMIN_USER.to_string(),
            key: access.client_key.clone(),
            known_hosts: Some(access.known_hosts.clone()),
            host_key_alias: Some(access.alias.clone()),
            session_account: Some(session_account.to_string()),
        };
        wait_for_ssh(&mut target, &instance_id, channel.reachable_within)?;
        let value = then(&mut target, &access)?;
        Ok::<_, AwsDeliveryError>((target, value))
    })();
    match reached {
        Ok((target, value)) => Ok((launched, target, value)),
        Err(error) => {
            discard_launch_files(channel.work_dir);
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

/// A starting point a session run on the plain base receives as a bundle.
pub struct PlainSessionBundle<'a> {
    /// The session's cache backend (it writes the bundle).
    pub backend: &'a dyn CacheBackend,
    /// The session's delivery.
    pub delivery: &'a SessionDelivery,
}

/// How [`launch_aws_plain_session`] runs a session on the plain base image.
pub struct PlainSessionOptions<'a> {
    /// The session's starting point as a bundle, when it has one; `None`
    /// gives the instance the session runtime only, as the session image
    /// gives it.
    pub bundle: Option<PlainSessionBundle<'a>>,
    /// A directory on the executor for this launch alone (the minted keys,
    /// the host-key pin and the bundle), created readable by its owner only.
    /// Everything the launch writes there is removed once the instance is
    /// handed over, and on every failure.
    pub work_dir: &'a Path,
    /// The instance's SSH port: 22 on EC2.
    pub ssh_port: u16,
    /// How long the instance may take to get an address and accept the
    /// pinned SSH connection.
    pub reachable_within: Duration,
    /// Where the provisioning files are staged on the instance
    /// ([`crate::session_guest::DEFAULT_PROVISIONING_STAGING`]).
    pub provisioning_staging: &'a str,
    /// Where a bundle is staged on the instance
    /// ([`crate::delivery::DEFAULT_TARGET_STAGING`]).
    pub bundle_staging: &'a str,
}

/// What [`launch_aws_plain_session`] did: an instance of the plain base
/// image, now an enrolling session guest.
#[derive(Debug)]
pub struct AwsPlainSession {
    /// The instance.
    pub instance_id: String,
    /// The plain base image it boots.
    pub image_id: String,
    /// The `ah` it was given, as checked on both ends (`sha256:<hex>`).
    pub ah_digest: String,
    /// The starting point's delivery, when the session had a bundle.
    pub delivery: Option<Box<DeliveryReport>>,
}

/// Run a session on the plain base image (CVA-AREQ3; `specs/Cloud-VM-Adapters.md`
/// § "Running a session on a plain base instance"), for a target whose
/// declaration chose the bundle path ([`declare_aws_target`]).
///
/// Before any EC2 request it refuses a launch without the static `ah`
/// (`[cloud.aws] plain-base-ah-binary`, [`SessionGuestBinary::prepare`]) and
/// exports the bundle, if any. It then launches the plain base image with
/// only the per-launch SSH access in `UserData` (no enrollment payload, no
/// credential), terminating on a guest-initiated shutdown as a session
/// image does, and over the pinned channel: provisions the instance as the
/// session base image template does ([`provision_session_guest`]),
/// delivers the bundle with [`SESSION_GUEST_ACCOUNT`] as the session
/// account, hands over `request.bootstrap` through the canonical transient
/// handoff ([`hand_over_bootstrap`]) and revokes its own key. The session's
/// keys and pin are then removed: the instance is an enrolling session
/// guest, which the caller waits for and drives as on the image path. Any
/// failure after `RunInstances` terminates the instance.
pub fn launch_aws_plain_session(
    orchestrator: &AwsEc2Orchestrator,
    request: &AwsSessionRequest<'_>,
    options: &PlainSessionOptions<'_>,
) -> Result<AwsPlainSession, AwsDeliveryError> {
    let binary = SessionGuestBinary::prepare(
        orchestrator
            .effective_launch_options(request.launch)
            .plain_base_ah_binary
            .as_deref(),
    )?;
    create_private_dir(options.work_dir)?;
    let bundle = match &options.bundle {
        Some(source) => {
            let path = options.work_dir.join(BUNDLE_FILE);
            Some(
                export_delivery(source.backend, source.delivery, &path)
                    .inspect_err(|_| discard_launch_files(options.work_dir))?,
            )
        }
        None => None,
    };
    let declaration = TargetDeclaration::without_images(format!("aws-ec2/{}", request.region));
    let reached = on_plain_base(
        orchestrator,
        request,
        &PlainChannel {
            work_dir: options.work_dir,
            ssh_port: options.ssh_port,
            reachable_within: options.reachable_within,
        },
        &declaration,
        SESSION_GUEST_ACCOUNT,
        true,
        |target, access| {
            provision_session_guest(target, &binary, options.provisioning_staging)?;
            let report = match (&options.bundle, &bundle) {
                (Some(source), Some(bundle)) => Some(Box::new(deliver(
                    source.backend,
                    source.delivery,
                    bundle,
                    target,
                    options.bundle_staging,
                )?)),
                _ => None,
            };
            hand_over_bootstrap(target, request.bootstrap)?;
            revoke_authorized_key(target, PLAIN_BASE_ADMIN_USER, &access.access.authorized_key)?;
            Ok(report)
        },
    );
    // Handed over or failed, the launch keeps nothing: the session needs no
    // SSH from here on.
    discard_launch_files(options.work_dir);
    let (launched, _target, delivery) = reached?;
    Ok(AwsPlainSession {
        instance_id: launched.instance_id,
        image_id: launched.image.image_id,
        ah_digest: binary.digest().to_string(),
        delivery,
    })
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
