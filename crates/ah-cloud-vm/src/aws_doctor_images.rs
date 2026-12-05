// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah:managed` AMIs and snapshots, as the doctor lists them
//! (`specs/Cloud-VM-AWS-Account-Contract.md`, "Known gap: images and snapshots
//! are outside the ledger", and "The doctor").
//!
//! `CreateImage` tags the image and its snapshots at creation (AWP2), but the
//! per-run ledger does not record them, so they are found in the account:
//! `DescribeImages` with `Owner.1=self` and `DescribeSnapshots` with
//! `OwnerId.1=self`, each filtered by `tag:<prefix>managed=true`
//! (<https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeImages.html>,
//! <https://docs.aws.amazon.com/AWSEC2/latest/APIReference/API_DescribeSnapshots.html>).
//!
//! This is the doctor's listing only, kept in its own module so that the
//! audit and reap commands' listing (AWP3's other half) can replace or share
//! it when the two are merged.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use ah_vm::VmError;

use crate::aws_tags::{DEADLINE_TAG, MANAGED_TAG, RUN_TAG};

/// One managed image or snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagedArtifact {
    /// `image` or `snapshot`.
    pub kind: String,
    /// `ami-…` or `snap-…`.
    pub id: String,
    /// Its `<prefix>run` tag.
    pub run: Option<String>,
    /// Its `<prefix>deadline` tag, as written.
    pub deadline: Option<String>,
}

impl ManagedArtifact {
    /// The deadline tag parsed (any RFC 3339 form, as the reaper accepts).
    pub fn deadline_at(&self) -> Option<DateTime<Utc>> {
        self.deadline
            .as_deref()
            .and_then(|d| DateTime::parse_from_rfc3339(d).ok())
            .map(|d| d.with_timezone(&Utc))
    }
}

/// A query: `(action, params)` to the EC2 Query API's response body.
pub type Ec2Query<'a> = &'a dyn Fn(&str, Vec<(String, String)>) -> Result<String, VmError>;

/// Every `<prefix>managed=true` image and snapshot this account owns in the
/// adapter's region, images first.
pub fn list_managed_images_and_snapshots(
    query: Ec2Query<'_>,
    tag_prefix: &str,
) -> Result<Vec<ManagedArtifact>, VmError> {
    let filter = |owner_key: &str| {
        vec![
            (owner_key.to_string(), "self".to_string()),
            (
                "Filter.1.Name".to_string(),
                format!("tag:{tag_prefix}{MANAGED_TAG}"),
            ),
            ("Filter.1.Value.1".to_string(), "true".to_string()),
        ]
    };
    let mut out = Vec::new();
    for (kind, action, owner_key, set, id_tag) in [
        ("image", "DescribeImages", "Owner.1", "imagesSet", "imageId"),
        (
            "snapshot",
            "DescribeSnapshots",
            "OwnerId.1",
            "snapshotSet",
            "snapshotId",
        ),
    ] {
        let body = query(action, filter(owner_key))?;
        out.extend(
            parse_items(&body, set, id_tag)
                .map_err(|e| VmError::OperationFailed(format!("ec2 {action}: {e}")))?
                .into_iter()
                .map(|(id, tags)| ManagedArtifact {
                    kind: kind.to_string(),
                    id,
                    run: tags.get(&format!("{tag_prefix}{RUN_TAG}")).cloned(),
                    deadline: tags.get(&format!("{tag_prefix}{DEADLINE_TAG}")).cloned(),
                }),
        );
    }
    Ok(out)
}

/// An item's id and tags.
type TaggedItem = (String, BTreeMap<String, String>);

/// The `(id, tags)` of every `item` directly under `<set>`.
fn parse_items(body: &str, set: &str, id_tag: &str) -> Result<Vec<TaggedItem>, String> {
    let doc = roxmltree::Document::parse(body).map_err(|e| format!("not XML: {e}"))?;
    let Some(set) = doc.descendants().find(|n| n.has_tag_name(set)) else {
        return Ok(Vec::new());
    };
    let text = |node: roxmltree::Node<'_, '_>, name: &str| {
        node.children()
            .find(|c| c.has_tag_name(name))
            .and_then(|c| c.text())
            .map(|t| t.trim().to_string())
    };
    let mut out = Vec::new();
    for item in set.children().filter(|n| n.has_tag_name("item")) {
        let id = text(item, id_tag).ok_or_else(|| format!("an item has no <{id_tag}>"))?;
        let mut tags = BTreeMap::new();
        if let Some(tag_set) = item.children().find(|c| c.has_tag_name("tagSet")) {
            for tag in tag_set.children().filter(|n| n.has_tag_name("item")) {
                if let Some(key) = text(tag, "key") {
                    tags.insert(key, text(tag, "value").unwrap_or_default());
                }
            }
        }
        out.push((id, tags));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_images_and_snapshots_with_their_run_and_deadline() {
        let query = |action: &str, params: Vec<(String, String)>| -> Result<String, VmError> {
            assert!(params.contains(&("Filter.1.Name".into(), "tag:ah:managed".into())));
            Ok(match action {
                "DescribeImages" => {
                    assert!(params.contains(&("Owner.1".into(), "self".into())));
                    "<DescribeImagesResponse><imagesSet><item><imageId>ami-1</imageId><tagSet>\
                     <item><key>ah:run</key><value>r1</value></item>\
                     <item><key>ah:deadline</key><value>2026-12-05T10:00:00Z</value></item>\
                     </tagSet></item></imagesSet></DescribeImagesResponse>"
                        .to_string()
                }
                _ => {
                    assert!(params.contains(&("OwnerId.1".into(), "self".into())));
                    "<DescribeSnapshotsResponse><snapshotSet><item><snapshotId>snap-1</snapshotId>\
                     </item></snapshotSet></DescribeSnapshotsResponse>"
                        .to_string()
                }
            })
        };
        let listed = list_managed_images_and_snapshots(&query, "ah:").unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, "ami-1");
        assert_eq!(listed[0].run.as_deref(), Some("r1"));
        assert!(listed[0].deadline_at().is_some());
        assert_eq!(listed[1].kind, "snapshot");
        assert_eq!(listed[1].deadline, None);
    }
}
