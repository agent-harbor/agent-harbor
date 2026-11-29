// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **Where the fetcher fetches** (`specs/Repository-State-Fetcher.md`
//! § "Where it fetches").
//!
//! A remote's objects go into a bare **mirror**, never into a checkout. The
//! location is pluggable ([`MirrorLocation`]); both locations publish the same
//! model. This module implements the default one, [`DaemonMirrors`]: bare
//! repositories the daemon (or server) owns, one per (organization, remote),
//! at `<root>/<org>/<remote id>.git`, under directories of mode `0700`.
//!
//! The Reprobuild clone-cache location (the user's existing pool, with the
//! fetcher's refs under `refs/agent-harbor/rsf/<fetcher-id>/<org>`, the
//! pool's lock and none of its maintenance) is
//! [`crate::reprobuild::ReprobuildClones`]: it implements the same trait,
//! answers [`MirrorKind::ReprobuildPool`] for a remote it found a pool for,
//! and returns [`LockOutcome::Deferred`] when Reprobuild holds the pool.
//!
//! # A daemon-owned mirror
//!
//! * **Objects.** Blob-less on a user's machine
//!   ([`MirrorFilter::BlobNone`]: a partial clone whose promisor remote is
//!   `origin`, `remote.origin.partialclonefilter=blob:none`;
//!   <https://git-scm.com/docs/partial-clone>), full on a multi-tenant server
//!   ([`MirrorFilter::None`]), whose fetches are address-pinned per process
//!   and must not be bypassed by a lazy promisor fetch.
//! * **Refs.** The fetcher's namespace is `refs/rsf`: branches at
//!   `refs/rsf/heads/*`, retained commits at `refs/rsf/keep/<consumer>/<commit>`.
//! * **The remote.** A round fetches the mirror's `origin`, whose URL it sets
//!   to the URL it tries (without a password; a password is passed to that
//!   one process only). Fetching a URL rather than a named remote with a
//!   filter would make Git record that URL as another promisor remote in the
//!   mirror's configuration (measured on Git 2.54.0).
//! * **Transport settings.** The settings a user put in a checkout's own
//!   configuration for its remote — `core.sshCommand`, `http.*`,
//!   `credential.*`, `url.*.insteadOf` — are copied into the file
//!   `rsf-transport.config` that the mirror's configuration includes
//!   ([`transport_settings`]); nothing else is copied, and the file is
//!   rewritten whole whenever the checkouts' values change.
//! * **No automatic maintenance.** `gc.auto=0`, `maintenance.auto=false`; the
//!   fetcher runs `git maintenance run --task=gc` itself at most daily
//!   ([`DaemonMirrors::maintain_if_due`]), under the mirror's lock, without
//!   a reachability bitmap (`repack.writeBitmaps=false`).
//! * **Retention.** A mirror whose remote has not been fetched for
//!   `mirror-retention` is deleted ([`DaemonMirrors::retire_unused`]): it is
//!   a cache, and deleting it costs a re-fetch.
//! * **Lock.** Every write to a mirror holds an exclusive file lock on
//!   `<mirror>.rsf-lock` (`flock(2)` on Unix, `LockFileEx` on Windows), so two
//!   rounds, or a round and maintenance, never write one mirror at once.
//!   Readers take no lock: Git readers are safe against a concurrent writer.

use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_local_db::MirrorKind;
use fs2::FileExt as _;

use crate::git::GitRunner;

/// The fetcher's ref namespace in a daemon-owned mirror.
pub const DAEMON_NAMESPACE: &str = "refs/rsf";

/// The file of a mirror's configuration that holds the copied transport
/// settings, included from the mirror's `config`.
pub const TRANSPORT_CONFIG_FILE: &str = "rsf-transport.config";

/// When the mirror was last maintained (Unix seconds).
const MAINTENANCE_STAMP: &str = "rsf-maintained-at";

/// When a round last used the mirror (Unix seconds).
pub const LAST_USED_STAMP: &str = "rsf-last-used-at";

/// The placeholder `origin` URL of a mirror no round has fetched yet.
pub(crate) const UNSET_ORIGIN_URL: &str = "agent-harbor-rsf:unset";

/// One mirror.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirror {
    /// The bare repository.
    pub path: PathBuf,
    /// The fetcher's ref namespace in it (`N`).
    pub namespace: String,
    /// Which location it belongs to.
    pub kind: MirrorKind,
}

impl Mirror {
    /// Where the fetcher keeps the remote's branches: `<N>/heads/`.
    pub fn heads_prefix(&self) -> String {
        format!("{}/heads/", self.namespace)
    }
}

/// A held mirror lock; released when dropped.
#[derive(Debug)]
pub struct MirrorLock {
    _file: File,
}

impl MirrorLock {
    /// A lock held by keeping `file` open (and, where the primitive needs
    /// it, locked).
    pub(crate) fn holding(file: File) -> Self {
        Self { _file: file }
    }
}

/// Whether a round may write the mirror now.
#[derive(Debug)]
pub enum LockOutcome {
    /// The lock is held until the guard drops.
    Acquired(MirrorLock),
    /// Another owner holds the mirror; the round is deferred to the next pass
    /// (not a failure). Only a location another tool owns answers this.
    Deferred(String),
}

/// A checkout's transport settings for its remote, as `(key, value)` pairs in
/// the order Git listed them.
pub type TransportSettings = Vec<(String, String)>;

/// Where a remote's mirror is, and how a round prepares, locks, fetches and
/// maintains it (module documentation). Implementations are the daemon-owned
/// mirrors ([`DaemonMirrors`]) and the Reprobuild clone cache
/// ([`crate::reprobuild::ReprobuildClones`]).
pub trait MirrorLocation: Send + Sync + std::fmt::Debug {
    /// The mirror for `(org_id, remote_id)` as last selected
    /// ([`Self::select`]), for callers that know only the identifiers.
    fn mirror_for(&self, org_id: &str, remote_id: &str) -> anyhow::Result<Mirror>;

    /// Choose the mirror of `remote` now (at every round, so a location that
    /// depends on what exists — a Reprobuild pool — follows it). Reads only;
    /// `git` is the fetcher's local runner. By default
    /// [`Self::mirror_for`].
    fn select(
        &self,
        git: &GitRunner,
        remote: &crate::fetcher::RemoteSpec,
    ) -> anyhow::Result<Mirror> {
        let _ = git;
        self.mirror_for(&remote.org_id, &remote.remote_id)
    }

    /// Other mirrors of the remote that may hold commits it keeps (the
    /// daemon-owned mirror a pool replaced, or the pool a daemon-owned mirror
    /// replaced), from which a commit `current` lacks is copied. None by
    /// default.
    fn keep_sources(&self, org_id: &str, remote_id: &str, current: &Mirror) -> Vec<Mirror> {
        let _ = (org_id, remote_id, current);
        Vec::new()
    }

    /// Take the mirror's write lock, waiting at most `wait`.
    fn lock(&self, mirror: &Mirror, wait: Duration) -> anyhow::Result<LockOutcome>;

    /// Make the mirror ready for a round (create it if missing) and apply
    /// `transport` (the checkouts' transport settings). Called under the lock.
    fn prepare(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        transport: &TransportSettings,
    ) -> anyhow::Result<()>;

    /// Point the mirror's fetch at `url` for the next fetch, and answer the
    /// `git fetch` arguments that follow `-C <mirror>`. Called under the lock.
    fn fetch_args(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        url: &str,
    ) -> anyhow::Result<Vec<String>>;

    /// Record that a round used the mirror now, and run its maintenance when
    /// it is due. Called under the lock.
    fn after_round(&self, git: &GitRunner, mirror: &Mirror) -> anyhow::Result<()>;

    /// Retire what the location holds for `org_id`'s remotes that are not in
    /// `keep` and were last used longer than `retention` ago, and answer
    /// their identifiers (§ "Daemon-owned mirrors", `mirror-retention`).
    /// `git` is the fetcher's local runner.
    fn retire_unused(
        &self,
        git: &GitRunner,
        org_id: &str,
        keep: &BTreeSet<String>,
        retention: Duration,
    ) -> anyhow::Result<Vec<String>>;
}

/// Which objects a daemon-owned mirror keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MirrorFilter {
    /// Commits and trees; blobs fetched on demand (`--filter=blob:none`).
    #[default]
    BlobNone,
    /// Every object.
    None,
}

/// Daemon-owned bare mirrors under one root (module documentation).
#[derive(Debug, Clone)]
pub struct DaemonMirrors {
    root: PathBuf,
    filter: MirrorFilter,
    maintenance_interval: Duration,
}

/// Seconds since the Unix epoch, now.
pub(crate) fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The Unix time a stamp file holds, `None` when it is missing or unreadable.
fn read_stamp(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Write `seconds` to the stamp file `path`.
pub fn write_stamp(path: &Path, seconds: u64) -> anyhow::Result<()> {
    std::fs::write(path, format!("{seconds}\n"))
        .map_err(|error| anyhow::anyhow!("cannot write {}: {error}", path.display()))
}

/// Create `dir` and its missing parents, private to the user (`0700`) on
/// Unix: mirrors hold the user's repositories (§ "Privacy").
pub(crate) fn create_private_dir(dir: &Path) -> anyhow::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|error| anyhow::anyhow!("cannot create {}: {error}", dir.display()))
}

/// Whether `org_id` can name a directory: a non-empty run of ASCII letters,
/// digits, `-` and `_`, at most 128 long (an organization id is a UUID or a
/// slug). Anything else is refused rather than escaped, so no id can reach
/// outside the root.
fn safe_org_dir(org_id: &str) -> bool {
    !org_id.is_empty()
        && org_id.len() <= 128
        && org_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether `remote_id` can name a mirror: a non-empty run of hex digits, as
/// [`crate::RemoteKey::remote_id`] makes them, so no identifier can reach
/// outside its organization's directory and retention deletes nothing the
/// fetcher did not name.
fn safe_remote_id(remote_id: &str) -> bool {
    !remote_id.is_empty()
        && remote_id.len() <= 64
        && remote_id.bytes().all(|b| b.is_ascii_hexdigit())
}

impl DaemonMirrors {
    /// Mirrors under `root` (the daemon: `<state dir>/repository-fetcher`),
    /// keeping the objects `filter` says.
    pub fn new(root: impl Into<PathBuf>, filter: MirrorFilter) -> Self {
        Self {
            root: root.into(),
            filter,
            maintenance_interval: Duration::from_secs(24 * 60 * 60),
        }
    }

    /// The same mirrors, maintained at most every `interval` (a day by
    /// default; tests shorten it).
    pub fn with_maintenance_interval(mut self, interval: Duration) -> Self {
        self.maintenance_interval = interval;
        self
    }

    /// The root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock_path(mirror: &Path) -> PathBuf {
        let mut name = mirror.as_os_str().to_os_string();
        name.push(".rsf-lock");
        PathBuf::from(name)
    }

    fn lock_file(mirror: &Path) -> anyhow::Result<File> {
        let path = Self::lock_path(mirror);
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|error| anyhow::anyhow!("cannot open {}: {error}", path.display()))
    }

    /// Run `git maintenance run --task=gc` in `mirror` when its last
    /// maintenance is older than the maintenance interval (or `force`), and
    /// answer whether it ran. The caller holds the mirror's lock.
    /// <https://git-scm.com/docs/git-maintenance#Documentation/git-maintenance.txt-gc>
    pub fn maintain_if_due(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        force: bool,
    ) -> anyhow::Result<bool> {
        let stamp = mirror.path.join(MAINTENANCE_STAMP);
        let due = force
            || read_stamp(&stamp).is_none_or(|last| {
                unix_now().saturating_sub(last) >= self.maintenance_interval.as_secs()
            });
        if !due {
            return Ok(false);
        }
        // No reachability bitmap: nobody clones from a mirror, and in a
        // blob-less mirror a commit kept from a checkout (outside the
        // promisor packs) has promisor parents, so the non-promisor pack has
        // no full closure and writing its bitmap fails the whole repack
        // (measured on Git 2.54.0;
        // https://git-scm.com/docs/git-config#Documentation/git-config.txt-repackwriteBitmaps).
        git.text(
            Some(&mirror.path),
            &[
                "-c",
                "repack.writeBitmaps=false",
                "maintenance",
                "run",
                "--task=gc",
                "--quiet",
            ],
        )?;
        write_stamp(&stamp, unix_now())?;
        Ok(true)
    }

    /// Rewrite the mirror's transport file when `transport` differs from what
    /// it holds. Written through `git config --file` (which quotes values as
    /// Git reads them) into a temporary file renamed over the old one, so a
    /// concurrent reader sees the old or the new file, never half of one.
    fn write_transport(
        git: &GitRunner,
        mirror: &Path,
        transport: &TransportSettings,
    ) -> anyhow::Result<()> {
        let path = mirror.join(TRANSPORT_CONFIG_FILE);
        let current = if path.is_file() {
            parse_config_list(&git.bytes(
                None,
                &[
                    "config",
                    "--file",
                    &path.display().to_string(),
                    "--list",
                    "-z",
                ],
            )?)
        } else {
            Vec::new()
        };
        if &current == transport && path.is_file() {
            return Ok(());
        }
        let staged = mirror.join(format!("{TRANSPORT_CONFIG_FILE}.new"));
        std::fs::write(
            &staged,
            "# Copied by Agent Harbor from the checkouts of this remote.\n",
        )?;
        let staged_arg = staged.display().to_string();
        for (key, value) in transport {
            git.text(
                None,
                &["config", "--file", &staged_arg, "--add", key, value],
            )?;
        }
        std::fs::rename(&staged, &path)
            .map_err(|error| anyhow::anyhow!("cannot replace {}: {error}", path.display()))?;
        Ok(())
    }
}

impl MirrorLocation for DaemonMirrors {
    fn mirror_for(&self, org_id: &str, remote_id: &str) -> anyhow::Result<Mirror> {
        if !safe_org_dir(org_id) {
            anyhow::bail!("organization id {org_id:?} cannot name a mirror directory");
        }
        if !safe_remote_id(remote_id) {
            anyhow::bail!("remote id {remote_id:?} cannot name a mirror");
        }
        Ok(Mirror {
            path: self.root.join(org_id).join(format!("{remote_id}.git")),
            namespace: DAEMON_NAMESPACE.to_string(),
            kind: MirrorKind::Daemon,
        })
    }

    fn lock(&self, mirror: &Mirror, wait: Duration) -> anyhow::Result<LockOutcome> {
        let file = Self::lock_file(&mirror.path)?;
        // Our own lock: wait for the other round (bounded), then fail the
        // round rather than defer it — only a pool another tool owns defers.
        let deadline = std::time::Instant::now() + wait;
        loop {
            match file.try_lock_exclusive() {
                Ok(()) => return Ok(LockOutcome::Acquired(MirrorLock { _file: file })),
                Err(_) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => anyhow::bail!(
                    "the mirror {} stayed locked for {}s: {error}",
                    mirror.path.display(),
                    wait.as_secs()
                ),
            }
        }
    }

    fn prepare(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        transport: &TransportSettings,
    ) -> anyhow::Result<()> {
        if !mirror.path.join("HEAD").is_file() {
            let parent =
                mirror.path.parent().ok_or_else(|| anyhow::anyhow!("mirror has no parent"))?;
            create_private_dir(parent)?;
            git.text(
                Some(parent),
                &[
                    "init",
                    "--quiet",
                    "--bare",
                    &mirror.path.display().to_string(),
                ],
            )?;
            let dir = Some(mirror.path.as_path());
            // https://git-scm.com/docs/git-config#Documentation/git-config.txt-gcauto,
            // https://git-scm.com/docs/git-config#Documentation/git-config.txt-maintenanceauto
            for (key, value) in [
                ("gc.auto", "0"),
                ("maintenance.auto", "false"),
                ("core.logAllRefUpdates", "false"),
                ("remote.origin.url", UNSET_ORIGIN_URL),
            ] {
                git.text(dir, &["config", key, value])?;
            }
            if self.filter == MirrorFilter::BlobNone {
                // A partial clone's promisor remote
                // (https://git-scm.com/docs/partial-clone#_design_details).
                for (key, value) in [
                    ("core.repositoryFormatVersion", "1"),
                    ("extensions.partialClone", "origin"),
                    ("remote.origin.promisor", "true"),
                    ("remote.origin.partialCloneFilter", "blob:none"),
                ] {
                    git.text(dir, &["config", key, value])?;
                }
            }
            git.text(dir, &["config", "include.path", TRANSPORT_CONFIG_FILE])?;
            // The first maintenance is a day after creation, not at once.
            write_stamp(&mirror.path.join(MAINTENANCE_STAMP), unix_now())?;
        }
        Self::write_transport(git, &mirror.path, transport)
    }

    fn fetch_args(
        &self,
        git: &GitRunner,
        mirror: &Mirror,
        url: &str,
    ) -> anyhow::Result<Vec<String>> {
        // The configuration holds the URL without a password; the caller
        // passes the full URL to the fetch process alone.
        let stored = crate::remote::without_password(url).unwrap_or_else(|| url.to_string());
        let current = git
            .text(
                Some(&mirror.path),
                &["config", "--get", "remote.origin.url"],
            )
            .unwrap_or_default();
        if current != stored {
            git.text(
                Some(&mirror.path),
                &["config", "--replace-all", "remote.origin.url", &stored],
            )?;
        }
        // https://git-scm.com/docs/git-fetch: `--prune` with an explicit
        // refspec prunes only what its destination matches; `--refmap=`
        // keeps any configured fetch refspec from being applied besides it.
        Ok([
            "fetch",
            "--quiet",
            "--prune",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-gc",
            "--no-recurse-submodules",
            "--refmap=",
            "origin",
            &format!("+refs/heads/*:{}*", mirror.heads_prefix()),
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect())
    }

    fn after_round(&self, git: &GitRunner, mirror: &Mirror) -> anyhow::Result<()> {
        write_stamp(&mirror.path.join(LAST_USED_STAMP), unix_now())?;
        self.maintain_if_due(git, mirror, false)?;
        Ok(())
    }

    /// Delete the mirrors of `org_id` whose remote is not in `keep` and was
    /// last used longer than `retention` ago (or never stamped), and answer
    /// their remote identifiers. A mirror whose lock is held (a round is
    /// running) is skipped.
    fn retire_unused(
        &self,
        _git: &GitRunner,
        org_id: &str,
        keep: &BTreeSet<String>,
        retention: Duration,
    ) -> anyhow::Result<Vec<String>> {
        if !safe_org_dir(org_id) {
            anyhow::bail!("organization id {org_id:?} cannot name a mirror directory");
        }
        let dir = self.root.join(org_id);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => anyhow::bail!("cannot list {}: {error}", dir.display()),
        };
        let now = unix_now();
        let mut retired = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            // Only what `mirror_for` names: `<hex id>.git`, a real directory
            // (the entry's own type: a symbolic link is never followed).
            let Some(remote_id) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_suffix(".git"))
                .filter(|id| safe_remote_id(id))
                .map(str::to_string)
            else {
                continue;
            };
            if keep.contains(&remote_id) || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let last_used = read_stamp(&path.join(LAST_USED_STAMP)).unwrap_or(0);
            if now.saturating_sub(last_used) < retention.as_secs() {
                continue;
            }
            let lock = Self::lock_file(&path)?;
            if lock.try_lock_exclusive().is_err() {
                continue;
            }
            std::fs::remove_dir_all(&path)
                .map_err(|error| anyhow::anyhow!("cannot delete {}: {error}", path.display()))?;
            drop(lock);
            let _ = std::fs::remove_file(Self::lock_path(&path));
            retired.push(remote_id);
        }
        retired.sort();
        Ok(retired)
    }
}

/// Parse `git config --list -z` output: records separated by NUL, each
/// `key\nvalue`, or `key` alone for a value-less boolean, which Git reads as
/// true and which is answered as `true` so that writing it back keeps its
/// meaning (an empty value would be false)
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt--z>).
pub fn parse_config_list(output: &[u8]) -> Vec<(String, String)> {
    output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty())
        .map(|record| {
            let record = String::from_utf8_lossy(record);
            match record.split_once('\n') {
                Some((key, value)) => (key.to_string(), value.to_string()),
                None => (record.to_string(), "true".to_string()),
            }
        })
        .collect()
}

/// Whether `key` (as `git config --list` spells it: section and variable
/// lower-case, subsection verbatim) is a transport setting a checkout's own
/// configuration may carry into its remote's mirror
/// (`specs/Repository-State-Fetcher.md` § "Credentials"): `core.sshCommand`,
/// `http.*` and `http.<url>.*`, `credential.*` and `credential.<url>.*`, and
/// `url.<base>.insteadOf`.
pub fn is_transport_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower == "core.sshcommand" {
        return true;
    }
    let Some((section, rest)) = lower.split_once('.') else {
        return false;
    };
    match section {
        "http" | "credential" => !rest.is_empty(),
        "url" => rest.ends_with(".insteadof") && rest.len() > ".insteadof".len(),
        _ => false,
    }
}

/// The transport settings of `checkouts`' own configurations (their
/// `.git/config` and what it includes), in checkout order, for their
/// remote's mirror. Read-only: `git config --local --includes --list -z`.
/// A checkout that cannot be read contributes nothing.
pub fn transport_settings(git: &GitRunner, checkouts: &[PathBuf]) -> TransportSettings {
    let mut settings = Vec::new();
    for checkout in checkouts {
        let Ok(listed) = git.bytes(
            Some(checkout),
            &["config", "--local", "--includes", "--list", "-z"],
        ) else {
            continue;
        };
        settings.extend(
            parse_config_list(&listed).into_iter().filter(|(key, _)| is_transport_key(key)),
        );
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transport_keys_are_copied() {
        for key in [
            "core.sshcommand",
            "http.proxy",
            "http.https://example.com/.extraheader",
            "credential.helper",
            "credential.https://example.com.username",
            "url.git@github.com:.insteadof",
        ] {
            assert!(is_transport_key(key), "{key}");
        }
        for key in [
            "core.hookspath",
            "alias.co",
            "remote.origin.url",
            "url.x.pushinsteadof",
            "include.path",
            "core.fsmonitor",
            "http",
        ] {
            assert!(!is_transport_key(key), "{key}");
        }
    }

    #[test]
    fn config_lists_parse_with_and_without_values() {
        assert_eq!(
            parse_config_list(b"core.bare\ntrue\0http.proxy\nhttp://p:1\0flag\0"),
            vec![
                ("core.bare".to_string(), "true".to_string()),
                ("http.proxy".to_string(), "http://p:1".to_string()),
                ("flag".to_string(), "true".to_string()),
            ]
        );
    }

    #[test]
    fn mirror_paths_refuse_unsafe_ids() {
        let mirrors = DaemonMirrors::new("/root", MirrorFilter::None);
        assert!(mirrors.mirror_for("../x", "ab").is_err());
        assert!(mirrors.mirror_for("org", "../ab").is_err());
        let mirror = mirrors.mirror_for("org-1", "abcdef").expect("mirror");
        assert_eq!(mirror.path, Path::new("/root/org-1/abcdef.git"));
        assert_eq!(mirror.heads_prefix(), "refs/rsf/heads/");
    }
}
