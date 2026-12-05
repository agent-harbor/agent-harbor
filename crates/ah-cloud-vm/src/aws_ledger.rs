// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The AWS adapter's resource **ledger** (AWC-AREQ5 L1, AWC-AREQ7): every
//! resource id a run creates, written and synced before the create call
//! returns control, and every one the run's teardown removed (the ledger's
//! closed list). `specs/Cloud-VM-AWS-Account-Contract.md` § "The ledger" is
//! the documented format and location this module implements.
//!
//! - **Location.** One file per run, `<state>/cloud/aws/ledger/<run>.jsonl`,
//!   where `<state>` is Agent Harbor's per-user state directory
//!   (`ah_domain_types::workspace::ah_state_base_dir`: `AH_HOME` when set,
//!   else the platform's state root with the dev-checkout suffix,
//!   `specs/Local-State-Channels.md` § "State roots") and `<run>` is the run
//!   id the launch's session is narrowed to (its `ah:run` tag: the instance
//!   lease id), with every byte outside `[A-Za-z0-9_-]` written as `%XX`
//!   ([`ledger_file_name`]).
//! - **Format.** JSON Lines: one [`LedgerRecord`] object per line, UTF-8,
//!   each line ending in `\n`. Records are only ever appended.
//! - **Durability.** A create's records are written in one `write` and
//!   synced (`fdatasync`) before the create returns; when the append creates
//!   the file, the directory is synced too, and each directory the ledger
//!   creates on the way is synced into its parent
//!   (<https://man7.org/linux/man-pages/man2/fsync.2.html>: syncing a file
//!   does not make its directory entry durable).
//! - **A torn line.** A crash during an append can leave a last line without
//!   its `\n`, or one that does not parse. Such a line was never acknowledged
//!   (a create returns only after its line, newline included, is synced), so a
//!   reader skips it and counts it ([`LedgerContents::skipped_lines`]); every
//!   earlier line is intact, because nothing ever rewrites them. The next
//!   append starts on a fresh line, so a torn tail never swallows the record
//!   after it.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The format version every record carries (`v`).
pub const LEDGER_FORMAT_VERSION: u32 = 1;

/// The ledger directory below the state directory.
pub const LEDGER_SUBDIR: [&str; 3] = ["cloud", "aws", "ledger"];

/// The longest file name the common file systems admit (`NAME_MAX` of ext4,
/// XFS, Btrfs and APFS), in bytes.
const MAX_FILE_NAME_BYTES: usize = 255;

/// The layer that closes an entry when `ah`'s own teardown removes it
/// (AWC-AREQ5 L1; `ah` logs which layer removed a resource, AWC-AREQ7).
pub const LAYER_TEARDOWN: &str = "teardown";

/// The layer that closes an entry when `ah cloud aws reap` removes it: L1's
/// retry, run by hand (AWC-AREQ7; [`crate::aws_audit`]).
pub const LAYER_REAP: &str = "reap";

/// What a record says happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LedgerEvent {
    /// The run created the resource; appended before the create returned.
    Created,
    /// The resource was removed (the ledger's closed list).
    Closed,
    /// Removing the resource failed; it stays open.
    TeardownFailed,
}

/// One line of the ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerRecord {
    /// [`LEDGER_FORMAT_VERSION`].
    pub v: u32,
    /// What happened.
    pub event: LedgerEvent,
    /// The run id (the `ah:run` tag).
    pub run: String,
    /// The EC2 resource type, as `TagSpecification.N.ResourceType` names it:
    /// `instance`, `volume`, `network-interface`, `image`, `snapshot`,
    /// `security-group` (a contract launch's per-run group).
    pub kind: String,
    /// The resource id (`i-…`, `vol-…`, `eni-…`, `ami-…`, `snap-…`).
    pub id: String,
    /// The region the resource lives in.
    pub region: String,
    /// When it happened (UTC, RFC 3339, whole seconds).
    pub at: String,
    /// The EC2 action: the create call (`RunInstances`, `CreateImage`,
    /// `CreateSecurityGroup`) on a `created` record, the delete call on the
    /// others.
    pub call: String,
    /// The session id the run's STS session is named after (`created`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The resource this one was created with (the instance of a volume or
    /// network interface `RunInstances` made, the instance an image was made
    /// from).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The layer that removed it (`closed`): [`LAYER_TEARDOWN`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Why removing it failed (`teardown-failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl LedgerRecord {
    /// A `created` record of `kind` `id`, made by `call` now.
    pub fn created(
        run: &str,
        session: &str,
        kind: &str,
        id: &str,
        region: &str,
        call: &str,
        parent: Option<&str>,
    ) -> Self {
        Self {
            v: LEDGER_FORMAT_VERSION,
            event: LedgerEvent::Created,
            run: run.to_string(),
            kind: kind.to_string(),
            id: id.to_string(),
            region: region.to_string(),
            at: format_at(Utc::now()),
            call: call.to_string(),
            session: Some(session.to_string()),
            parent: parent.map(str::to_string),
            layer: None,
            error: None,
        }
    }

    /// The `closed` record of `entry`, removed by `call` in `layer` now.
    pub fn closed(entry: &LedgerRecord, call: &str, layer: &str) -> Self {
        Self {
            v: LEDGER_FORMAT_VERSION,
            event: LedgerEvent::Closed,
            run: entry.run.clone(),
            kind: entry.kind.clone(),
            id: entry.id.clone(),
            region: entry.region.clone(),
            at: format_at(Utc::now()),
            call: call.to_string(),
            session: None,
            parent: entry.parent.clone(),
            layer: Some(layer.to_string()),
            error: None,
        }
    }

    /// The `teardown-failed` record of `entry`: `call` failed with `error`
    /// in `ah`'s own teardown ([`LAYER_TEARDOWN`]).
    pub fn teardown_failed(entry: &LedgerRecord, call: &str, error: &str) -> Self {
        Self::failed_in_layer(entry, call, LAYER_TEARDOWN, error)
    }

    /// The `teardown-failed` record of `entry`: `call`, made by `layer`
    /// ([`LAYER_TEARDOWN`] or [`LAYER_REAP`]), failed with `error`.
    pub fn failed_in_layer(entry: &LedgerRecord, call: &str, layer: &str, error: &str) -> Self {
        Self {
            v: LEDGER_FORMAT_VERSION,
            event: LedgerEvent::TeardownFailed,
            run: entry.run.clone(),
            kind: entry.kind.clone(),
            id: entry.id.clone(),
            region: entry.region.clone(),
            at: format_at(Utc::now()),
            call: call.to_string(),
            session: None,
            parent: entry.parent.clone(),
            layer: Some(layer.to_string()),
            error: Some(error.to_string()),
        }
    }
}

/// `at`'s fixed form: UTC, whole seconds, `Z`.
fn format_at(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// What a ledger file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerContents {
    /// Every record that parsed, in file order.
    pub records: Vec<LedgerRecord>,
    /// Lines skipped as torn: an unterminated last line, or a line that does
    /// not parse as a record.
    pub skipped_lines: usize,
}

impl LedgerContents {
    /// The `created` records.
    pub fn created(&self) -> impl Iterator<Item = &LedgerRecord> {
        self.records.iter().filter(|r| r.event == LedgerEvent::Created)
    }

    /// The `created` records no `closed` record follows: what the run still
    /// owns as far as the ledger knows.
    pub fn open(&self) -> Vec<&LedgerRecord> {
        let closed: BTreeSet<(&str, &str)> = self
            .records
            .iter()
            .filter(|r| r.event == LedgerEvent::Closed)
            .map(|r| (r.kind.as_str(), r.id.as_str()))
            .collect();
        let mut seen = BTreeSet::new();
        self.created()
            .filter(|r| !closed.contains(&(r.kind.as_str(), r.id.as_str())))
            // A retried create (the same `ClientToken`) returns the same id;
            // it is one resource.
            .filter(|r| seen.insert((r.kind.as_str(), r.id.as_str())))
            .collect()
    }

    /// The `closed` records: the ledger's closed list.
    pub fn closed(&self) -> impl Iterator<Item = &LedgerRecord> {
        self.records.iter().filter(|r| r.event == LedgerEvent::Closed)
    }
}

/// The ledger's default directory: `<state>/cloud/aws/ledger`, `None` when
/// the platform has no state directory (no home).
pub fn default_ledger_dir() -> Option<PathBuf> {
    let mut dir = ah_domain_types::workspace::ah_state_base_dir()?;
    for part in LEDGER_SUBDIR {
        dir.push(part);
    }
    Some(dir)
}

/// The file name of `run`'s ledger: `<run>.jsonl`, every byte outside
/// `[A-Za-z0-9_-]` written as `%XX` (a run id may hold `:`, `/`, `.` and
/// other characters a file name must not, `aws_session::AwsSessionContext`).
pub fn ledger_file_name(run: &str) -> String {
    let mut name = String::with_capacity(run.len() + 6);
    for b in run.bytes() {
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
            name.push(b as char);
        } else {
            name.push_str(&format!("%{b:02X}"));
        }
    }
    name.push_str(".jsonl");
    name
}

/// One run's ledger file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLedger {
    dir: PathBuf,
    path: PathBuf,
}

impl RunLedger {
    /// The ledger of `run` in `dir`. Performs no I/O.
    pub fn new(dir: &Path, run: &str) -> Self {
        Self {
            dir: dir.to_path_buf(),
            path: dir.join(ledger_file_name(run)),
        }
    }

    /// The ledger file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Create the ledger's directory (and its missing ancestors), each one
    /// synced into its parent, and check that the ledger file can be
    /// written there. A launch calls this before its create call, so a
    /// ledger that cannot be written refuses the launch before AWS is asked
    /// to create anything. The file itself is created by the first
    /// [`Self::append`], so a launch that creates nothing leaves no file.
    ///
    /// The checks: the file name fits a file system's name limit (a run id
    /// is up to 128 bytes and each escaped byte takes three, so a legal run
    /// id can exceed it), and the directory admits a new file (an existing
    /// ledger is opened for appending instead; a new one is probed by
    /// creating and removing a scratch file beside it, so a read-only
    /// directory is caught before AWS creates anything rather than after).
    pub fn prepare(&self) -> io::Result<()> {
        let name_len = self.path.file_name().map_or(0, |n| n.len());
        if name_len > MAX_FILE_NAME_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the ledger file name is {name_len} bytes, over the {MAX_FILE_NAME_BYTES}-byte \
                     limit of a file name"
                ),
            ));
        }
        create_dir_durably(&self.dir)?;
        if self.path.exists() {
            OpenOptions::new().append(true).open(&self.path)?;
            return Ok(());
        }
        // Unique per process and call, so concurrent launches never remove
        // each other's probe.
        static PROBES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = PROBES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let probe = self.dir.join(format!(".probe-{}-{n}", std::process::id()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&probe)?;
        std::fs::remove_file(&probe)
    }

    /// Append `records` as one write and sync it before returning. When the
    /// append creates the file, the directory is synced too. A file whose
    /// last line is torn (no `\n`) gets one first, so the torn bytes stay a
    /// line of their own.
    pub fn append(&self, records: &[LedgerRecord]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        self.prepare()?;
        let mut text = String::new();
        for record in records {
            let line = serde_json::to_string(record).map_err(io::Error::other)?;
            text.push_str(&line);
            text.push('\n');
        }
        let mut options = OpenOptions::new();
        options.read(true).append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let existed = self.path.exists();
        let mut file = options.open(&self.path)?;
        let len = file.metadata()?.len();
        if len > 0 {
            let mut last = [0u8; 1];
            file.seek(SeekFrom::Start(len - 1))?;
            file.read_exact(&mut last)?;
            if last[0] != b'\n' {
                text.insert(0, '\n');
            }
        }
        file.write_all(text.as_bytes())?;
        file.sync_data()?;
        if !existed {
            sync_dir(&self.dir)?;
        }
        Ok(())
    }

    /// Read the ledger; a missing file is an empty ledger.
    pub fn read(&self) -> io::Result<LedgerContents> {
        read_ledger(&self.path)
    }
}

/// Read the ledger file at `path` (see the module docs for how a torn line is
/// treated). A missing file is an empty ledger.
pub fn read_ledger(path: &Path) -> io::Result<LedgerContents> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(LedgerContents::default()),
        Err(e) => return Err(e),
    };
    Ok(parse_ledger(&bytes))
}

/// Every run ledger in `dir` (each `*.jsonl` file), read, in file-name
/// order. A missing directory holds none. A file that cannot be read is
/// returned with its error, so one unreadable ledger hides no other.
pub fn read_ledger_dir(dir: &Path) -> io::Result<Vec<(PathBuf, io::Result<LedgerContents>)>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl") && path.is_file())
        .collect();
    paths.sort();
    Ok(paths
        .into_iter()
        .map(|path| {
            let contents = read_ledger(&path);
            (path, contents)
        })
        .collect())
}

/// Parse a ledger's bytes.
pub fn parse_ledger(bytes: &[u8]) -> LedgerContents {
    let mut out = LedgerContents::default();
    let mut lines: Vec<&[u8]> = bytes.split(|b| *b == b'\n').collect();
    // `split` yields the text after the last `\n`: empty for a well-formed
    // file, the torn tail otherwise.
    if lines.pop().is_some_and(|tail| !tail.is_empty()) {
        out.skipped_lines += 1;
    }
    for line in lines {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match serde_json::from_slice::<LedgerRecord>(line) {
            Ok(record) => out.records.push(record),
            Err(_) => out.skipped_lines += 1,
        }
    }
    out
}

/// Create `dir` and every missing ancestor, syncing each new directory's
/// parent so its entry survives a crash.
fn create_dir_durably(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(path) = cursor {
        if path.is_dir() {
            break;
        }
        missing.push(path.to_path_buf());
        cursor = path.parent();
    }
    for path in missing.into_iter().rev() {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        match builder.create(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => continue,
            Err(e) => return Err(e),
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            sync_dir(parent)?;
        }
    }
    Ok(())
}

/// Sync a directory's entries. Windows cannot open a directory as a file for
/// syncing, and its file system journals directory entries itself.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str) -> LedgerRecord {
        LedgerRecord::created(
            "lease-1",
            "sess-1",
            "instance",
            id,
            "us-east-1",
            "RunInstances",
            None,
        )
    }

    #[test]
    fn a_run_id_becomes_a_safe_file_name() {
        assert_eq!(ledger_file_name("lease-abc_1"), "lease-abc_1.jsonl");
        assert_eq!(ledger_file_name(".."), "%2E%2E.jsonl");
        assert_eq!(ledger_file_name("a/b:c"), "a%2Fb%3Ac.jsonl");
    }

    /// A legal run id whose escaped file name is over the name limit is
    /// refused by `prepare`, before any create, not by the append after it.
    #[test]
    fn prepare_refuses_a_file_name_over_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let fits = RunLedger::new(dir.path(), &"a".repeat(128));
        fits.prepare().expect("a 134-byte name fits");
        let long = RunLedger::new(dir.path(), &"/".repeat(128));
        let err = long.prepare().expect_err("a 390-byte name does not fit");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{err}");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "no file is left"
        );
    }

    /// A directory that admits no new file is refused by `prepare`, and the
    /// probe leaves nothing behind in a writable one.
    #[cfg(unix)]
    #[test]
    fn prepare_refuses_a_directory_that_admits_no_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let ledger = RunLedger::new(dir.path(), "lease-1");
        ledger.prepare().expect("a writable directory");
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            0,
            "the probe is removed"
        );
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let refused = ledger.prepare();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            refused.expect_err("a read-only directory").kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn open_entries_are_created_minus_closed() {
        let a = record("i-a");
        let b = record("i-b");
        let contents = LedgerContents {
            records: vec![
                a.clone(),
                b.clone(),
                a.clone(),
                LedgerRecord::closed(&b, "TerminateInstances", LAYER_TEARDOWN),
                LedgerRecord::teardown_failed(&a, "TerminateInstances", "boom"),
            ],
            skipped_lines: 0,
        };
        let open: Vec<&str> = contents.open().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(open, ["i-a"]);
        assert_eq!(contents.closed().count(), 1);
    }
}
