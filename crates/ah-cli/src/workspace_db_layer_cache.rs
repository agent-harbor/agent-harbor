// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! This machine's cache of a server's **DB workspace layer** answers, and the
//! record that the server did not answer (`specs/Workspaces.md` §"Where
//! enrollment state lives" → "An unreachable server"; campaign milestone WA1).
//!
//! Configuration is resolved at the start of every `ah` command, and an
//! enrolled workspace whose user names a server asks that server for the
//! workspace's DB layer ([`crate::workspace_db_layer`]). A server that drops
//! packets, or accepts the connection and never answers, would make every
//! command wait for the read's timeout. This cache bounds that to one wait per
//! [`BACKOFF`] window:
//!
//! - **The last answer.** Each successful answer is kept, keyed by the server
//!   and the workspace identity. When the server cannot be reached, the
//!   resolution merges the kept fragments and reports them as *stale*, rather
//!   than merging nothing. The enrollment record is not touched by a stale
//!   answer: it already holds what the server last said.
//! - **The backoff record.** When the server could not be reached, that is
//!   recorded with a deadline [`BACKOFF`] ahead; until then no command asks the
//!   server again, and each uses the kept answer at once.
//!
//! A server that answers "no such workspace for your team" drops the kept
//! answer, so nothing it no longer vouches for is served from the cache. A kept
//! answer stands in for an outage, not for the server: one confirmed more than
//! [`MAX_STALENESS`] ago is not used ([`KeptAnswer::usable_at`]), so a machine
//! cut off from the server — by accident or by someone blocking it — does not
//! keep merging values the server may since have withdrawn, and falls back to
//! merging nothing, as it would with no kept answer. The caller also uses a
//! kept answer only while this machine's enrollment record of the workspace is
//! in force.
//!
//! Only answers of a server the invoking user named are ever written here:
//! the caller refuses a server named only by the checkout before it asks
//! anything, and it consults this cache only after that refusal. The key
//! includes the server, so an answer kept for one server is never served for
//! another.
//!
//! # Storage
//!
//! One small JSON file per (server, workspace) pair, in a directory next to
//! this machine's database (`$AH_HOME`), named by a SHA-256 of the pair so a
//! hostile workspace identity cannot shape the path. The file repeats the
//! server and identity, and a file that does not match them, or does not
//! parse, is ignored. It is a cache of a remote server's answer, not shared
//! state: it lives with the client rather than in the database schema the
//! local server shares with the hosted plane. Writes replace the file
//! atomically (a temporary file renamed over it), so a concurrent reader sees
//! the old or the new answer, never a torn one; two concurrent writers race
//! benignly, the last rename winning. The directory is private to the user
//! (`0700` on Unix) and each file is created `0600`: the fragments are an
//! organization's configuration, readable by its members only.

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// How long, after a server failed to answer, no command asks it again. Short
/// enough that a server that comes back is used again within a minute; long
/// enough that a burst of commands (a script, a shell prompt hook) waits once.
pub(crate) const BACKOFF: Duration = Duration::from_secs(60);

/// How long after the server last confirmed it a kept answer may stand in for
/// the server. Long enough to ride out an outage of a working day; short
/// enough that values the server has withdrawn stop being merged, within a
/// day, on a machine that cannot reach it.
pub(crate) const MAX_STALENESS: Duration = Duration::from_secs(24 * 3600);

/// How old the kept answer's confirmation may grow before an identical answer
/// rewrites the file to refresh it. An answer that differs is written at once;
/// an identical one is not rewritten on every command (resolving configuration
/// should not write on every invocation), so the reported confirmation time
/// may lag the latest identical answer by up to this much.
const REFRESH_INTERVAL: Duration = Duration::from_secs(3600);

/// The file format. A file of another version is ignored.
const FORMAT_VERSION: u32 = 1;

/// The directory under `$AH_HOME`.
const DIRECTORY: &str = "workspace-db-layer-cache";

/// A fragment of a DB workspace layer as merged: name, document and pins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct CachedFragment {
    pub name: String,
    pub document: serde_json::Value,
    pub enforced: Vec<String>,
}

/// A kept answer.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeptAnswer {
    pub fragments: Vec<CachedFragment>,
    /// When the server last gave this answer (seconds since the Unix epoch;
    /// see [`REFRESH_INTERVAL`] for its precision).
    pub confirmed_at: u64,
}

impl KeptAnswer {
    /// Whether this answer may stand in for the server at `now`: confirmed at
    /// most [`MAX_STALENESS`] ago. A confirmation further in the future than
    /// one [`BACKOFF`] window cannot have been written by this clock (it was
    /// set back) and is not honored either, so a skewed record cannot extend
    /// the answer's life. `Err` says why it may not.
    pub fn usable_at(&self, now: u64) -> std::result::Result<(), String> {
        if self.confirmed_at > now.saturating_add(BACKOFF.as_secs()) {
            return Err(format!(
                "this machine's cached copy of its answer was confirmed at {}, in the future",
                render_time(self.confirmed_at)
            ));
        }
        if now.saturating_sub(self.confirmed_at) > MAX_STALENESS.as_secs() {
            return Err(format!(
                "this machine's cached copy of its answer was confirmed at {}, more than {} \
                 hours ago, and is no longer used",
                render_time(self.confirmed_at),
                MAX_STALENESS.as_secs() / 3600
            ));
        }
        Ok(())
    }
}

/// An active backoff: the server is not asked until `until`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Backoff {
    /// When the server failed to answer (seconds since the Unix epoch).
    pub since: u64,
    pub until: u64,
    /// Why it failed, as reported then.
    pub reason: String,
}

/// The file's contents.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Entry {
    version: u32,
    server: String,
    workspace_id: String,
    #[serde(default)]
    fragments: Option<Vec<CachedFragment>>,
    #[serde(default)]
    confirmed_at: Option<u64>,
    #[serde(default)]
    unreachable_since: Option<u64>,
    #[serde(default)]
    unreachable_until: Option<u64>,
    #[serde(default)]
    unreachable_reason: Option<String>,
}

impl Entry {
    fn empty(server: &str, workspace_id: &str) -> Self {
        Self {
            version: FORMAT_VERSION,
            server: server.to_string(),
            workspace_id: workspace_id.to_string(),
            fragments: None,
            confirmed_at: None,
            unreachable_since: None,
            unreachable_until: None,
            unreachable_reason: None,
        }
    }
}

/// The cache, rooted at a directory.
#[derive(Debug, Clone)]
pub(crate) struct LayerCache {
    dir: PathBuf,
}

impl LayerCache {
    /// The cache next to this machine's database.
    pub fn at_default() -> Result<Self> {
        let database = ah_local_db::Database::default_daemon_path()
            .context("locate the local database directory")?;
        let parent = database.parent().context("the local database has no parent directory")?;
        Ok(Self::at(parent.join(DIRECTORY)))
    }

    /// The cache in `dir`.
    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn path(&self, server: &str, workspace_id: &str) -> PathBuf {
        let mut digest = Sha256::new();
        digest.update(server.as_bytes());
        digest.update([0u8]);
        digest.update(workspace_id.as_bytes());
        self.dir.join(format!("{}.json", hex::encode(digest.finalize())))
    }

    /// The entry of the pair, when one is stored and is the pair's. Anything
    /// unreadable is treated as absent: the cache only ever saves a wait.
    fn read(&self, server: &str, workspace_id: &str) -> Option<Entry> {
        let bytes = std::fs::read(self.path(server, workspace_id)).ok()?;
        let entry: Entry = serde_json::from_slice(&bytes).ok()?;
        (entry.version == FORMAT_VERSION
            && entry.server == server
            && entry.workspace_id == workspace_id)
            .then_some(entry)
    }

    fn write(&self, entry: &Entry) -> Result<()> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("create {}", self.dir.display()))?;
        // Private to the user, whatever the umask made of it. The temporary
        // file below is created 0600 and keeps that mode when renamed.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("restrict {}", self.dir.display()))?;
        }
        let path = self.path(&entry.server, &entry.workspace_id);
        let mut file = tempfile::NamedTempFile::new_in(&self.dir)
            .with_context(|| format!("create a temporary file in {}", self.dir.display()))?;
        serde_json::to_writer(&mut file, entry).context("serialize the cache entry")?;
        file.persist(&path).with_context(|| format!("replace {}", path.display()))?;
        Ok(())
    }

    /// The active backoff of the pair at `now`, if any. A deadline further
    /// ahead than [`BACKOFF`] cannot have been written by this clock (it was
    /// set back), so it is not honored: a skewed record must not silence the
    /// server for longer than one window.
    pub fn backoff(&self, server: &str, workspace_id: &str, now: u64) -> Option<Backoff> {
        let entry = self.read(server, workspace_id)?;
        let until = entry.unreachable_until?;
        (until > now && until - now <= BACKOFF.as_secs()).then(|| Backoff {
            since: entry.unreachable_since.unwrap_or(now),
            until,
            reason: entry.unreachable_reason.unwrap_or_default(),
        })
    }

    /// The kept answer of the pair, if any.
    ///
    /// An answer kept before Enabled-Practices EP1 renamed the `extras`
    /// fragment carries it under its legacy name and spelling, which no reader
    /// looks up any more; it is translated here, by the one renaming rule
    /// ([`ah_extensions::fragment::migrate_legacy_document`]), so the
    /// enablement it holds keeps standing in for the server until the server
    /// answers again or the answer grows too old — as the server's own
    /// migrated rows do.
    pub fn kept_answer(&self, server: &str, workspace_id: &str) -> Option<KeptAnswer> {
        let entry = self.read(server, workspace_id)?;
        let mut fragments = entry.fragments?;
        for fragment in &mut fragments {
            if fragment.name == ah_extensions::fragment::LEGACY_FRAGMENT_NAME {
                fragment.name = ah_extensions::fragment::FRAGMENT_NAME.to_string();
            }
            if fragment.name == ah_extensions::fragment::FRAGMENT_NAME {
                ah_extensions::fragment::migrate_legacy_document(
                    &mut fragment.document,
                    &mut fragment.enforced,
                );
            }
        }
        Some(KeptAnswer {
            fragments,
            confirmed_at: entry.confirmed_at?,
        })
    }

    /// Keep `fragments`, the server's answer at `now`, and end any backoff.
    /// An identical answer confirmed within [`REFRESH_INTERVAL`] with no
    /// backoff to end is not rewritten.
    pub fn record_answer(
        &self,
        server: &str,
        workspace_id: &str,
        fragments: &[CachedFragment],
        now: u64,
    ) -> Result<()> {
        let existing = self.read(server, workspace_id);
        if let Some(entry) = &existing {
            let unchanged = entry.fragments.as_deref() == Some(fragments);
            let fresh = entry
                .confirmed_at
                .is_some_and(|at| at <= now && now - at < REFRESH_INTERVAL.as_secs());
            if unchanged && fresh && entry.unreachable_until.is_none() {
                return Ok(());
            }
        }
        let mut entry = Entry::empty(server, workspace_id);
        entry.fragments = Some(fragments.to_vec());
        entry.confirmed_at = Some(now);
        self.write(&entry)
    }

    /// Record that the server did not answer at `now`, starting a backoff.
    /// The kept answer, if any, is preserved.
    pub fn record_unreachable(
        &self,
        server: &str,
        workspace_id: &str,
        reason: &str,
        now: u64,
    ) -> Result<()> {
        let mut entry = self
            .read(server, workspace_id)
            .unwrap_or_else(|| Entry::empty(server, workspace_id));
        entry.unreachable_since = Some(now);
        entry.unreachable_until = Some(now + BACKOFF.as_secs());
        entry.unreachable_reason = Some(reason.to_string());
        self.write(&entry)
    }

    /// Drop everything kept for the pair: the server no longer vouches for it.
    pub fn forget(&self, server: &str, workspace_id: &str) -> Result<()> {
        let path = self.path(server, workspace_id);
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("remove {}", path.display())),
        }
    }

    #[cfg(test)]
    fn dir(&self) -> &std::path::Path {
        &self.dir
    }
}

/// Seconds since the Unix epoch, now.
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// `at` (seconds since the Unix epoch) as RFC 3339, for reports.
pub(crate) fn render_time(at: u64) -> String {
    i64::try_from(at)
        .ok()
        .and_then(|at| chrono::DateTime::from_timestamp(at, 0))
        .map_or_else(|| format!("{at} (Unix time)"), |time| time.to_rfc3339())
}

/// Whether `path` lies inside `dir` (for the tests' path-shape check).
#[cfg(test)]
fn inside(path: &std::path::Path, dir: &std::path::Path) -> bool {
    path.parent() == Some(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "https://ah.example.test";
    const UID: &str = "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6";

    fn fragment(value: bool) -> Vec<CachedFragment> {
        vec![CachedFragment {
            name: "extensions".to_string(),
            document: serde_json::json!({ "extensions": { "probe": { "enabled": value } } }),
            enforced: vec!["extensions.probe.enabled".to_string()],
        }]
    }

    fn cache() -> (tempfile::TempDir, LayerCache) {
        let dir = tempfile::tempdir().expect("temporary directory");
        let cache = LayerCache::at(dir.path().join(DIRECTORY));
        (dir, cache)
    }

    /// An answer is kept per (server, workspace) pair and read back exactly;
    /// another server or workspace sees nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn an_answer_is_kept_per_server_and_workspace() {
        let (_dir, cache) = cache();
        assert_eq!(cache.kept_answer(SERVER, UID), None, "empty at first");
        cache.record_answer(SERVER, UID, &fragment(true), 1_000).expect("record");
        assert_eq!(
            cache.kept_answer(SERVER, UID),
            Some(KeptAnswer {
                fragments: fragment(true),
                confirmed_at: 1_000
            })
        );
        assert_eq!(cache.kept_answer("https://other.example.test", UID), None);
        assert_eq!(
            cache.kept_answer(SERVER, "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W7"),
            None
        );
    }

    /// A backoff lasts exactly one window, keeps the kept answer, and a
    /// later answer ends it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_backoff_lasts_one_window_and_an_answer_ends_it() {
        let (_dir, cache) = cache();
        cache.record_answer(SERVER, UID, &fragment(true), 1_000).expect("record");
        cache.record_unreachable(SERVER, UID, "no answer", 2_000).expect("unreachable");
        let window = BACKOFF.as_secs();
        assert_eq!(
            cache.backoff(SERVER, UID, 2_000),
            Some(Backoff {
                since: 2_000,
                until: 2_000 + window,
                reason: "no answer".to_string()
            })
        );
        assert!(cache.backoff(SERVER, UID, 2_000 + window - 1).is_some());
        assert_eq!(cache.backoff(SERVER, UID, 2_000 + window), None, "expired");
        assert_eq!(
            cache.kept_answer(SERVER, UID).map(|kept| kept.confirmed_at),
            Some(1_000),
            "the backoff keeps the last answer"
        );
        assert_eq!(
            cache.backoff("https://other.example.test", UID, 2_000),
            None
        );

        cache.record_answer(SERVER, UID, &fragment(true), 2_010).expect("answer again");
        assert_eq!(cache.backoff(SERVER, UID, 2_010), None, "an answer ends it");
        assert_eq!(
            cache.kept_answer(SERVER, UID).map(|kept| kept.confirmed_at),
            Some(2_010)
        );
    }

    /// A deadline further ahead than one window (the clock was set back) is
    /// not honored.
    #[test]
    #[serial_test::parallel(env)]
    fn a_deadline_beyond_one_window_is_not_honored() {
        let (_dir, cache) = cache();
        cache.record_unreachable(SERVER, UID, "no answer", 10_000).expect("unreachable");
        assert_eq!(cache.backoff(SERVER, UID, 10_000 - 3_600), None);
    }

    /// An identical answer is not rewritten within the refresh interval; a
    /// different one is, and so is an identical one after it.
    #[test]
    #[serial_test::parallel(env)]
    fn identical_answers_are_not_rewritten_on_every_command() {
        let (_dir, cache) = cache();
        cache.record_answer(SERVER, UID, &fragment(true), 1_000).expect("record");
        cache.record_answer(SERVER, UID, &fragment(true), 1_500).expect("identical");
        assert_eq!(
            cache.kept_answer(SERVER, UID).map(|kept| kept.confirmed_at),
            Some(1_000)
        );
        cache.record_answer(SERVER, UID, &fragment(false), 1_600).expect("different");
        assert_eq!(
            cache.kept_answer(SERVER, UID),
            Some(KeptAnswer {
                fragments: fragment(false),
                confirmed_at: 1_600
            })
        );
        let later = 1_600 + REFRESH_INTERVAL.as_secs();
        cache.record_answer(SERVER, UID, &fragment(false), later).expect("refresh");
        assert_eq!(
            cache.kept_answer(SERVER, UID).map(|kept| kept.confirmed_at),
            Some(later)
        );
    }

    /// Forgetting drops the answer and the backoff; forgetting nothing is fine.
    #[test]
    #[serial_test::parallel(env)]
    fn forgetting_drops_everything() {
        let (_dir, cache) = cache();
        cache.forget(SERVER, UID).expect("forget nothing");
        cache.record_answer(SERVER, UID, &fragment(true), 1_000).expect("record");
        cache.record_unreachable(SERVER, UID, "no answer", 1_001).expect("unreachable");
        cache.forget(SERVER, UID).expect("forget");
        assert_eq!(cache.kept_answer(SERVER, UID), None);
        assert_eq!(cache.backoff(SERVER, UID, 1_001), None);
    }

    /// Regression (Enabled-Practices EP1 review): an answer kept before the
    /// `extras` fragment was renamed is read back under the `extensions`
    /// name and spelling — document subtree and pins — so the enablement it
    /// holds is merged, not silently dropped until the answer expires. A
    /// fragment of another subsystem is left as it is.
    #[test]
    #[serial_test::parallel(env)]
    fn a_pre_rename_kept_answer_is_read_in_the_extensions_spelling() {
        let (_dir, cache) = cache();
        let legacy = vec![
            CachedFragment {
                name: "extras".to_string(),
                document: serde_json::json!({ "extras": { "probe": { "enabled": true } } }),
                enforced: vec!["extras.probe.enabled".to_string()],
            },
            CachedFragment {
                name: "other".to_string(),
                document: serde_json::json!({ "extras": { "x": 1 } }),
                enforced: vec!["extras.x".to_string()],
            },
        ];
        cache.record_answer(SERVER, UID, &legacy, 1_000).expect("record");
        let stored = std::fs::read_to_string(cache.path(SERVER, UID)).expect("read the entry");
        assert!(
            stored.contains("\"name\":\"extras\""),
            "vacuity: the file holds the legacy spelling: {stored}"
        );
        let mut expected = fragment(true);
        expected.push(legacy[1].clone());
        assert_eq!(
            cache.kept_answer(SERVER, UID),
            Some(KeptAnswer {
                fragments: expected,
                confirmed_at: 1_000
            })
        );
    }

    /// A corrupt file, a file of another format version, and a file that
    /// names another pair are all ignored.
    #[test]
    #[serial_test::parallel(env)]
    fn unreadable_or_foreign_files_are_ignored() {
        let (_dir, cache) = cache();
        cache.record_answer(SERVER, UID, &fragment(true), 1_000).expect("record");
        let path = cache.path(SERVER, UID);
        let good = std::fs::read_to_string(&path).expect("read the entry");

        std::fs::write(&path, "{ not json").expect("corrupt");
        assert_eq!(cache.kept_answer(SERVER, UID), None, "corrupt");

        let mut entry: Entry = serde_json::from_str(&good).expect("parse");
        entry.version = FORMAT_VERSION + 1;
        std::fs::write(&path, serde_json::to_vec(&entry).expect("json")).expect("write");
        assert_eq!(cache.kept_answer(SERVER, UID), None, "another version");

        let mut entry: Entry = serde_json::from_str(&good).expect("parse");
        entry.server = "https://other.example.test".to_string();
        std::fs::write(&path, serde_json::to_vec(&entry).expect("json")).expect("write");
        assert_eq!(cache.kept_answer(SERVER, UID), None, "another server");

        // Negative control: the original bytes are read again.
        std::fs::write(&path, good).expect("restore");
        assert!(cache.kept_answer(SERVER, UID).is_some());
    }

    /// The file name is a digest: an identity that looks like a path cannot
    /// place the file outside the cache directory.
    #[test]
    #[serial_test::parallel(env)]
    fn a_hostile_identity_cannot_shape_the_path() {
        let (_dir, cache) = cache();
        let hostile = "../../escape";
        let path = cache.path(SERVER, hostile);
        assert!(inside(&path, cache.dir()), "{}", path.display());
        cache.record_answer(SERVER, hostile, &fragment(true), 1).expect("record");
        assert!(path.is_file());
    }

    /// A kept answer stands in for the server for at most [`MAX_STALENESS`]
    /// after its confirmation, and not at all when its confirmation lies
    /// further ahead than one backoff window (the clock was set back).
    #[test]
    #[serial_test::parallel(env)]
    fn a_kept_answer_stands_in_for_a_bounded_time() {
        let kept = KeptAnswer {
            fragments: fragment(true),
            confirmed_at: 100_000,
        };
        let limit = MAX_STALENESS.as_secs();
        assert_eq!(kept.usable_at(100_000), Ok(()));
        assert_eq!(kept.usable_at(100_000 + limit), Ok(()), "at the bound");
        assert!(
            kept.usable_at(100_000 + limit + 1)
                .is_err_and(|reason| reason.contains("more than 24 hours ago")),
            "past the bound"
        );
        assert_eq!(
            kept.usable_at(100_000 - BACKOFF.as_secs()),
            Ok(()),
            "a small skew is tolerated"
        );
        assert!(
            kept.usable_at(100_000 - BACKOFF.as_secs() - 1)
                .is_err_and(|reason| reason.contains("in the future")),
            "a confirmation from the future"
        );
    }

    /// The cache directory is private to the user and each entry is `0600`,
    /// whatever the directory's mode was before.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_cache_is_private_to_the_user() {
        use std::os::unix::fs::PermissionsExt as _;
        let (_dir, cache) = cache();
        std::fs::create_dir_all(cache.dir()).expect("pre-create the directory");
        std::fs::set_permissions(cache.dir(), std::fs::Permissions::from_mode(0o777))
            .expect("open the directory up");
        cache.record_answer(SERVER, UID, &fragment(true), 1).expect("record");
        let mode = |path: &std::path::Path| {
            std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
        };
        assert_eq!(mode(cache.dir()), 0o700);
        assert_eq!(mode(&cache.path(SERVER, UID)), 0o600);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn times_render_as_rfc_3339() {
        assert_eq!(render_time(0), "1970-01-01T00:00:00+00:00");
    }
}
