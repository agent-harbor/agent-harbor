// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AWS launcher's lookup of the Agent Harbor session base image.
//!
//! A launch whose image is not an explicit `ami-…` id names the AH base image
//! by reference (`specs/Cloud-VM-Base-Images.md` §1, §2.2): the `default`
//! sentinel, `agent-harbor-base-<arch>` (the newest image of a channel),
//! `agent-harbor-base-<arch>-<version>` (one version), each optionally
//! suffixed `@<channel>`. [`BaseImageRequest::from_image_ref`] turns that into
//! an architecture, a channel and an optional version, and
//! [`select_base_image`] picks the AMI from a `DescribeImages` answer by the
//! tags the session base image template applies
//! (`infra/packer/aws-session-base.pkr.hcl`):
//!
//! | Tag          | Value                                                  |
//! | ------------ | ------------------------------------------------------ |
//! | `ah-name`    | `agent-harbor-base-<arch>`                             |
//! | `ah-arch`    | `<arch>` (`x86_64` or `aarch64`)                       |
//! | `ah-channel` | `edge`, `stable` or `lts`                              |
//! | `ah-version` | `YYYY.MM.DD[.HHMM]`                                    |
//!
//! An image matches when every tag agrees with the request and EC2's own
//! `architecture` attribute is the requested architecture too (EC2 says
//! `arm64` for `aarch64`): the tag is what the image was published as, the
//! attribute is what it boots as, and an image whose two disagree is
//! mislabelled and never launched. Among the matches the newest `ah-version`
//! wins, compared numerically field by field (so `2026.06.10.1430` is newer
//! than `2026.06.10`); equal versions are ordered by `creationDate` (newest
//! first) and then by image id, so the choice never depends on the order EC2
//! lists images in. When nothing matches, the error lists every candidate
//! `DescribeImages` returned with the reason it was passed over.
//!
//! A reference that does not pin a version means the newest NON-deprecated
//! image (`Cloud-VM-Base-Images.md` §1.1): an image whose `deprecationTime`
//! is at or before now is passed over, and listed with that reason when
//! nothing else matches. A pinned `agent-harbor-base-<arch>-<version>` still
//! launches its image, deprecated or not. EC2 always lists the caller's own
//! deprecated images for `Owner=self`, whatever `IncludeDeprecated` says
//! ([DescribeImages](https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeImages.html),
//! [AMI deprecation](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/ami-deprecate.html)),
//! so the decision is made here, on the timestamp, and not by the request.

use std::cmp::Ordering;
use std::collections::BTreeMap;

use ah_vm::VmError;
use chrono::{DateTime, Utc};

/// The tag naming the base image family, `agent-harbor-base-<arch>`.
pub const TAG_AH_NAME: &str = "ah-name";
/// The tag naming the image's architecture in AH's vocabulary.
pub const TAG_AH_ARCH: &str = "ah-arch";
/// The tag naming the promotion channel (`Cloud-VM-Base-Images.md` §2.2).
pub const TAG_AH_CHANNEL: &str = "ah-channel";
/// The tag naming the image version, `YYYY.MM.DD[.HHMM]`.
pub const TAG_AH_VERSION: &str = "ah-version";

/// The prefix of every AH base image name.
pub const BASE_IMAGE_PREFIX: &str = "agent-harbor-base-";

/// The architectures AH publishes base images for (`Cloud-VM-Base-Images.md`
/// §1), in AH's vocabulary.
pub const BASE_IMAGE_ARCHITECTURES: &[&str] = &["x86_64", "aarch64"];

/// The promotion channels (`Cloud-VM-Base-Images.md` §2.2).
pub const BASE_IMAGE_CHANNELS: &[&str] = &["edge", "stable", "lts"];

/// The channel a reference without `@<channel>` asks for.
pub const DEFAULT_CHANNEL: &str = "stable";

/// The architecture the `default` sentinel resolves to when the host's
/// `[cloud.aws] architecture` names none.
pub const DEFAULT_ARCHITECTURE: &str = "x86_64";

/// The parts of a `DescribeImages` item the launcher uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ec2Image {
    /// `imageId`.
    pub image_id: String,
    /// `rootDeviceName`, which a root-volume block device mapping addresses.
    pub root_device_name: Option<String>,
    /// `architecture` (`x86_64`, `arm64`, …), as EC2 reports it.
    pub architecture: Option<String>,
    /// `creationDate` (ISO 8601).
    pub creation_date: Option<String>,
    /// `deprecationTime` (ISO 8601), when the image has one: the image is
    /// deprecated from that moment on.
    pub deprecation_time: Option<String>,
    /// `tagSet`.
    pub tags: BTreeMap<String, String>,
}

/// What a launch asks of the AH base image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseImageRequest {
    /// `x86_64` or `aarch64`.
    pub arch: String,
    /// `edge`, `stable` or `lts`.
    pub channel: String,
    /// The exact `ah-version`, or `None` for the newest one.
    pub version: Option<String>,
}

impl BaseImageRequest {
    /// The request an image reference makes. `configured_architecture` is the
    /// host's `[cloud.aws] architecture` (`x86_64` or `arm64`); it supplies
    /// the architecture of the `default` sentinel and must agree with an
    /// architecture the reference names.
    pub fn from_image_ref(
        image_ref: &str,
        configured_architecture: Option<&str>,
    ) -> Result<Self, VmError> {
        let refuse = |why: String| {
            VmError::OperationFailed(format!(
                "image reference `{image_ref}` is neither an `ami-…` id nor an AH base image \
                 reference (`default`, `agent-harbor-base-<arch>[-<version>][@<channel>]`): {why}"
            ))
        };
        let configured = configured_architecture.map(ah_architecture);
        let (name, channel) = match image_ref.trim().split_once('@') {
            Some((name, channel)) => (name.trim(), Some(channel.trim())),
            None => (image_ref.trim(), None),
        };
        let channel = channel.unwrap_or(DEFAULT_CHANNEL);
        if !BASE_IMAGE_CHANNELS.contains(&channel) {
            return Err(refuse(format!(
                "unknown channel `{channel}` (expected one of {BASE_IMAGE_CHANNELS:?})"
            )));
        }

        let (arch, version) = if name.is_empty() || name == "default" {
            (None, None)
        } else if let Some(rest) = name.strip_prefix(BASE_IMAGE_PREFIX) {
            // The architecture may itself contain `_` (`x86_64`) but never
            // `-`, so the first `-` separates it from the version.
            match rest.split_once('-') {
                Some((arch, version)) => (Some(arch), Some(version)),
                None => (Some(rest), None),
            }
        } else {
            return Err(refuse("unrecognized name".to_string()));
        };

        let arch = match (arch.map(ah_architecture), configured) {
            (Some(named), Some(configured)) if named != configured => {
                return Err(refuse(format!(
                    "it names architecture `{named}` but `[cloud.aws] architecture` is \
                     `{configured}`"
                )));
            }
            (Some(named), _) => named,
            (None, Some(configured)) => configured,
            (None, None) => DEFAULT_ARCHITECTURE.to_string(),
        };
        if !BASE_IMAGE_ARCHITECTURES.contains(&arch.as_str()) {
            return Err(refuse(format!(
                "unknown architecture `{arch}` (expected one of {BASE_IMAGE_ARCHITECTURES:?})"
            )));
        }
        if let Some(version) = version {
            if parse_version(version).is_none() {
                return Err(refuse(format!(
                    "version `{version}` is not of the form YYYY.MM.DD[.HHMM]"
                )));
            }
        }
        Ok(Self {
            arch,
            channel: channel.to_string(),
            version: version.map(str::to_string),
        })
    }

    /// The `ah-name` an image of this request carries.
    pub fn family_name(&self) -> String {
        format!("{BASE_IMAGE_PREFIX}{}", self.arch)
    }

    fn describe(&self) -> String {
        format!(
            "{}={}, {}={}, {}={}, {}",
            TAG_AH_NAME,
            self.family_name(),
            TAG_AH_ARCH,
            self.arch,
            TAG_AH_CHANNEL,
            self.channel,
            match &self.version {
                Some(version) => format!("{TAG_AH_VERSION}={version}"),
                None => format!("the newest {TAG_AH_VERSION}"),
            }
        )
    }
}

/// `arm64` (EC2's word) is `aarch64` (AH's); every other value is kept.
pub fn ah_architecture(arch: &str) -> String {
    match arch.trim() {
        "arm64" => "aarch64".to_string(),
        other => other.to_string(),
    }
}

/// A `YYYY.MM.DD[.HHMM]` version as its numeric fields, or `None` when it is
/// not of that form.
pub fn parse_version(version: &str) -> Option<Vec<u32>> {
    let fields: Vec<&str> = version.split('.').collect();
    if !(3..=4).contains(&fields.len()) {
        return None;
    }
    let widths = [4usize, 2, 2, 4];
    fields
        .iter()
        .zip(widths)
        .map(|(field, width)| {
            (field.len() == width && field.bytes().all(|b| b.is_ascii_digit()))
                .then(|| field.parse::<u32>().ok())
                .flatten()
        })
        .collect()
}

/// Why `image` does not answer `request` at `now`, or `None` when it does.
fn mismatch(request: &BaseImageRequest, image: &Ec2Image, now: DateTime<Utc>) -> Option<String> {
    let tag = |key: &str| image.tags.get(key).map(String::as_str);
    let family = request.family_name();
    match tag(TAG_AH_NAME) {
        Some(name) if name == family => {}
        Some(name) => return Some(format!("{TAG_AH_NAME} is `{name}`, not `{family}`")),
        None => return Some(format!("no {TAG_AH_NAME} tag")),
    }
    match tag(TAG_AH_ARCH) {
        Some(arch) if arch == request.arch => {}
        Some(arch) => return Some(format!("{TAG_AH_ARCH} is `{arch}`, not `{}`", request.arch)),
        None => return Some(format!("no {TAG_AH_ARCH} tag")),
    }
    match image.architecture.as_deref().map(ah_architecture) {
        Some(arch) if arch == request.arch => {}
        Some(arch) => {
            return Some(format!(
                "EC2 reports architecture `{arch}` although it is tagged `{}`",
                request.arch
            ));
        }
        None => return Some("EC2 reports no architecture".to_string()),
    }
    match tag(TAG_AH_CHANNEL) {
        Some(channel) if channel == request.channel => {}
        Some(channel) => {
            return Some(format!(
                "{TAG_AH_CHANNEL} is `{channel}`, not `{}`",
                request.channel
            ));
        }
        None => return Some(format!("no {TAG_AH_CHANNEL} tag")),
    }
    let Some(version) = tag(TAG_AH_VERSION) else {
        return Some(format!("no {TAG_AH_VERSION} tag"));
    };
    if parse_version(version).is_none() {
        return Some(format!(
            "{TAG_AH_VERSION} `{version}` is not of the form YYYY.MM.DD[.HHMM]"
        ));
    }
    match &request.version {
        Some(wanted) if wanted != version => {
            return Some(format!("{TAG_AH_VERSION} is `{version}`, not `{wanted}`"));
        }
        // A pinned version launches its image, deprecated or not.
        Some(_) => return None,
        None => {}
    }
    deprecated_reason(image, now)
}

/// Why `image` counts as deprecated at `now`, or `None` when it does not.
///
/// EC2 deprecates an image at its `deprecationTime`: from that moment on it is
/// deprecated, before it the image is current. A `deprecationTime` that does
/// not parse as an RFC 3339 timestamp is treated as deprecated, so a malformed
/// answer never puts an image back into the `newest` choice.
fn deprecated_reason(image: &Ec2Image, now: DateTime<Utc>) -> Option<String> {
    let raw = image.deprecation_time.as_deref()?.trim();
    match DateTime::parse_from_rfc3339(raw) {
        Ok(at) if at.with_timezone(&Utc) <= now => Some(format!(
            "deprecated since {raw} (only a pinned {TAG_AH_VERSION} launches a deprecated image)"
        )),
        Ok(_) => None,
        Err(_) => Some(format!(
            "deprecationTime `{raw}` is not a timestamp, so it is treated as deprecated"
        )),
    }
}

/// The deterministic order of matching images: newest version first, then
/// newest `creationDate`, then image id.
fn newest_first(a: &Ec2Image, b: &Ec2Image) -> Ordering {
    let version = |image: &Ec2Image| {
        image
            .tags
            .get(TAG_AH_VERSION)
            .and_then(|v| parse_version(v))
            .unwrap_or_default()
    };
    version(b)
        .cmp(&version(a))
        .then_with(|| b.creation_date.cmp(&a.creation_date))
        .then_with(|| a.image_id.cmp(&b.image_id))
}

/// One line of a refusal's candidate list.
fn candidate_line(image: &Ec2Image, why: &str) -> String {
    let tag = |key: &str| image.tags.get(key).map(String::as_str).unwrap_or("-");
    format!(
        "  {} ({}={}, {}={}, architecture={}, {}={}, {}={}): {}",
        image.image_id,
        TAG_AH_NAME,
        tag(TAG_AH_NAME),
        TAG_AH_ARCH,
        tag(TAG_AH_ARCH),
        image.architecture.as_deref().unwrap_or("-"),
        TAG_AH_CHANNEL,
        tag(TAG_AH_CHANNEL),
        TAG_AH_VERSION,
        tag(TAG_AH_VERSION),
        why
    )
}

/// The image `request` launches from among `images` (a `DescribeImages`
/// answer), or an error that lists every candidate and why it was passed
/// over. Deprecation is judged against the current time
/// ([`select_base_image_at`]).
pub fn select_base_image(
    request: &BaseImageRequest,
    images: Vec<Ec2Image>,
) -> Result<Ec2Image, VmError> {
    select_base_image_at(request, images, Utc::now())
}

/// [`select_base_image`], judging deprecation against `now`.
pub fn select_base_image_at(
    request: &BaseImageRequest,
    images: Vec<Ec2Image>,
    now: DateTime<Utc>,
) -> Result<Ec2Image, VmError> {
    let mut matching = Vec::new();
    let mut passed_over = Vec::new();
    for image in images {
        match mismatch(request, &image, now) {
            None => matching.push(image),
            Some(why) => passed_over.push((image, why)),
        }
    }
    matching.sort_by(newest_first);
    if let Some(image) = matching.into_iter().next() {
        return Ok(image);
    }
    passed_over.sort_by(|(a, _), (b, _)| a.image_id.cmp(&b.image_id));
    let candidates = if passed_over.is_empty() {
        "DescribeImages returned no image tagged ah-name in this account and region".to_string()
    } else {
        let lines: Vec<String> =
            passed_over.iter().map(|(image, why)| candidate_line(image, why)).collect();
        format!("candidates:\n{}", lines.join("\n"))
    };
    Err(VmError::OperationFailed(format!(
        "no AH base image matches {}; {candidates}. Publish the session base image \
         (infra/packer/aws-session-base.pkr.hcl) to this account and region, or launch an \
         explicit `ami-…` id.",
        request.describe()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_parse_into_requests() {
        let req = |r: &str, cfg: Option<&str>| BaseImageRequest::from_image_ref(r, cfg);
        assert_eq!(
            req("default", None).unwrap(),
            BaseImageRequest {
                arch: "x86_64".into(),
                channel: "stable".into(),
                version: None
            }
        );
        assert_eq!(req("default", Some("arm64")).unwrap().arch, "aarch64");
        let pinned = req("agent-harbor-base-aarch64-2026.06.10.1430@edge", None).unwrap();
        assert_eq!(pinned.arch, "aarch64");
        assert_eq!(pinned.channel, "edge");
        assert_eq!(pinned.version.as_deref(), Some("2026.06.10.1430"));
        assert_eq!(
            req("agent-harbor-base-x86_64", Some("x86_64")).unwrap().version,
            None
        );
        for bad in [
            "ubuntu-noble",
            "agent-harbor-base-riscv64",
            "agent-harbor-base-x86_64@nightly",
            "agent-harbor-base-x86_64-2026.6.10",
            "agent-harbor-base-x86_64-latest",
        ] {
            assert!(req(bad, None).is_err(), "{bad} must be refused");
        }
        assert!(
            req("agent-harbor-base-x86_64", Some("arm64")).is_err(),
            "a reference that contradicts the configured architecture is refused"
        );
    }

    /// EC2 filters `DescribeImages` by `architecture` on its side, so a
    /// faithful endpoint never returns an image of another architecture and
    /// the end-to-end lookup test cannot reach this check. Here the answer
    /// holds one image whose tags all say `aarch64` while EC2 boots it as
    /// `x86_64` (as a lenient endpoint, or one that ignored the filter,
    /// would return it): it is refused, never launched.
    #[test]
    fn an_image_whose_tags_and_ec2_architecture_disagree_is_refused() {
        let request = BaseImageRequest::from_image_ref("agent-harbor-base-aarch64", None).unwrap();
        let image = |id: &str, ec2_arch: &str| Ec2Image {
            image_id: id.to_string(),
            architecture: Some(ec2_arch.to_string()),
            creation_date: Some("2026-11-01T00:00:00.000Z".to_string()),
            tags: [
                (TAG_AH_NAME, "agent-harbor-base-aarch64"),
                (TAG_AH_ARCH, "aarch64"),
                (TAG_AH_CHANNEL, "stable"),
                (TAG_AH_VERSION, "2026.11.01"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            ..Ec2Image::default()
        };
        let err = select_base_image(&request, vec![image("ami-mislabelled", "x86_64")])
            .expect_err("an x86_64 image tagged aarch64 is never launched");
        let err = err.to_string();
        assert!(
            err.contains("ami-mislabelled")
                && err
                    .contains("EC2 reports architecture `x86_64` although it is tagged `aarch64`"),
            "{err}"
        );
        // Positive control: the same tags on an arm64 image are picked.
        let picked = select_base_image(
            &request,
            vec![
                image("ami-mislabelled", "x86_64"),
                image("ami-arm", "arm64"),
            ],
        )
        .expect("the correctly labelled image is picked");
        assert_eq!(picked.image_id, "ami-arm");
    }

    #[test]
    fn versions_compare_numerically_and_hhmm_is_newer() {
        assert!(parse_version("2026.06.10.1430") > parse_version("2026.06.10"));
        assert!(parse_version("2026.10.01") > parse_version("2026.09.30"));
        assert_eq!(parse_version("2026.06"), None);
        assert_eq!(parse_version("2026.06.1x"), None);
    }
}
