// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recording EC2 endpoint's catalog and answers, shared by the NSP10
//! tests that stand a local VM in for an instance
//! (`nsp10_plain_ami_bundle_fallback`, and by path
//! `crates/ah-cli/tests/nsp10_plain_ami_fallback.rs`).
//!
//! allowed_mocks: this stands in for EC2, which costs money and cannot run
//! here. `DescribeImages` is answered with EC2's filter semantics (`Owner`,
//! `ImageId`, `name` wildcards, `architecture`, `state`, `root-device-type`,
//! `virtualization-type`, `tag-key`, another owner's deprecated images left
//! out without `IncludeDeprecated`) and items shaped like the API
//! reference's
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeImages.html>);
//! the instance answers follow
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_RunInstances.html>,
//! `API_DescribeInstances.html` and `API_TerminateInstances.html`.

// cspell:ignore noble ahsession

#![allow(dead_code)]

use ah_cloud_vm::aws_images::PLAIN_BASE_OWNER;
use base64::Engine as _;
use std::collections::BTreeMap;

/// The account the recording endpoint serves (`Owner=self`).
pub const ACCOUNT: &str = "111122223333";
/// The session image of the negative control.
pub const SESSION_IMAGE: &str = "ami-0ahsession20261101";
/// The plain image the fallback must launch.
pub const EXPECTED_PLAIN: &str = "ami-0noble-amd64-20261017";

/// One AMI the endpoint serves.
#[derive(Clone)]
pub struct Ami {
    pub id: &'static str,
    pub owner: &'static str,
    pub name: &'static str,
    pub arch: &'static str,
    pub created: &'static str,
    pub state: &'static str,
    pub root_device_type: &'static str,
    pub tags: &'static [(&'static str, &'static str)],
    pub deprecated: Option<&'static str>,
}

pub const fn canonical(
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
pub fn public_images() -> Vec<Ami> {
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
pub fn own_images(session_image: bool) -> Vec<Ami> {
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
pub fn glob(pattern: &str, name: &str) -> bool {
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
pub fn ec2_filter(images: &[Ami], form: &BTreeMap<String, String>) -> Vec<Ami> {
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
    let ids: Vec<&str> = (1..)
        .map_while(|n| form.get(&format!("ImageId.{n}")).map(String::as_str))
        .collect();
    let include_deprecated = form.get("IncludeDeprecated").is_some_and(|v| v == "true");
    let now = chrono::Utc::now();
    let mut out: Vec<Ami> = images
        .iter()
        .filter(|i| owners.is_empty() || owners.iter().any(|o| o == i.owner))
        .filter(|i| ids.is_empty() || ids.contains(&i.id))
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

pub fn describe_images_xml(images: &[Ami]) -> String {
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

pub fn decoded_user_data(run: &BTreeMap<String, String>) -> String {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(run.get("UserData").expect("RunInstances carries UserData"))
        .expect("base64");
    String::from_utf8(bytes).expect("text")
}

/// The key field of an OpenSSH public key line.
pub fn key_field(line: &str) -> String {
    line.split_whitespace().nth(1).unwrap_or("").to_string()
}

/// A `RunInstances` answer for `instance_id`, still `pending`.
pub fn run_instances_xml(instance_id: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<RunInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationId>r-0nsp10</reservationId>
  <instancesSet><item><instanceId>{instance_id}</instanceId>
    <instanceState><code>0</code><name>pending</name></instanceState></item></instancesSet>
</RunInstancesResponse>"#
    )
}

/// A `DescribeInstances` answer listing each `(instance, image)` as running
/// at `127.0.0.1` (where the stand-in's SSH port is forwarded).
pub fn describe_instances_xml(instances: &[(String, String)]) -> String {
    let items: String = instances
        .iter()
        .map(|(id, image)| {
            format!(
                "<item><instanceId>{id}</instanceId><imageId>{image}</imageId>\
                 <instanceState><code>16</code><name>running</name></instanceState>\
                 <architecture>x86_64</architecture>\
                 <privateIpAddress>10.0.0.5</privateIpAddress><ipAddress>127.0.0.1</ipAddress></item>"
            )
        })
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<DescribeInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/">
  <reservationSet><item><reservationId>r-0nsp10</reservationId><instancesSet>{items}</instancesSet></item></reservationSet>
</DescribeInstancesResponse>"#
    )
}

/// A `TerminateInstances` answer.
pub const TERMINATE_INSTANCES_XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?><TerminateInstancesResponse xmlns="http://ec2.amazonaws.com/doc/2016-11-15/"><instancesSet/></TerminateInstancesResponse>"#;
