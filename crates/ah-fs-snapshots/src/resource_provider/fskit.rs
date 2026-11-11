// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AgentHarborFS-FSKit resource provider (macOS) — Task-Resource-Management M2
//! and AgentHarborFS/FsKit-Resource-Management.md §1.
//!
//! # Identity mechanism (R3)
//!
//! - **Owning branch (R3.1)** is the backing-image path component
//!   `agentharborfs-fskit-<branch>`: production per-branch images live in a tempdir
//!   named for the branch. [`fskit_owning_branch_from_path`] recovers it.
//! - **`ah-owner` (R3.2)** is the backing image living under the AH cache dir
//!   (`…/.cache/agent-harbor/…`) — the scope inventory filters on.
//!
//! # Inventory sources
//!
//! `inventory` enumerates leaked attachments via `hdiutil info -plist` (parsed
//! purely, below), scoped to backing images under the AH cache dir — catching
//! attachments that are *attached but not mounted* and hence invisible to
//! `mount(8)`. The live `mount(8)` table and the `livefsd` registry are the
//! complementary sources for the mount/registration resources; the pure,
//! deterministic core exercised in tests is the `hdiutil` attachment parse,
//! which is what makes a *leaked* attachment (no DB row) reclaimable.
//!
//! `recover` delegates to the M0 privileged-daemon reset
//! (`DaemonClient::reset_fskitd`) — the gated `killall fskitd` escalation that
//! cures descriptor exhaustion (F2) and phantom registrations (F1/F3) without a
//! reboot.

use std::sync::Arc;
use std::time::SystemTime;

use ah_fs_snapshots_traits::{Error, Result};

use super::{
    CommandRunner, DestroyOutcome, DiscoveredResource, OwnerTags, ProviderHealth, RecoverOutcome,
    ReestablishOutcome, ReestablishTarget, ResourceHandle, ResourcePlan, ResourceProvider,
    ResourceProviderKind, SystemCommandRunner, is_absent_error, validate_embeddable_branch_id,
};

/// The tempdir prefix that carries the owning-branch id in an FSKit backing
/// path (R3.1).
pub const FSKIT_BACKING_PREFIX: &str = "agentharborfs-fskit-";
/// The AH cache-dir marker that scopes an FSKit backing image to this
/// deployment (R3.2).
pub const AH_CACHE_MARKER: &str = "/.cache/agent-harbor/";
/// `fskitd`'s default soft descriptor limit; at/above this we treat the
/// control plane as descriptor-exhausted. Mirrors the daemon's
/// `FSKITD_FD_WARN_THRESHOLD_DEFAULT`.
pub const FSKITD_FD_WARN_THRESHOLD_DEFAULT: usize = 200;

/// One image from `hdiutil info -plist`: its backing `image-path` and the
/// `/dev/*` entries it exposes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HdiutilImage {
    /// The backing `image-path`.
    pub image_path: String,
    /// The `dev-entry` values under `system-entities`.
    pub dev_entries: Vec<String>,
}

impl HdiutilImage {
    /// The whole-disk `/dev/diskN` entry (falls back to the first entry).
    pub fn whole_disk_dev(&self) -> Option<String> {
        self.dev_entries
            .iter()
            .find(|d| is_whole_disk(d))
            .or_else(|| self.dev_entries.first())
            .cloned()
    }
}

/// A leaked/attached FSKit backing image discovered under the AH cache dir.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FskitAttachment {
    /// The backing `image-path`.
    pub image_path: String,
    /// The whole-disk device to detach, when present.
    pub dev_entry: Option<String>,
    /// The owning-branch id recovered from the path (R3.1).
    pub owning_branch_id: Option<String>,
}

/// True for a whole-disk device path like `/dev/disk7` (no slice suffix).
fn is_whole_disk(dev: &str) -> bool {
    match dev.strip_prefix("/dev/disk") {
        Some(rest) => !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

/// Recover the owning-branch id from an FSKit backing path (R3.1): the path
/// component after the `agentharborfs-fskit-` prefix.
pub fn fskit_owning_branch_from_path(image_path: &str) -> Option<String> {
    image_path
        .split('/')
        .find_map(|component| component.strip_prefix(FSKIT_BACKING_PREFIX))
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

/// Fetch the value node paired with `key` in a plist `<dict>` element. plist
/// dicts are a flat sequence of alternating `<key>`/value element pairs.
fn dict_get<'a, 'input>(
    dict: roxmltree::Node<'a, 'input>,
    key: &str,
) -> Option<roxmltree::Node<'a, 'input>> {
    let mut iter = dict.children().filter(roxmltree::Node::is_element);
    loop {
        let k = iter.next()?;
        let v = iter.next()?;
        if k.tag_name().name() == "key" && k.text() == Some(key) {
            return Some(v);
        }
    }
}

/// Parse `hdiutil info -plist` output (an XML property list) into its images.
///
/// Pure and deterministic — no `plutil`, no process spawn — so a captured
/// fixture round-trips in a unit test on any host.
pub fn parse_hdiutil_info_plist(xml: &str) -> Result<Vec<HdiutilImage>> {
    // `hdiutil info -plist` emits a `<!DOCTYPE … DTD PLIST 1.0 …>`, so DTDs must
    // be permitted (roxmltree rejects them by default). The DTD is external and
    // carries no entities we expand, so this is safe.
    let opts = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..roxmltree::ParsingOptions::default()
    };
    let doc = roxmltree::Document::parse_with_options(xml, opts)
        .map_err(|e| Error::provider(format!("failed to parse hdiutil plist: {e}")))?;
    // <plist><dict> … </dict></plist>
    let root_dict = doc
        .root_element()
        .children()
        .find(|n| n.is_element() && n.tag_name().name() == "dict")
        .ok_or_else(|| Error::provider("hdiutil plist has no root <dict>"))?;

    let Some(images_array) = dict_get(root_dict, "images") else {
        // No images key ⇒ nothing attached.
        return Ok(Vec::new());
    };

    let mut images = Vec::new();
    for image_dict in images_array
        .children()
        .filter(|n| n.is_element() && n.tag_name().name() == "dict")
    {
        let Some(path) = dict_get(image_dict, "image-path").and_then(|n| n.text()) else {
            continue;
        };
        let mut dev_entries = Vec::new();
        if let Some(entities) = dict_get(image_dict, "system-entities") {
            for entity in
                entities.children().filter(|n| n.is_element() && n.tag_name().name() == "dict")
            {
                if let Some(dev) = dict_get(entity, "dev-entry").and_then(|n| n.text()) {
                    dev_entries.push(dev.to_string());
                }
            }
        }
        images.push(HdiutilImage {
            image_path: path.to_string(),
            dev_entries,
        });
    }
    Ok(images)
}

/// Filter parsed images to the ones Agent Harbor's FSKit provider created and
/// map each to its R3 identity — independent of any DB row.
///
/// Ownership is BOTH halves of the R3 marker
/// (`specs/Task-Resource-Management.md` § R3: "an FSKit backing path under the
/// AH cache dir + `agentharborfs-fskit-<id>` tempdir prefix"): a backing path
/// under the cache dir that carries no `agentharborfs-fskit-<id>` component is
/// not a branch attachment and is never ours to reap. Filtering on the cache
/// dir alone claimed every image under any `.cache/agent-harbor/`, such as the
/// AgentHarborFS test filesystem `scripts/test-filesystems-config.sh` attaches
/// at `~/.cache/agent-harbor/fskit_backing.dmg`: a daemon's reconciler then
/// quarantined it as an unknown resource and tried to detach the developer's
/// live mount (`hdiutil: couldn't eject "diskN" - Resource busy`), and
/// `daemon_reconcilers_without_substrates` caught it doing so.
pub fn fskit_attachments_in_cache(
    images: &[HdiutilImage],
    cache_marker: &str,
) -> Vec<FskitAttachment> {
    images
        .iter()
        .filter(|img| img.image_path.contains(cache_marker))
        .filter_map(|img| {
            let owning_branch_id = fskit_owning_branch_from_path(&img.image_path)?;
            Some(FskitAttachment {
                image_path: img.image_path.clone(),
                dev_entry: img.whole_disk_dev(),
                owning_branch_id: Some(owning_branch_id),
            })
        })
        .collect()
}

/// Parse the whole-disk device from `hdiutil attach -nomount` stdout (the first
/// `/dev/diskN` token on any line).
pub fn parse_hdiutil_attach_dev(stdout: &str) -> Option<String> {
    stdout.split_whitespace().find(|tok| is_whole_disk(tok)).map(|s| s.to_string())
}

/// Decide FSKit control-plane health from a probe (pure). Degraded when
/// `fskitd` is near its descriptor limit (F2) or phantom registrations exist
/// (F1/F3).
pub fn fskit_health_from_probe(
    fskitd_fd_count: usize,
    fd_warn_threshold: usize,
    phantom_count: usize,
) -> ProviderHealth {
    let mut reasons = Vec::new();
    if fskitd_fd_count >= fd_warn_threshold {
        reasons.push(format!(
            "fskitd holding {fskitd_fd_count} descriptors (>= {fd_warn_threshold})"
        ));
    }
    if phantom_count > 0 {
        reasons.push(format!("{phantom_count} phantom livefsd registration(s)"));
    }
    if reasons.is_empty() {
        ProviderHealth::Ok
    } else {
        ProviderHealth::Degraded(reasons.join("; "))
    }
}

/// The AH cache dir FSKit backing images live under (`…/.cache/agent-harbor`).
fn ah_cache_dir() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|c| c.join("agent-harbor"))
}

/// The AgentHarborFS-FSKit resource provider.
pub struct FskitResourceProvider {
    runner: Arc<dyn CommandRunner>,
}

impl Default for FskitResourceProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FskitResourceProvider {
    /// Create a provider over the real system commands.
    pub fn new() -> Self {
        Self {
            runner: Arc::new(SystemCommandRunner),
        }
    }

    /// Create a provider over an injected command runner (tests).
    pub fn with_runner(runner: Arc<dyn CommandRunner>) -> Self {
        Self { runner }
    }

    /// Pure inventory core: turn `hdiutil info -plist` output into discovered
    /// attachment resources, scoped to the cache dir. Exercised directly in
    /// tests; the async `inventory` gathers the plist and file mtimes then
    /// calls this.
    pub fn attachments_from_hdiutil_plist(
        &self,
        plist_xml: &str,
        cache_marker: &str,
    ) -> Result<Vec<DiscoveredResource>> {
        let images = parse_hdiutil_info_plist(plist_xml)?;
        let attachments = fskit_attachments_in_cache(&images, cache_marker);
        Ok(attachments
            .into_iter()
            .map(|att| {
                // Identity is the device we would detach; fall back to the
                // backing path when the device is unknown.
                let identity = att.dev_entry.clone().unwrap_or_else(|| att.image_path.clone());
                let creation_time =
                    std::fs::metadata(&att.image_path).and_then(|m| m.modified()).ok();
                DiscoveredResource {
                    kind: ResourceProviderKind::AgentHarborFsFskit,
                    resource_kind: "attachment".to_string(),
                    identity,
                    owning_branch_id: att.owning_branch_id,
                    // ah-owner is the cache-dir scope, not a per-deployment tag.
                    deployment_id: None,
                    lease_id: None,
                    lease_expires_at: None,
                    creation_time,
                    // An attachment (child of the backing image, parent of a
                    // mount): mount=0, attachment=1, image=2.
                    teardown_rank: 1,
                }
            })
            .collect())
    }
}

#[async_trait::async_trait]
impl ResourceProvider for FskitResourceProvider {
    fn kind(&self) -> ResourceProviderKind {
        ResourceProviderKind::AgentHarborFsFskit
    }

    fn plan(&self, branch_id: &str) -> ResourcePlan {
        // The backing image path carries the branch id (R3.1) and lives under
        // the AH cache dir (R3.2).
        let base = ah_cache_dir().unwrap_or_else(|| std::path::PathBuf::from("/tmp/agent-harbor"));
        let planned = base.join(format!("{FSKIT_BACKING_PREFIX}{branch_id}")).join("backing.img");
        ResourcePlan {
            branch_id: branch_id.to_string(),
            kind: ResourceProviderKind::AgentHarborFsFskit,
            resource_kind: "attachment".to_string(),
            planned_name: planned.to_string_lossy().into_owned(),
            idempotency_token: format!("fskit:attachment:{branch_id}"),
        }
    }

    async fn create(&self, plan: &ResourcePlan, owner: &OwnerTags) -> Result<ResourceHandle> {
        validate_embeddable_branch_id(&plan.branch_id)?;

        // Idempotent (R2): if an attachment already exists for this branch, do
        // not re-attach.
        let existing = self.inventory(&owner.deployment_id).await?;
        if let Some(found) = existing
            .iter()
            .find(|r| r.owning_branch_id.as_deref() == Some(plan.branch_id.as_str()))
        {
            return Ok(ResourceHandle {
                kind: ResourceProviderKind::AgentHarborFsFskit,
                resource_kind: "attachment".to_string(),
                identity: found.identity.clone(),
                token: plan.idempotency_token.clone(),
                owning_branch_id: owner.branch_id.clone(),
                deployment_id: owner.deployment_id.clone(),
            });
        }

        // Attach the (pool-provisioned) backing image read-write without
        // mounting; the backing path already stamps the R3 identity.
        let out = self.runner.run(
            "hdiutil",
            &["attach", "-nomount", "-owners", "on", &plan.planned_name],
        );
        if !out.success {
            return Err(Error::provider(format!(
                "hdiutil attach {} failed: {}",
                plan.planned_name,
                out.stderr.trim()
            )));
        }
        let identity =
            parse_hdiutil_attach_dev(&out.stdout).unwrap_or_else(|| plan.planned_name.clone());
        Ok(ResourceHandle {
            kind: ResourceProviderKind::AgentHarborFsFskit,
            resource_kind: "attachment".to_string(),
            identity,
            token: plan.idempotency_token.clone(),
            owning_branch_id: owner.branch_id.clone(),
            deployment_id: owner.deployment_id.clone(),
        })
    }

    async fn inventory(&self, _deployment_id: &str) -> Result<Vec<DiscoveredResource>> {
        // FSKit's `ah-owner` (R3.2) is the AH cache-dir scope, so inventory
        // filters on the cache marker rather than a per-deployment tag.
        let out = self.runner.run("hdiutil", &["info", "-plist"]);
        if !out.success {
            // `hdiutil` missing / not macOS ⇒ nothing to reconcile here.
            return Ok(Vec::new());
        }
        self.attachments_from_hdiutil_plist(&out.stdout, AH_CACHE_MARKER)
    }

    async fn destroy(&self, target: &DiscoveredResource) -> Result<DestroyOutcome> {
        // A mount is torn down with a clean `umount` (never forced — forcing
        // creates the zombie, FsKit-Resource-Management.md A3); an attachment is
        // detached.
        let out = if target.resource_kind == "mount" {
            self.runner.run("umount", &[&target.identity])
        } else {
            self.runner.run("hdiutil", &["detach", &target.identity])
        };
        if out.success {
            Ok(DestroyOutcome::Destroyed)
        } else if is_absent_error(&out.stderr) {
            Ok(DestroyOutcome::AlreadyGone)
        } else {
            Err(Error::snapshot_cleanup(format!(
                "fskit destroy {} failed: {}",
                target.identity,
                out.stderr.trim()
            )))
        }
    }

    fn creation_time(&self, resource: &DiscoveredResource) -> Option<SystemTime> {
        resource.creation_time
    }

    async fn health(&self) -> ProviderHealth {
        // Probe fskitd's descriptor pressure; phantom detection needs the
        // livefsd registry and is left to the daemon's richer detection (M0),
        // so here we surface the descriptor-exhaustion signal (F2).
        let Some(pid) = self
            .runner
            .run("pgrep", &["-x", "fskitd"])
            .stdout
            .split_whitespace()
            .next()
            .map(str::to_string)
        else {
            return ProviderHealth::Ok;
        };
        let fd_count = self
            .runner
            .run("lsof", &["-p", &pid])
            .stdout
            .lines()
            .filter(|l| l.contains("CHR"))
            .count();
        fskit_health_from_probe(fd_count, FSKITD_FD_WARN_THRESHOLD_DEFAULT, 0)
    }

    async fn recover(&self) -> Result<RecoverOutcome> {
        // Delegate to the M0 privileged-daemon reset. The daemon is root; it
        // performs the gated `killall fskitd` + registry clear + attachment
        // reclaim.
        #[cfg(unix)]
        {
            use ah_fs_snapshots_daemon::client::{DaemonClient, DaemonError};
            let client = DaemonClient::new();
            match client.reset_fskitd(false) {
                Ok(msg) => {
                    // The daemon's no-op message says nothing was warranted.
                    if msg.to_ascii_lowercase().contains("no")
                        && msg.to_ascii_lowercase().contains("warrant")
                    {
                        Ok(RecoverOutcome::NoActionNeeded(msg))
                    } else {
                        Ok(RecoverOutcome::Recovered(msg))
                    }
                }
                Err(DaemonError::DaemonError(msg)) => {
                    // A refusal (e.g. a live mount present) is not a hard error;
                    // surface it as "no action taken".
                    Ok(RecoverOutcome::NoActionNeeded(msg))
                }
                Err(other) => Err(Error::provider(format!(
                    "fskit recover: could not reach the privileged daemon: {other}"
                ))),
            }
        }
        #[cfg(not(unix))]
        {
            Ok(RecoverOutcome::NotSupported)
        }
    }

    async fn durable_data_present(&self, target: &ReestablishTarget) -> Result<bool> {
        // The durable data is the backing disk image at the planned path; it
        // survives a reboot even though the attachment/mount does not.
        Ok(super::durable_path_present(&target.planned_name))
    }

    async fn reestablish(&self, target: &ReestablishTarget) -> Result<ReestablishOutcome> {
        // Re-attach the durable backing image WITHOUT mounting (the same
        // idempotent attach `create` performs), so a branch is usable again
        // after a reboot with no manual re-provisioning. If an attachment is
        // already present for this branch, this is a no-op.
        let existing = self.inventory(&target.deployment_id).await?;
        if existing
            .iter()
            .any(|r| r.owning_branch_id.as_deref() == Some(target.branch_id.as_str()))
        {
            return Ok(ReestablishOutcome::AlreadyEstablished);
        }
        let out = self.runner.run(
            "hdiutil",
            &["attach", "-nomount", "-owners", "on", &target.planned_name],
        );
        if !out.success {
            // Treat an already-attached image as success (idempotent).
            if is_absent_error(&out.stderr) || out.stderr.to_ascii_lowercase().contains("resource")
            {
                return Ok(ReestablishOutcome::AlreadyEstablished);
            }
            return Err(Error::provider(format!(
                "hdiutil attach {} failed: {}",
                target.planned_name,
                out.stderr.trim()
            )));
        }
        let identity =
            parse_hdiutil_attach_dev(&out.stdout).unwrap_or_else(|| target.planned_name.clone());
        Ok(ReestablishOutcome::Reestablished(identity))
    }
}

#[cfg(test)]
mod tests {
    use super::super::CommandResult;
    use super::*;

    /// A captured-shape `hdiutil info -plist` fixture: one AH cache-dir image
    /// with a branch-carrying tempdir, and one unrelated user disk image.
    const HDIUTIL_FIXTURE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>images</key>
	<array>
		<dict>
			<key>image-path</key>
			<string>/Users/dev/.cache/agent-harbor/agentharborfs-fskit-ah_42_1700000000_7/backing.img</string>
			<key>system-entities</key>
			<array>
				<dict>
					<key>dev-entry</key>
					<string>/dev/disk7</string>
				</dict>
				<dict>
					<key>dev-entry</key>
					<string>/dev/disk7s1</string>
				</dict>
			</array>
		</dict>
		<dict>
			<key>image-path</key>
			<string>/Users/dev/Downloads/SomeInstaller.dmg</string>
			<key>system-entities</key>
			<array>
				<dict>
					<key>dev-entry</key>
					<string>/dev/disk9</string>
				</dict>
			</array>
		</dict>
	</array>
</dict>
</plist>
"#;

    /// M2 verification: the FSKit provider enumerates leaked attachments via
    /// `hdiutil info` output independent of any DB row, mapping backing path →
    /// identity. Parses a captured plist fixture (no live leaked attachments
    /// required).
    #[test]
    fn test_fskit_inventory_lists_attachments_by_backing_path() {
        let images = parse_hdiutil_info_plist(HDIUTIL_FIXTURE).expect("parse plist");
        assert_eq!(images.len(), 2, "both attached images are parsed");

        // Only the image under the AH cache dir is AH-owned (R3.2 scope).
        let attachments = fskit_attachments_in_cache(&images, AH_CACHE_MARKER);
        assert_eq!(attachments.len(), 1, "only the cache-dir image is ours");
        let att = &attachments[0];
        assert_eq!(
            att.image_path,
            "/Users/dev/.cache/agent-harbor/agentharborfs-fskit-ah_42_1700000000_7/backing.img"
        );
        // The whole-disk device (not the s1 slice) is selected for detach.
        assert_eq!(att.dev_entry.as_deref(), Some("/dev/disk7"));
        // The owning branch id is recovered from the backing path (R3.1) with
        // no database lookup.
        assert_eq!(att.owning_branch_id.as_deref(), Some("ah_42_1700000000_7"));

        // The provider's inventory core maps the same fixture to a discovered
        // attachment resource keyed by device, independent of any DB row.
        let provider = FskitResourceProvider::new();
        let discovered = provider
            .attachments_from_hdiutil_plist(HDIUTIL_FIXTURE, AH_CACHE_MARKER)
            .expect("inventory core");
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].identity, "/dev/disk7");
        assert_eq!(discovered[0].resource_kind, "attachment");
        assert_eq!(
            discovered[0].owning_branch_id.as_deref(),
            Some("ah_42_1700000000_7")
        );
        assert_eq!(discovered[0].kind, ResourceProviderKind::AgentHarborFsFskit);
    }

    /// An image under the AH cache dir without the `agentharborfs-fskit-<id>`
    /// component (the AgentHarborFS test filesystem's backing image) is not an
    /// FSKit branch attachment, so inventory never offers it for reaping.
    #[test]
    fn a_cache_dir_image_without_the_branch_prefix_is_not_ours() {
        let image = |path: &str, dev: &str| HdiutilImage {
            image_path: path.to_string(),
            dev_entries: vec![dev.to_string()],
        };
        let images = [
            image(
                "/Users/dev/.cache/agent-harbor/fskit_backing.dmg",
                "/dev/disk13",
            ),
            image(
                "/Users/dev/.cache/agent-harbor/fskit_bump_backing.dmg",
                "/dev/disk14",
            ),
            image(
                "/Users/dev/.cache/agent-harbor/agentharborfs-fskit-b_1/backing.img",
                "/dev/disk15",
            ),
        ];
        let attachments = fskit_attachments_in_cache(&images, AH_CACHE_MARKER);
        assert_eq!(
            attachments.iter().map(|att| att.dev_entry.as_deref()).collect::<Vec<_>>(),
            vec![Some("/dev/disk15")],
            "only the branch attachment is AH-owned"
        );
        assert_eq!(attachments[0].owning_branch_id.as_deref(), Some("b_1"));
    }

    #[test]
    fn owning_branch_from_path_extracts_the_tempdir_id() {
        assert_eq!(
            fskit_owning_branch_from_path(
                "/x/.cache/agent-harbor/agentharborfs-fskit-branch_9/backing.img"
            )
            .as_deref(),
            Some("branch_9")
        );
        assert_eq!(
            fskit_owning_branch_from_path("/x/unrelated/backing.img"),
            None
        );
    }

    #[test]
    fn attach_dev_parse_picks_whole_disk() {
        assert_eq!(
            parse_hdiutil_attach_dev("/dev/disk7          \tGUID_partition_scheme\n").as_deref(),
            Some("/dev/disk7")
        );
        assert_eq!(parse_hdiutil_attach_dev("no device here"), None);
    }

    #[test]
    fn health_probe_decision() {
        assert_eq!(fskit_health_from_probe(10, 200, 0), ProviderHealth::Ok);
        assert!(matches!(
            fskit_health_from_probe(240, 200, 0),
            ProviderHealth::Degraded(_)
        ));
        assert!(matches!(
            fskit_health_from_probe(10, 200, 2),
            ProviderHealth::Degraded(_)
        ));
    }

    #[test]
    fn plist_without_images_is_empty() {
        let xml = r#"<?xml version="1.0"?><plist version="1.0"><dict></dict></plist>"#;
        assert!(parse_hdiutil_info_plist(xml).expect("parse").is_empty());
    }

    /// destroy() detaches an attachment and is idempotent when the device is
    /// already gone.
    #[tokio::test]
    async fn destroy_attachment_idempotent_when_absent() {
        use std::sync::Mutex;
        struct AbsentHdiutil(Mutex<Vec<Vec<String>>>);
        impl CommandRunner for AbsentHdiutil {
            fn run(&self, program: &str, args: &[&str]) -> CommandResult {
                self.0.lock().unwrap().push(
                    std::iter::once(program.to_string())
                        .chain(args.iter().map(|s| s.to_string()))
                        .collect(),
                );
                CommandResult::failure("hdiutil: detach: /dev/disk9 is not attached")
            }
        }
        let runner = Arc::new(AbsentHdiutil(Mutex::new(Vec::new())));
        let provider = FskitResourceProvider::with_runner(runner);
        let target = DiscoveredResource {
            kind: ResourceProviderKind::AgentHarborFsFskit,
            resource_kind: "attachment".to_string(),
            identity: "/dev/disk9".to_string(),
            owning_branch_id: Some("b".to_string()),
            deployment_id: None,
            lease_id: None,
            lease_expires_at: None,
            creation_time: None,
            teardown_rank: 1,
        };
        assert_eq!(
            provider.destroy(&target).await.expect("idempotent"),
            DestroyOutcome::AlreadyGone
        );
    }
}
