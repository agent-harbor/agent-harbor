// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP10 deliverable 3: an AWS account or region without the session base
//! image gets a plain base image and the starting point as a bundle,
//! chosen by the target's declaration (`specs/Cloud-VM-Adapters.md`
//! § "Targets without a session image"; NSP-AREQ7).
//!
//! `e2e_nsp10_plain_ami_plus_bundle_fallback_launch` drives
//! `ah_named_starting_points::aws_delivery::launch_aws_session`, the AWS
//! launcher's production path, twice against a recording EC2 endpoint:
//!
//! - **Negative control.** The account holds a tagged session image: the
//!   launch declares `reusable_images = true`, takes the image path
//!   (`RunInstances` of that image with the session's BI1 payload), makes
//!   no bundle, asks for no plain image and boots nothing.
//! - **Fallback.** The account holds no tagged image: the lookup answers
//!   with none, the launch declares `reusable_images = false`, exports the
//!   session's bundle (the Reprobuild backend over the NSP7 fixture), asks
//!   EC2 for Canonical's Ubuntu 24.04 image (the newest available,
//!   non-deprecated one of the declared series), and launches it with only
//!   the per-launch SSH access in its user data (asserted ≤ 8 KiB, holding
//!   no private client key and no bundle). The local VM standing in for the
//!   instance boots from exactly that user data; the launcher reaches it
//!   over SSH with the host key it pinned, delivers the bundle (NSP7's
//!   `deliver`) and hands the roots to `ubuntu`. Building the delivered
//!   repositories there as `ubuntu` executes no compile action and yields
//!   the exporter's outputs. A connection pinned to another host key is
//!   refused.
//! - **Failure after the launch.** Between the two, a fallback launch whose
//!   instance never answers SSH (the endpoint boots no stand-in) fails
//!   after `RunInstances`: the launched instance is terminated
//!   (`TerminateInstances` of that id) and the launch leaves no bundle, key
//!   or pin in its work directory.
//!
//! The test is gated like NSP7's (`AH_NSP7_VM_GATE=1`, `just
//! test-nsp10-plain-ami-bundle-fallback`): it builds real Reprobuild bundles
//! and boots a QEMU/KVM VM. Off the gate it prints `SKIP-LOUD … NOT RUN`.
//!
//! allowed_mocks: the recording endpoint (`ah_cloud_vm::mock_http`) stands
//! in for EC2, which costs money and cannot run here; it answers
//! `DescribeImages` with EC2's filter semantics (`Owner`, `name` wildcards,
//! `architecture`, `state`, `root-device-type`, `virtualization-type`,
//! `tag-key`, another owner's deprecated images left out without
//! `IncludeDeprecated`) and items shaped like the API reference's
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeImages.html>),
//! records `RunInstances`, and answers `DescribeInstances` with the stand-in's
//! address. A local VM (Canonical's Ubuntu 24.04 cloud image, the same
//! series as the plain AMI, SHA-256 pinned) stands in for the instance; the
//! test joins the two through the launch's user data (the stand-in's
//! cloud-init reads exactly the `UserData` the launcher sent) and address
//! (`127.0.0.1`, the stand-in's forwarded SSH port given to the launcher as
//! its SSH port). Everything else is real: the launcher, `repro`, its
//! bundles, Nix, Git, gcc, QEMU/KVM, cloud-init, OpenSSH, the delivery.

// cspell:ignore AKIANSP noble xvda keygen ahsession

mod nsp7_support;

#[path = "../../ah-cloud-vm/tests/support/mod.rs"]
mod aws_support;

use ah_cache_algebra::protocol::RootRole;
use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_images::{PLAIN_BASE_ADMIN_USER, PLAIN_BASE_OWNER};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_named_starting_points::aws_delivery::{
    AwsDeliveryError, AwsSessionLaunch, AwsSessionRequest, PlainBaseDelivery, launch_aws_session,
};
use ah_named_starting_points::delivery::{DEFAULT_TARGET_STAGING, TargetChannel as _};
use ah_vm::VmCreateOptions;
use aws_support::{parse_form, requests_for};
use base64::Engine as _;
use nsp7_support::*;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The engine's cache decisions that reuse a carried record instead of
/// executing the action (as in NSP7's test).
const REUSED: [&str; 2] = ["cdHit", "cdHybridCutoff"];

/// The account the recording endpoint serves (`Owner=self`).
const ACCOUNT: &str = "111122223333";
/// The session image of the negative control.
const SESSION_IMAGE: &str = "ami-0ahsession20261101";
/// The plain image the fallback must launch.
const EXPECTED_PLAIN: &str = "ami-0noble-amd64-20261017";

/// One AMI the endpoint serves.
#[derive(Clone)]
struct Ami {
    id: &'static str,
    owner: &'static str,
    name: &'static str,
    arch: &'static str,
    created: &'static str,
    state: &'static str,
    root_device_type: &'static str,
    tags: &'static [(&'static str, &'static str)],
    deprecated: Option<&'static str>,
}

const fn canonical(
    id: &'static str,
    name: &'static str,
    arch: &'static str,
    created: &'static str,
) -> Ami {
    Ami {
        id,
        owner: PLAIN_BASE_OWNER,
        name,
        arch,
        created,
        state: "available",
        root_device_type: "ebs",
        tags: &[],
        deprecated: None,
    }
}

/// Canonical's images in the region, with lookalikes that must not launch:
/// an older and a deprecated newer one of the series, another architecture,
/// the minimal flavour, an instance-store build, and an impostor of another
/// owner with the same name, newest of all.
fn public_images() -> Vec<Ami> {
    let mut deprecated = canonical(
        "ami-0noble-amd64-20261115",
        "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20261115",
        "x86_64",
        "2026-11-15T10:00:00.000Z",
    );
    deprecated.deprecated = Some("2026-11-20T00:00:00.000Z");
    let mut instance_store = canonical(
        "ami-0noble-amd64-instance-store",
        "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20261118",
        "x86_64",
        "2026-11-18T10:00:00.000Z",
    );
    instance_store.root_device_type = "instance-store";
    let mut impostor = canonical(
        "ami-0impostor",
        "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20261120",
        "x86_64",
        "2026-11-20T10:00:00.000Z",
    );
    impostor.owner = "444455556666";
    vec![
        canonical(
            "ami-0noble-amd64-20260901",
            "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20260901",
            "x86_64",
            "2026-09-01T10:00:00.000Z",
        ),
        canonical(
            EXPECTED_PLAIN,
            "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-20261017",
            "x86_64",
            "2026-10-17T10:00:00.000Z",
        ),
        deprecated,
        canonical(
            "ami-0noble-arm64-20261118",
            "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-arm64-server-20261118",
            "arm64",
            "2026-11-18T10:00:00.000Z",
        ),
        canonical(
            "ami-0noble-minimal-20261119",
            "ubuntu-minimal/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-minimal-20261119",
            "x86_64",
            "2026-11-19T10:00:00.000Z",
        ),
        instance_store,
        impostor,
    ]
}

/// The account's own images: one without an `ah-name` tag (not a session
/// image), and, with `session_image`, the tagged session base image.
fn own_images(session_image: bool) -> Vec<Ami> {
    let mut images = vec![Ami {
        id: "ami-0self-untagged",
        owner: ACCOUNT,
        name: "team-build-box",
        arch: "x86_64",
        created: "2026-11-02T10:00:00.000Z",
        state: "available",
        root_device_type: "ebs",
        tags: &[("Name", "team-build-box")],
        deprecated: None,
    }];
    if session_image {
        images.push(Ami {
            id: SESSION_IMAGE,
            owner: ACCOUNT,
            name: "agent-harbor-base-x86_64-2026.11.01",
            arch: "x86_64",
            created: "2026-11-01T10:00:00.000Z",
            state: "available",
            root_device_type: "ebs",
            tags: &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.11.01"),
            ],
            deprecated: None,
        });
    }
    images
}

/// `name` matches the `DescribeImages` filter value `pattern` (`*` any
/// run, `?` one character).
fn glob(pattern: &str, name: &str) -> bool {
    fn go(p: &[u8], n: &[u8]) -> bool {
        match (p.first(), n.first()) {
            (None, None) => true,
            (Some(b'*'), _) => go(&p[1..], n) || (!n.is_empty() && go(p, &n[1..])),
            (Some(b'?'), Some(_)) => go(&p[1..], &n[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &n[1..]),
            _ => false,
        }
    }
    go(pattern.as_bytes(), name.as_bytes())
}

/// The images EC2 returns for a parsed `DescribeImages` request.
fn ec2_filter(images: &[Ami], form: &BTreeMap<String, String>) -> Vec<Ami> {
    let owners: Vec<String> = (1..)
        .map_while(|n| form.get(&format!("Owner.{n}")))
        .map(|o| {
            if o == "self" {
                ACCOUNT.to_string()
            } else {
                o.clone()
            }
        })
        .collect();
    let include_deprecated = form.get("IncludeDeprecated").is_some_and(|v| v == "true");
    let now = chrono::Utc::now();
    let mut out: Vec<Ami> = images
        .iter()
        .filter(|i| owners.is_empty() || owners.iter().any(|o| o == i.owner))
        .filter(|i| {
            // Deprecated images: always listed to their owner, to anyone
            // else only with IncludeDeprecated=true.
            i.owner == ACCOUNT && owners.iter().any(|o| o == ACCOUNT)
                || include_deprecated
                || i.deprecated.is_none_or(|at| {
                    chrono::DateTime::parse_from_rfc3339(at).expect("fixture time") > now
                })
        })
        .cloned()
        .collect();
    for n in 1.. {
        let Some(name) = form.get(&format!("Filter.{n}.Name")) else {
            break;
        };
        let values: Vec<&str> = (1..)
            .map_while(|v| form.get(&format!("Filter.{n}.Value.{v}")).map(String::as_str))
            .collect();
        out.retain(|i| match name.as_str() {
            "tag-key" => i.tags.iter().any(|(k, _)| values.contains(k)),
            "architecture" => values.contains(&i.arch),
            "name" => values.iter().any(|p| glob(p, i.name)),
            "state" => values.contains(&i.state),
            "root-device-type" => values.contains(&i.root_device_type),
            "virtualization-type" => values.contains(&"hvm"),
            other => panic!("the recording endpoint does not model filter {other}"),
        });
    }
    out
}

fn describe_images_xml(images: &[Ami]) -> String {
    let mut items = String::new();
    for i in images {
        let tags: String = i
            .tags
            .iter()
            .map(|(k, v)| format!("<item><key>{k}</key><value>{v}</value></item>"))
            .collect();
        let deprecation = i
            .deprecated
            .map(|at| format!("<deprecationTime>{at}</deprecationTime>"))
            .unwrap_or_default();
        items.push_str(&format!(
            "<item><imageId>{}</imageId><imageLocation>{}/{}</imageLocation>\
             <imageState>{}</imageState><imageOwnerId>{}</imageOwnerId><isPublic>{}</isPublic>\
             <architecture>{}</architecture><imageType>machine</imageType><name>{}</name>\
             <creationDate>{}</creationDate>{deprecation}<rootDeviceType>{}</rootDeviceType>\
             <rootDeviceName>/dev/sda1</rootDeviceName><virtualizationType>hvm</virtualizationType>\
             <tagSet>{tags}</tagSet></item>",
            i.id,
            i.owner,
            i.name,
            i.state,
            i.owner,
            i.owner != ACCOUNT,
            i.arch,
            i.name,
            i.created,
            i.root_device_type
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeImagesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <requestId>59dbff89-35bd-4eac-99ed-be587EXAMPLE</requestId>
  <imagesSet>{items}</imagesSet>
</DescribeImagesResponse>"#
    )
}

/// What the endpoint knows: the instance it launched and the stand-in VM
/// booted for it.
#[derive(Default)]
struct Launched {
    instance: Option<(String, String)>,
    stand_in: Option<VmProcess>,
}

/// A recording EC2 endpoint. A `RunInstances` of one of Canonical's images
/// boots the stand-in VM from the request's `UserData`, its SSH port
/// forwarded to `stand_in_port` (with `None`, nothing is booted: an instance
/// that never answers SSH); `DescribeInstances` then reports the instance
/// running at `127.0.0.1`.
struct RecordingEc2 {
    server: MockServer,
    launched: Arc<Mutex<Launched>>,
}

impl RecordingEc2 {
    fn start(session_image: bool, stand_in_port: Option<u16>) -> Self {
        let mut images = own_images(session_image);
        images.extend(public_images());
        let launched = Arc::new(Mutex::new(Launched::default()));
        let state = launched.clone();
        let server = MockServer::start();
        server.route(Method::Post, "/", move |req: &CapturedRequest| {
            let form = parse_form(&req.body);
            match form.get("Action").map(String::as_str) {
                Some("DescribeImages") => {
                    CannedResponse::ok_xml(describe_images_xml(&ec2_filter(&images, &form)))
                }
                Some("RunInstances") => {
                    let image = form.get("ImageId").cloned().unwrap_or_default();
                    let plain = images.iter().any(|i| i.id == image && i.owner == PLAIN_BASE_OWNER);
                    let id = if plain { "i-0nsp10plain" } else { "i-0nsp10image" };
                    let mut state = state.lock().expect("state");
                    state.instance = Some((id.to_string(), image));
                    if let Some(stand_in_port) = stand_in_port.filter(|_| plain) {
                        let user_data = base64::engine::general_purpose::STANDARD
                            .decode(form.get("UserData").map(String::as_bytes).unwrap_or_default())
                            .expect("UserData is base64");
                        let user_data = String::from_utf8(user_data).expect("UserData is text");
                        note(format!("[nsp10] booting the stand-in instance from the launch's user data ({} bytes)", user_data.len()));
                        state.stand_in = Some(VmProcess::start("nsp10-instance", &user_data, stand_in_port));
                    }
                    CannedResponse::ok_xml(format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<RunInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationId>r-0nsp10</reservationId>
  <instancesSet><item><instanceId>{id}</instanceId>
    <instanceState><code>0</code><name>pending</name></instanceState></item></instancesSet>
</RunInstancesResponse>"#
                    ))
                }
                Some("DescribeInstances") => {
                    let state = state.lock().expect("state");
                    let item = match &state.instance {
                        Some((id, image)) => format!(
                            "<item><instanceId>{id}</instanceId><imageId>{image}</imageId>\
                             <instanceState><code>16</code><name>running</name></instanceState>\
                             <architecture>x86_64</architecture>\
                             <privateIpAddress>10.0.0.5</privateIpAddress><ipAddress>127.0.0.1</ipAddress></item>"
                        ),
                        None => String::new(),
                    };
                    CannedResponse::ok_xml(format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationSet><item><reservationId>r-0nsp10</reservationId><instancesSet>{item}</instancesSet></item></reservationSet>
</DescribeInstancesResponse>"#
                    ))
                }
                Some("TerminateInstances") => CannedResponse::ok_xml(
                    r#"<?xml version="1.0" encoding="UTF-8"?><TerminateInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/"><instancesSet/></TerminateInstancesResponse>"#,
                ),
                other => CannedResponse::err(400, format!("unexpected action {other:?}")),
            }
        });
        Self { server, launched }
    }

    fn orchestrator(&self) -> AwsEc2Orchestrator {
        AwsEc2Orchestrator::new(
            AwsCredentials {
                access_key_id: "AKIANSP10FALLBACK".to_string(),
                secret_access_key: "nsp10-fallback-not-a-secret".to_string(),
                session_token: None,
                region: "eu-central-1".to_string(),
                expiration: None,
            },
            AwsEc2Config {
                endpoint_override: Some(self.server.base_url.clone()),
                ..AwsEc2Config::default()
            },
        )
        .expect("the adapter")
    }

    fn requests(&self, action: &str) -> Vec<BTreeMap<String, String>> {
        requests_for(&self.server.captured(), action)
    }

    fn take_stand_in(&self) -> Option<VmProcess> {
        self.launched.lock().expect("state").stand_in.take()
    }
}

/// The session's BI1 payload: what the image path launches with.
fn payload() -> BootstrapPayload {
    BootstrapPayload::new(
        "vm-nsp10-session",
        "org-nsp10",
        "proj-nsp10",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "nsp10".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.net:8443".to_string(),
            fleet_url: Some("https://ah.example.net:4433".to_string()),
            server_spiffe_id: "spiffe://ah.local/ah/serve/nsp10".to_string(),
            server_tls_pin_sha256: "cd".repeat(32),
            method: EnrollmentMethod::JwtToken,
            token: Some("nsp10-enrollment-jwt".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

/// Launch the session against `ec2` the way the AWS launcher does.
fn launch(
    ec2: &RecordingEc2,
    fixture: &Fixture,
    work_dir: &Path,
    ssh_port: u16,
    reachable_within: Duration,
) -> Result<AwsSessionLaunch, AwsDeliveryError> {
    let orchestrator = ec2.orchestrator();
    let bootstrap = payload();
    let tags = BTreeMap::from([("ah-lease-id".to_string(), "lease-nsp10".to_string())]);
    let delivery = fixture.delivery();
    let started = std::time::Instant::now();
    let result = launch_aws_session(
        &orchestrator,
        &AwsSessionRequest {
            region: "eu-central-1",
            vm: VmCreateOptions {
                name: Some("nsp10-session"),
                image: "default",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: vec![],
                ssh_user: None,
                cloud_init: None,
            },
            bootstrap: &bootstrap,
            tags: &tags,
            idempotency_token: Some("op-nsp10"),
            launch: &AwsLaunchOptions::default(),
        },
        &PlainBaseDelivery {
            backend: &fixture.backend,
            delivery: &delivery,
            work_dir,
            ssh_port,
            reachable_within,
            staging: DEFAULT_TARGET_STAGING,
        },
    );
    note(format!(
        "[nsp10] launch_aws_session: {} after {:?}",
        match &result {
            Ok(AwsSessionLaunch::Image { .. }) => "image path".to_string(),
            Ok(AwsSessionLaunch::PlainBase { .. }) => "plain base + bundle".to_string(),
            Err(e) => format!("failed: {e}"),
        },
        started.elapsed()
    ));
    result
}

fn decoded_user_data(run: &BTreeMap<String, String>) -> String {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(run.get("UserData").expect("RunInstances carries UserData"))
        .expect("base64");
    String::from_utf8(bytes).expect("text")
}

/// The key field of an OpenSSH public key line.
fn key_field(line: &str) -> String {
    line.split_whitespace().nth(1).unwrap_or("").to_string()
}

/// With no tagged image the launcher requests the plain base image, and the
/// starting point reaches the instance as a bundle, which then builds
/// without recompiling; with a tagged image it takes the image path and
/// delivers no bundle.
/// @tag nsp10
/// @tag e2e
#[test]
fn e2e_nsp10_plain_ami_plus_bundle_fallback_launch() {
    if !gate("e2e_nsp10_plain_ami_plus_bundle_fallback_launch") {
        return;
    }
    let fixture = fixture(true);

    // ── Negative control: the account holds the session image. ──
    let ec2 = RecordingEc2::start(true, Some(free_port()));
    let image_work = fixture.base.path().join("launch-with-image");
    match launch(&ec2, &fixture, &image_work, 22, Duration::from_secs(600))
        .expect("the image path launches")
    {
        AwsSessionLaunch::Image {
            declaration,
            instance_id,
            image_id,
        } => {
            assert_eq!(declaration.name, "aws-ec2/eu-central-1");
            assert_eq!(declaration.reusable_images, Some(true));
            assert_eq!(instance_id, "i-0nsp10image");
            assert_eq!(image_id, SESSION_IMAGE);
        }
        other => panic!("a tagged image takes the image path: {other:?}"),
    }
    let describes = ec2.requests("DescribeImages");
    assert_eq!(
        describes.len(),
        1,
        "only the session image lookup: {describes:?}"
    );
    assert_eq!(
        describes[0].get("Owner.1").map(String::as_str),
        Some("self")
    );
    let runs = ec2.requests("RunInstances");
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].get("ImageId").map(String::as_str),
        Some(SESSION_IMAGE)
    );
    let bi1 = decoded_user_data(&runs[0]);
    assert!(
        bi1.contains("nsp10-enrollment-jwt") && !bi1.contains("ssh_keys"),
        "the image path carries the enrollment payload, not plain-base access: {bi1}"
    );
    assert!(
        !image_work.exists(),
        "the image path wrote no bundle and minted no keys"
    );
    assert!(
        ec2.take_stand_in().is_none(),
        "the image path booted no plain instance"
    );
    assert!(ec2.requests("TerminateInstances").is_empty());
    drop(ec2);

    // ── A fallback whose instance never answers: terminated, nothing kept. ──
    // The instance is launched (the plain base path was taken) but nothing
    // listens on its SSH port, so the bounded wait fails after `RunInstances`.
    let ec2 = RecordingEc2::start(false, None);
    let failed_work = fixture.base.path().join("launch-unreachable");
    let unreachable_port = free_port();
    match launch(
        &ec2,
        &fixture,
        &failed_work,
        unreachable_port,
        Duration::from_secs(15),
    ) {
        Err(AwsDeliveryError::AfterLaunch {
            instance_id,
            terminated,
            error,
        }) => {
            assert_eq!(instance_id, "i-0nsp10plain");
            assert_eq!(terminated, "ok");
            assert!(
                matches!(*error, AwsDeliveryError::Unreachable { .. }),
                "{error}"
            );
        }
        other => panic!("an unreachable instance fails after the launch: {other:?}"),
    }
    assert_eq!(ec2.requests("RunInstances").len(), 1);
    let terminations = ec2.requests("TerminateInstances");
    assert_eq!(terminations.len(), 1, "{terminations:?}");
    assert_eq!(
        terminations[0].get("InstanceId.1").map(String::as_str),
        Some("i-0nsp10plain"),
        "the launched instance is the one terminated"
    );
    for kept in [
        "session.bundle",
        "id_ed25519",
        "id_ed25519.pub",
        "host_ed25519_key",
        "known_hosts",
    ] {
        assert!(
            !failed_work.join(kept).exists(),
            "a failed launch leaves no {kept} behind"
        );
    }
    drop(ec2);

    // ── The fallback: no tagged image in the account. ──
    let port = free_port();
    let ec2 = RecordingEc2::start(false, Some(port));
    let work = fixture.base.path().join("launch-plain");
    let launched = launch(&ec2, &fixture, &work, port, Duration::from_secs(600));
    let stand_in = ec2.take_stand_in();
    let launched = launched.unwrap_or_else(|e| {
        panic!(
            "the fallback launch failed: {e}; serial: {:?}",
            stand_in.as_ref().map(VmProcess::serial_log)
        )
    });
    let AwsSessionLaunch::PlainBase {
        declaration,
        lookup_reason,
        instance_id,
        image_id,
        target,
        report,
    } = launched
    else {
        panic!("no tagged image takes the bundle path: {launched:?}");
    };
    note(format!("[nsp10] the session image lookup: {lookup_reason}"));
    assert_eq!(declaration.reusable_images, Some(false));
    assert!(
        lookup_reason.contains("no image tagged ah-name"),
        "{lookup_reason}"
    );
    assert_eq!(instance_id, "i-0nsp10plain");
    assert_eq!(image_id, EXPECTED_PLAIN);

    // The launcher asked for its session image, then for the declared plain
    // base, and launched the newest available non-deprecated image of it.
    let describes = ec2.requests("DescribeImages");
    assert_eq!(describes.len(), 2, "{describes:?}");
    assert_eq!(
        describes[0].get("Owner.1").map(String::as_str),
        Some("self")
    );
    let plain = &describes[1];
    assert_eq!(
        plain.get("Owner.1").map(String::as_str),
        Some(PLAIN_BASE_OWNER)
    );
    assert_eq!(
        plain.get("Filter.1.Value.1").map(String::as_str),
        Some("ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-amd64-server-*")
    );
    assert!(!plain.contains_key("IncludeDeprecated"));
    let runs = ec2.requests("RunInstances");
    assert_eq!(runs.len(), 1);
    assert_eq!(
        runs[0].get("ImageId").map(String::as_str),
        Some(EXPECTED_PLAIN)
    );
    assert!(
        ec2.requests("TerminateInstances").is_empty(),
        "a delivered instance is kept"
    );

    // The user data: small, in band, the access and nothing else.
    let user_data = decoded_user_data(&runs[0]);
    note(format!(
        "[nsp10] plain base user data: {} bytes",
        user_data.len()
    ));
    assert!(
        user_data.len() <= ah_cloud_bootstrap::AWS_MAX_IN_BAND_USER_DATA_BYTES as usize,
        "{} bytes",
        user_data.len()
    );
    let (head, body) = user_data.split_once('\n').expect("lines");
    assert_eq!(head, "#cloud-config");
    let config: serde_json::Value = serde_json::from_str(body).expect("the cloud-config is JSON");
    let client_public = std::fs::read_to_string(work.join("id_ed25519.pub")).expect("client key");
    let client_private = std::fs::read_to_string(work.join("id_ed25519")).expect("client key");
    assert_eq!(
        config["ssh_authorized_keys"],
        serde_json::json!([client_public.trim()])
    );
    let host_public = config["ssh_keys"]["ed25519_public"].as_str().expect("host key").to_string();
    assert_eq!(config["ssh_genkeytypes"], serde_json::json!([]));
    let private_body: String = client_private.lines().filter(|l| !l.starts_with("-----")).collect();
    assert!(
        !user_data.replace('\n', "").contains(&private_body),
        "the client's private key is not in the user data"
    );
    assert!(
        !user_data.contains("nsp10-enrollment-jwt"),
        "no enrollment payload"
    );
    assert!(
        !work.join("host_ed25519_key").exists(),
        "the launcher keeps no copy of the instance's private host key"
    );
    assert!(
        !work.join("session.bundle").exists(),
        "the executor's copy of the bundle is removed after the delivery"
    );
    let pin = std::fs::read_to_string(work.join("known_hosts")).expect("pin");
    assert_eq!(
        key_field(pin.split_once(' ').map(|(_, k)| k).unwrap_or("")),
        key_field(&host_public)
    );

    // The delivery ran as NSP7's, and handed the roots to the session's
    // account.
    assert_eq!(report.owner.as_deref(), Some(PLAIN_BASE_ADMIN_USER));
    assert_eq!(target.session_account(), Some(PLAIN_BASE_ADMIN_USER));
    assert_eq!(target.user, PLAIN_BASE_ADMIN_USER);
    // The launcher's own channel is the pinned one: its known-hosts file is
    // the launch's pin, under the alias it names, so it never trusts a key
    // on first use.
    assert_eq!(
        target.known_hosts.as_deref(),
        Some(work.join("known_hosts").as_path()),
        "the launcher connects through its pin"
    );
    let alias = target.host_key_alias.clone().expect("the pin's alias");
    assert!(pin.starts_with(&format!("{alias} ssh-ed25519 ")), "{pin}");
    note(format!(
        "[nsp10] restore output:\n{}",
        report.restore_output
    ));
    let activate = report.manifest.activate.clone().expect("an activation script");
    let mut vm = PlainVm {
        process: stand_in.expect("the stand-in instance was booted"),
        target: (*target).clone(),
    };

    // The instance presents exactly the pinned host key, and a connection
    // pinned to another key is refused.
    let keys = vm.sh(
        // The file may end without a newline: print it as one line.
        "printf '%s\\n' \"$(cat /etc/ssh/ssh_host_ed25519_key.pub)\"; ls /etc/ssh/ | grep -c '_key$'",
    );
    let mut lines = keys.stdout.lines();
    assert_eq!(
        key_field(lines.next().unwrap_or("")),
        key_field(&host_public),
        "{keys:?}"
    );
    assert_eq!(
        lines.next().map(str::trim),
        Some("1"),
        "one host key only: {keys:?}"
    );
    let other = work.join("other-host-key");
    run(
        std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&other),
        "ssh-keygen",
    );
    let other_public = std::fs::read_to_string(other.with_extension("pub")).expect("pub");
    let wrong_pin = work.join("known_hosts.wrong");
    std::fs::write(
        &wrong_pin,
        format!(
            "{} ssh-ed25519 {}\n",
            target.host_key_alias.as_deref().expect("an alias"),
            key_field(&other_public)
        ),
    )
    .expect("wrong pin");
    let mut wrong = target.clone();
    wrong.known_hosts = Some(wrong_pin);
    let refused = wrong.run("echo reached");
    assert!(
        !refused.as_ref().is_ok_and(|o| o.stdout.contains("reached")),
        "a host whose key is not the pinned one is never talked to: {refused:?}"
    );

    // Every root, and everything in it, is the session account's.
    for root in &report.manifest.roots {
        let owned = vm.sh(&format!(
            "stat -c %U '{p}'; find '{p}' ! -user {PLAIN_BASE_ADMIN_USER} -print -quit",
            p = root.path
        ));
        assert_eq!(
            owned.stdout.trim(),
            PLAIN_BASE_ADMIN_USER,
            "the {:?} root {} belongs to {PLAIN_BASE_ADMIN_USER}: {owned:?}",
            root.role,
            root.path
        );
    }
    let ws_root = report
        .manifest
        .roots
        .iter()
        .find(|r| r.role == RootRole::Workspace)
        .expect("a workspace root");
    assert_eq!(ws_root.path, fixture.workspace.display().to_string());
    let gamma = vm.sh(&format!(
        "[ -e '{}/gamma' ] && echo GAMMA-PRESENT || echo gamma-absent",
        fixture.workspace.display()
    ));
    assert!(gamma.stdout.contains("gamma-absent"), "{gamma:?}");

    // The session's builds, as the session's account: nothing compiles, and
    // the outputs are the exporter's.
    for repo in REMAINING {
        let (status, output, report_json) = vm.build_as(
            &activate,
            &fixture.workspace,
            repo,
            Some(PLAIN_BASE_ADMIN_USER),
        );
        assert_eq!(
            status, 0,
            "the build of {repo} on the instance failed:\n{output}"
        );
        let actions = evidence(&report_json.expect("a build report"));
        note(format!("[nsp10] {repo} on the instance: {actions:?}"));
        assert!(
            actions.iter().any(|a| a.id == format!("{repo}-compile")),
            "the report lists {repo}'s compile: {actions:?}"
        );
        for action in &actions {
            assert!(
                !action.launched && REUSED.contains(&action.decision.as_str()),
                "{repo}: {} executed on the instance ({} {}): zero executed compile actions expected",
                action.id,
                action.decision,
                action.miss
            );
        }
        let sum = vm.sh(&format!(
            "sha256sum '{}' | cut -d' ' -f1",
            fixture.workspace.join(repo).join(output_of(repo)).display()
        ));
        assert_eq!(
            format!("sha256:{}", sum.stdout.trim()),
            fixture.output_digest(repo),
            "{repo}'s output on the instance is the exporter's"
        );
    }
}
