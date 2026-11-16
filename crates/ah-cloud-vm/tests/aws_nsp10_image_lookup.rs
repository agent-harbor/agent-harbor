// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore xvda AKIANSP

//! NSP10: the AWS launcher's lookup of the AH session base image.
//!
//! `test_image_lookup_filters_arch_channel_version` drives
//! `AwsEc2Orchestrator::create_vm_with_launch_options` (the path the
//! operations worker takes) against a recording EC2 endpoint that serves a
//! catalog of AH images of two architectures, two channels and several
//! versions, and asserts which AMI each image reference launches: the
//! `ImageId` of the recorded, parsed `RunInstances` request.
//!
//! Mocks (`allowed_mocks`): the recording endpoint
//! (`ah_cloud_vm::mock_http::MockServer`, reached through the adapter's
//! endpoint override) stands in for EC2, which costs money and cannot run in
//! CI, exactly as in the NSP9 tests. It answers `DescribeImages` the way EC2
//! does for the filters the launcher sends (`Owner=self`, `tag-key`,
//! `architecture`), with items shaped like the EC2 API reference's example
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeImages.html>),
//! and lists the catalog in the order the test gives, so the test can show
//! the choice does not depend on it.
//!
//! Vacuity guards: every launch asserts exactly one `DescribeImages` and one
//! `RunInstances` were recorded and parsed; every refusal asserts no
//! `RunInstances` was sent and that the error lists the candidates. Negative
//! control: a catalog with a single matching image launches that image.
//!
//! `test_image_lookup_skips_deprecated_images` serves the same catalog with
//! some images deprecated (`deprecationTime` in the past, one in the future)
//! and asserts an unpinned reference never launches a deprecated image
//! (`Cloud-VM-Base-Images.md` §1.1, "newest non-deprecated"), a pinned
//! version still does, and a refusal lists the deprecated candidates with
//! that reason. The endpoint lists deprecated images as EC2 does: always to
//! their owner (`Owner=self`), otherwise only with `IncludeDeprecated=true`.
//! Falsifying mutation: ignoring `deprecationTime` in the lookup turns it
//! red (the default reference then launches the deprecated newest image).

mod support;

use std::collections::BTreeMap;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_vm::VmCreateOptions;
use support::{TestLog, parse_form, requests_for};

/// One AMI the recording endpoint serves.
#[derive(Clone)]
struct Ami {
    id: &'static str,
    /// EC2's own `architecture` attribute.
    ec2_arch: &'static str,
    created: &'static str,
    tags: &'static [(&'static str, &'static str)],
    /// EC2's `deprecationTime`, when the image has one.
    deprecated: Option<&'static str>,
}

const fn ami(
    id: &'static str,
    ec2_arch: &'static str,
    created: &'static str,
    tags: &'static [(&'static str, &'static str)],
) -> Ami {
    Ami {
        id,
        ec2_arch,
        created,
        tags,
        deprecated: None,
    }
}

/// `catalog()` with `ids` given `deprecationTime` `at`.
fn deprecating(mut images: Vec<Ami>, ids: &[&str], at: &'static str) -> Vec<Ami> {
    for image in &mut images {
        if ids.contains(&image.id) {
            image.deprecated = Some(at);
        }
    }
    images
}

/// The account's AH images: two architectures, two channels, several
/// versions, one tie on version, one mislabelled image and one without a
/// version.
fn catalog() -> Vec<Ami> {
    vec![
        ami(
            "ami-x86-stable-0501",
            "x86_64",
            "2026-05-01T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.05.01"),
            ],
        ),
        ami(
            "ami-x86-stable-0610",
            "x86_64",
            "2026-06-10T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.06.10"),
            ],
        ),
        // The same version twice: the later `creationDate` wins.
        ami(
            "ami-x86-stable-0610-1430-a",
            "x86_64",
            "2026-06-10T14:30:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.06.10.1430"),
            ],
        ),
        ami(
            "ami-x86-stable-0610-1430-b",
            "x86_64",
            "2026-06-10T14:45:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.06.10.1430"),
            ],
        ),
        // Newer, but on the edge channel.
        ami(
            "ami-x86-edge-0901",
            "x86_64",
            "2026-09-01T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "edge"),
                ("ah-version", "2026.09.01"),
            ],
        ),
        // Newest of all, but mislabelled: tagged aarch64 although EC2 boots
        // it as x86_64. Never launched.
        ami(
            "ami-x86-mislabelled-1201",
            "x86_64",
            "2026-12-01T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "aarch64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.12.01"),
            ],
        ),
        // No version: cannot be ordered, never launched.
        ami(
            "ami-x86-unversioned",
            "x86_64",
            "2026-12-02T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-x86_64"),
                ("ah-arch", "x86_64"),
                ("ah-channel", "stable"),
            ],
        ),
        ami(
            "ami-arm-stable-0610",
            "arm64",
            "2026-06-10T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-aarch64"),
                ("ah-arch", "aarch64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.06.10"),
            ],
        ),
        ami(
            "ami-arm-stable-1001",
            "arm64",
            "2026-10-01T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-aarch64"),
                ("ah-arch", "aarch64"),
                ("ah-channel", "stable"),
                ("ah-version", "2026.10.01"),
            ],
        ),
        ami(
            "ami-arm-edge-0905",
            "arm64",
            "2026-09-05T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-aarch64"),
                ("ah-arch", "aarch64"),
                ("ah-channel", "edge"),
                ("ah-version", "2026.09.05"),
            ],
        ),
        ami(
            "ami-arm-edge-1102",
            "arm64",
            "2026-11-02T10:00:00.000Z",
            &[
                ("ah-name", "agent-harbor-base-aarch64"),
                ("ah-arch", "aarch64"),
                ("ah-channel", "edge"),
                ("ah-version", "2026.11.02"),
            ],
        ),
        // Not an AH image: no `ah-name` tag, so EC2's `tag-key` filter
        // leaves it out.
        ami(
            "ami-ubuntu-plain",
            "x86_64",
            "2026-11-10T10:00:00.000Z",
            &[("Name", "ubuntu-noble")],
        ),
    ]
}

/// A `DescribeImages` response for `images`, as EC2 answers it.
fn describe_images_xml(images: &[Ami]) -> String {
    let mut items = String::new();
    for image in images {
        let tags: String = image
            .tags
            .iter()
            .map(|(k, v)| format!("<item><key>{k}</key><value>{v}</value></item>"))
            .collect();
        let deprecation = image
            .deprecated
            .map(|at| format!("<deprecationTime>{at}</deprecationTime>"))
            .unwrap_or_default();
        items.push_str(&format!(
            "<item><imageId>{}</imageId><imageState>available</imageState>\
             <architecture>{}</architecture><creationDate>{}</creationDate>{deprecation}\
             <rootDeviceType>ebs</rootDeviceType><rootDeviceName>/dev/xvda</rootDeviceName>\
             <tagSet>{tags}</tagSet></item>",
            image.id, image.ec2_arch, image.created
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

/// The images EC2 returns for a parsed `DescribeImages` request: the filters
/// the launcher may send (`tag-key`, `tag:<key>`, `architecture`) applied
/// with EC2's semantics. Every image here is the caller's own, so `Owner`
/// leaves them all in. Deprecated images (a `deprecationTime` at or before
/// now) are listed to their owner (`Owner=self`) whatever `IncludeDeprecated`
/// says, and to anyone else only with `IncludeDeprecated=true`, as the
/// `DescribeImages` reference describes the parameter.
fn ec2_filter(images: &[Ami], form: &BTreeMap<String, String>) -> Vec<Ami> {
    let mut out: Vec<Ami> = images.to_vec();
    let owner_self = (1..)
        .map_while(|n| form.get(&format!("Owner.{n}")))
        .any(|owner| owner == "self");
    let include_deprecated =
        owner_self || form.get("IncludeDeprecated").is_some_and(|v| v == "true");
    let now = chrono::Utc::now();
    out.retain(|image| {
        include_deprecated
            || image.deprecated.is_none_or(|at| {
                chrono::DateTime::parse_from_rfc3339(at).expect("fixture timestamp") > now
            })
    });
    for n in 1.. {
        let Some(name) = form.get(&format!("Filter.{n}.Name")) else {
            break;
        };
        let values: Vec<&str> = (1..)
            .map_while(|v| form.get(&format!("Filter.{n}.Value.{v}")).map(String::as_str))
            .collect();
        out.retain(|image| match name.as_str() {
            "tag-key" => image.tags.iter().any(|(k, _)| values.contains(k)),
            "architecture" => values.contains(&image.ec2_arch),
            tag if tag.starts_with("tag:") => {
                image.tags.iter().any(|(k, v)| *k == &tag["tag:".len()..] && values.contains(v))
            }
            other => panic!("the recording endpoint does not model filter {other}"),
        });
    }
    out
}

fn start_ec2(images: Vec<Ami>) -> MockServer {
    let server = MockServer::start();
    server.route(Method::Post, "/", move |req: &CapturedRequest| {
        let form = parse_form(&req.body);
        match form.get("Action").map(String::as_str) {
            Some("DescribeImages") => {
                CannedResponse::ok_xml(describe_images_xml(&ec2_filter(&images, &form)))
            }
            Some("RunInstances") => CannedResponse::ok_xml(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<RunInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationId>r-0nsp10</reservationId>
  <instancesSet><item><instanceId>i-0nsp10</instanceId>
    <instanceState><code>0</code><name>pending</name></instanceState></item></instancesSet>
</RunInstancesResponse>"#,
            ),
            other => CannedResponse::err(400, format!("unexpected action {other:?}")),
        }
    });
    server
}

fn payload() -> BootstrapPayload {
    BootstrapPayload::new(
        "vm-nsp10",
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
            token: Some("jwt".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

/// Launch `image_ref` against a recording endpoint serving `images`, with
/// `[cloud.aws] architecture` set to `configured_arch`. Returns the launched
/// `ImageId`, or the refusal.
fn launch(
    log: &TestLog,
    images: Vec<Ami>,
    image_ref: &str,
    configured_arch: Option<&str>,
) -> Result<String, String> {
    let server = start_ec2(images);
    let orch = AwsEc2Orchestrator::new(
        AwsCredentials {
            access_key_id: "AKIANSP10LOOKUP".to_string(),
            secret_access_key: "nsp10-lookup-secret".to_string(),
            session_token: None,
            region: "eu-central-1".to_string(),
            expiration: None,
        },
        AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            launch: AwsLaunchOptions {
                architecture: configured_arch.map(str::to_string),
                ..AwsLaunchOptions::default()
            },
            ..AwsEc2Config::default()
        },
    )
    .expect("build the adapter");
    let result = orch.create_vm_with_launch_options(
        &VmCreateOptions {
            name: Some("vm-nsp10"),
            image: image_ref,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        },
        &payload(),
        &BTreeMap::new(),
        Some("op-nsp10"),
        &AwsLaunchOptions::default(),
    );
    let captured = server.captured();
    for req in &captured {
        log.line(format!(
            "{image_ref} (configured {configured_arch:?}): {}",
            String::from_utf8_lossy(&req.body)
        ));
    }
    let describes = requests_for(&captured, "DescribeImages");
    assert_eq!(
        describes.len(),
        1,
        "{image_ref}: one DescribeImages request (log {})",
        log.path().display()
    );
    assert_eq!(
        describes[0].get("Owner.1").map(String::as_str),
        Some("self")
    );
    let runs = requests_for(&captured, "RunInstances");
    match result {
        Ok(id) => {
            assert_eq!(id, "i-0nsp10");
            assert_eq!(runs.len(), 1, "{image_ref}: one RunInstances request");
            let run = &runs[0];
            assert!(
                run.get("UserData").is_some_and(|u| !u.is_empty()),
                "{image_ref}: the launch carries its user data"
            );
            Ok(run.get("ImageId").cloned().expect("RunInstances names an ImageId"))
        }
        Err(err) => {
            assert!(
                runs.is_empty(),
                "{image_ref}: a refused lookup launches nothing, sent {runs:?}"
            );
            let message = err.to_string();
            log.line(format!("{image_ref}: refused: {message}"));
            Err(message)
        }
    }
}

#[test]
fn test_image_lookup_filters_arch_channel_version() {
    let log = TestLog::new("test_image_lookup_filters_arch_channel_version");
    let mut reversed = catalog();
    reversed.reverse();

    // The default reference: x86_64, stable, newest version. The edge image,
    // the aarch64 images, the mislabelled and the unversioned image are all
    // newer and all passed over; the version tie goes to the later image.
    for images in [catalog(), reversed.clone()] {
        assert_eq!(
            launch(&log, images, "default", None).as_deref(),
            Ok("ami-x86-stable-0610-1430-b"),
            "log {}",
            log.path().display()
        );
    }
    assert_eq!(
        launch(&log, catalog(), "agent-harbor-base-x86_64", Some("x86_64")).as_deref(),
        Ok("ami-x86-stable-0610-1430-b")
    );

    // The configured architecture decides the default reference's.
    for images in [catalog(), reversed.clone()] {
        assert_eq!(
            launch(&log, images, "default", Some("arm64")).as_deref(),
            Ok("ami-arm-stable-1001")
        );
    }

    // A channel.
    assert_eq!(
        launch(&log, catalog(), "agent-harbor-base-aarch64@edge", None).as_deref(),
        Ok("ami-arm-edge-1102")
    );
    assert_eq!(
        launch(
            &log,
            reversed.clone(),
            "agent-harbor-base-x86_64@edge",
            None
        )
        .as_deref(),
        Ok("ami-x86-edge-0901")
    );

    // A pinned version, older than the newest.
    assert_eq!(
        launch(&log, catalog(), "agent-harbor-base-x86_64-2026.05.01", None).as_deref(),
        Ok("ami-x86-stable-0501")
    );

    // No match: refused, with the candidates and why each was passed over.
    let refused = launch(&log, catalog(), "agent-harbor-base-x86_64-2027.01.01", None)
        .expect_err("a version nobody published is refused");
    for expected in [
        "no AH base image matches",
        "ah-version=2027.01.01",
        "ami-x86-stable-0501",
        "ami-x86-stable-0610-1430-b",
        "ami-x86-edge-0901",
        "ami-x86-mislabelled-1201",
        "ami-x86-unversioned",
        "no ah-version tag",
    ] {
        assert!(
            refused.contains(expected),
            "the refusal names `{expected}`: {refused}"
        );
    }
    assert!(
        !refused.contains("ami-arm-"),
        "aarch64 images are filtered out by EC2 for an x86_64 lookup: {refused}"
    );
    let refused = launch(&log, catalog(), "agent-harbor-base-aarch64@lts", None)
        .expect_err("no lts image exists");
    assert!(
        refused.contains("ah-channel is `stable`, not `lts`")
            && refused.contains("ah-channel is `edge`, not `lts`"),
        "the refusal says why each candidate was passed over: {refused}"
    );
    let refused = launch(&log, vec![], "default", None).expect_err("an empty account");
    assert!(
        refused.contains("returned no image tagged ah-name"),
        "{refused}"
    );

    // A reference that contradicts the configured architecture is refused
    // before any request is sent.
    let server = start_ec2(catalog());
    let orch = AwsEc2Orchestrator::new(
        AwsCredentials {
            access_key_id: "AKIANSP10LOOKUP".to_string(),
            secret_access_key: "nsp10-lookup-secret".to_string(),
            session_token: None,
            region: "eu-central-1".to_string(),
            expiration: None,
        },
        AwsEc2Config {
            endpoint_override: Some(server.base_url.clone()),
            launch: AwsLaunchOptions {
                architecture: Some("arm64".to_string()),
                ..AwsLaunchOptions::default()
            },
            ..AwsEc2Config::default()
        },
    )
    .unwrap();
    let err = orch
        .create_vm_with_launch_options(
            &VmCreateOptions {
                name: Some("vm-nsp10"),
                image: "agent-harbor-base-x86_64",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: vec![],
                ssh_user: None,
                cloud_init: None,
            },
            &payload(),
            &BTreeMap::new(),
            None,
            &AwsLaunchOptions::default(),
        )
        .expect_err("a contradicting reference is refused");
    assert!(
        err.to_string().contains("[cloud.aws] architecture"),
        "{err}"
    );
    assert!(
        server.captured().is_empty(),
        "nothing was sent for a refused reference"
    );

    // Negative control: with a single matching image, it is picked.
    let single = vec![
        catalog().into_iter().find(|a| a.id == "ami-x86-stable-0501").unwrap(),
        catalog().into_iter().find(|a| a.id == "ami-x86-edge-0901").unwrap(),
        catalog().into_iter().find(|a| a.id == "ami-arm-stable-1001").unwrap(),
    ];
    assert_eq!(
        launch(&log, single, "default", None).as_deref(),
        Ok("ami-x86-stable-0501")
    );
}

#[test]
fn test_image_lookup_skips_deprecated_images() {
    let log = TestLog::new("test_image_lookup_skips_deprecated_images");
    // The two newest stable x86_64 images (the version tie) are deprecated;
    // the next one is deprecated only in the future, so it is still current.
    let past = "2026-07-01T00:00:00.000Z";
    let future = "2099-01-01T00:00:00.000Z";
    let images = deprecating(
        deprecating(
            catalog(),
            &["ami-x86-stable-0610-1430-a", "ami-x86-stable-0610-1430-b"],
            past,
        ),
        &["ami-x86-stable-0610"],
        future,
    );
    let mut reversed = images.clone();
    reversed.reverse();

    // Vacuity guard: without deprecation the same catalog launches the
    // version-tie winner, so the assertions below see the deprecation.
    assert_eq!(
        launch(&log, catalog(), "default", None).as_deref(),
        Ok("ami-x86-stable-0610-1430-b")
    );

    // The newest non-deprecated image, in either listing order; an image
    // deprecated in the future is still current.
    for listed in [images.clone(), reversed] {
        assert_eq!(
            launch(&log, listed.clone(), "default", None).as_deref(),
            Ok("ami-x86-stable-0610"),
            "log {}",
            log.path().display()
        );
        assert_eq!(
            launch(&log, listed, "agent-harbor-base-x86_64", None).as_deref(),
            Ok("ami-x86-stable-0610")
        );
    }

    // A pinned version launches its image, deprecated or not.
    assert_eq!(
        launch(
            &log,
            images.clone(),
            "agent-harbor-base-x86_64-2026.06.10.1430",
            None
        )
        .as_deref(),
        Ok("ami-x86-stable-0610-1430-b")
    );

    // Every stable x86_64 image deprecated: refused, and the refusal lists
    // the deprecated candidates with the reason.
    let all_deprecated = deprecating(
        catalog(),
        &[
            "ami-x86-stable-0501",
            "ami-x86-stable-0610",
            "ami-x86-stable-0610-1430-a",
            "ami-x86-stable-0610-1430-b",
        ],
        past,
    );
    let refused = launch(&log, all_deprecated, "default", None)
        .expect_err("only deprecated stable images: refused");
    for expected in [
        "no AH base image matches",
        "ami-x86-stable-0501",
        "ami-x86-stable-0610-1430-b",
        &format!("deprecated since {past}"),
    ] {
        assert!(
            refused.contains(expected),
            "the refusal names `{expected}`: {refused}"
        );
    }

    // A malformed deprecationTime never puts an image back into the choice.
    let malformed = deprecating(
        catalog(),
        &["ami-x86-stable-0610-1430-a", "ami-x86-stable-0610-1430-b"],
        "not-a-time",
    );
    // The endpoint itself cannot parse it, so serve it to the owner only
    // (which the launcher is): `ec2_filter` keeps every image for Owner=self.
    assert_eq!(
        launch(&log, malformed, "default", None).as_deref(),
        Ok("ami-x86-stable-0610")
    );
}
