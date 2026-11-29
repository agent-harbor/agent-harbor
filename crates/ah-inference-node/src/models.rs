// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Model management (Inference-Node.md IN-AREQ2 and IN-AREQ3).
//!
//! The manager keeps each catalog model in its own directory under the models
//! directory:
//!
//! ```text
//! <models-dir>/<model-id>/
//!     <file paths from the catalog>
//!     <file>.partial          a download in progress or interrupted
//!     .lock                   flock(2): exclusive while pulling or pruning,
//!                             shared while an engine serves the model
//!     .verified               the digests the last full verification saw
//!     .digest-mismatch        the file whose digest did not match
//! ```
//!
//! **Concurrency.** Every process that touches a model takes the model's
//! `.lock` with `flock(2)` (through `fs2`): a pull or a prune takes it
//! exclusively, a running engine holds it shared for as long as it serves the
//! model ([`ModelLease`]). That is what lets `prune` refuse a model an engine
//! has open without asking the engines, and lets `list` tell "in use" from
//! "being downloaded" (<https://man7.org/linux/man-pages/man2/flock.2.html>).
//!
//! **Resumable downloads.** A download writes `<file>.partial`. A later pull
//! hashes the bytes already there and asks the source for the rest with an
//! HTTP `Range` request (RFC 9110 §14.2). A source that answers 200 instead
//! of 206 restarts the file from the first byte.
//!
//! **Verification.** A file is moved into place only when its size and
//! sha256 match the catalog. `verify` re-hashes every file; a mismatch writes
//! `.digest-mismatch`, which makes the model's state `digest-mismatch` until a
//! pull replaces the file, so a corrupted model is never served.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use fs2::FileExt;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::catalog::{Catalog, ModelEntry, ModelFile, is_valid_model_id};

/// The suffix of a file being downloaded.
pub const PARTIAL_SUFFIX: &str = ".partial";
const LOCK_FILE: &str = ".lock";
const VERIFIED_FILE: &str = ".verified";
const MISMATCH_FILE: &str = ".digest-mismatch";
const HASH_BUFFER: usize = 1 << 20;

/// The state of one model on disk (IN-AREQ3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum ModelState {
    /// Not (completely) present, and nobody is downloading it.
    Absent,
    /// A pull holds the model's lock and is writing it.
    Downloading,
    /// Every file is present and matched the catalog when last verified.
    Verified,
    /// A file did not match its catalog digest; the model is not served.
    DigestMismatch { file: String },
    /// Verified, and an engine holds it open.
    InUse,
}

/// One model's entry in [`ModelManager::list`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStatus {
    pub id: String,
    #[serde(flatten)]
    pub state: ModelState,
    /// The catalog size of all its files, in bytes.
    pub size: u64,
    /// The bytes present on disk, final and partial files together.
    pub bytes_present: u64,
    /// Whether a configured engine uses it.
    pub enabled: bool,
}

/// What [`ModelManager::prune`] did.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PruneReport {
    /// Directories removed (or that would be, on a dry run), with their sizes.
    pub removed: Vec<(String, u64)>,
    /// Directories kept because an engine or a pull holds them.
    pub busy: Vec<String>,
}

/// Why a model operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    #[error("model {0:?} is not in the catalog")]
    NotInCatalog(String),
    #[error("model {0:?} is busy: another pull holds it, or an engine is serving it")]
    Busy(String),
    #[error("model {model:?} is not ready to serve: {state:?}")]
    NotReady { model: String, state: ModelState },
    #[error("{url}: the source answered HTTP {status}")]
    Http { url: String, status: u16 },
    #[error("{url}: {source}")]
    Transport {
        url: String,
        #[source]
        source: reqwest::Error,
    },
    #[error("{file}: the download stopped at {have} of {total} bytes; pull again to resume")]
    Interrupted { file: String, have: u64, total: u64 },
    #[error("{file}: the source sent more than the catalog's {total} bytes")]
    TooLong { file: String, total: u64 },
    #[error("{file}: sha256 {actual} does not match the catalog's {expected}")]
    DigestMismatch {
        file: String,
        expected: String,
        actual: String,
    },
    #[error("{file}: size {actual} does not match the catalog's {expected}")]
    SizeMismatch {
        file: String,
        expected: u64,
        actual: u64,
    },
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> ModelError + '_ {
    move |source| ModelError::Io {
        path: path.display().to_string(),
        source,
    }
}

/// The digests a full verification saw, written to `.verified`.
#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
struct VerifiedMarker {
    revision: String,
    files: BTreeMap<String, String>,
}

impl VerifiedMarker {
    fn of(entry: &ModelEntry) -> Self {
        Self {
            revision: entry.revision.clone(),
            files: entry.files.iter().map(|f| (f.path.clone(), f.sha256.clone())).collect(),
        }
    }
}

/// Holds a model's lock shared for as long as an engine serves it.
///
/// Dropping the lease releases the lock (the file is closed).
#[derive(Debug)]
pub struct ModelLease {
    _lock: File,
    dir: PathBuf,
}

impl ModelLease {
    /// The directory that holds the model's files.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Keeps the lease's lock open across `exec(2)`: Rust opens files with
    /// `O_CLOEXEC`, so without this an engine exec-ed in place would drop
    /// the shared lock, and `prune` could remove the model under it.
    /// flock(2) locks belong to the open file description, so the exec-ed
    /// engine holds the lock until it exits.
    pub fn keep_across_exec(&self) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let fd = self._lock.as_raw_fd();
        // SAFETY: fcntl(2) on a descriptor this lease owns.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Downloads, verifies, lists and prunes catalog models in one directory.
#[derive(Debug, Clone)]
pub struct ModelManager {
    dir: PathBuf,
    client: reqwest::Client,
    mirror: Option<Url>,
    attempts: u32,
}

impl ModelManager {
    /// A manager for `dir`. With a `mirror`, files are fetched from
    /// `<mirror>/<sha256>` instead of their catalog URLs.
    pub fn new(dir: impl Into<PathBuf>, mirror: Option<Url>) -> Result<Self, ModelError> {
        let client = reqwest::Client::builder()
            .user_agent(concat!(
                "agent-harbor-inference-node/",
                env!("CARGO_PKG_VERSION")
            ))
            .connect_timeout(Duration::from_secs(30))
            .read_timeout(Duration::from_secs(120))
            .build()
            .map_err(|source| ModelError::Transport {
                url: "(client)".into(),
                source,
            })?;
        Ok(Self {
            dir: dir.into(),
            client,
            mirror,
            attempts: 3,
        })
    }

    /// How many times one pull tries each file before giving up (each retry
    /// resumes from the bytes already written). At least 1.
    pub fn with_attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts.max(1);
        self
    }

    /// The models directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn model_dir(&self, id: &str) -> PathBuf {
        self.dir.join(id)
    }

    fn open_lock(&self, id: &str) -> Result<File, ModelError> {
        let dir = self.model_dir(id);
        fs::create_dir_all(&dir).map_err(io_err(&dir))?;
        let path = dir.join(LOCK_FILE);
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(io_err(&path))
    }

    /// The state of one model.
    pub fn state(&self, entry: &ModelEntry) -> Result<ModelState, ModelError> {
        let dir = self.model_dir(&entry.id);
        if !dir.exists() {
            return Ok(ModelState::Absent);
        }
        if let Some(file) = read_mismatch(&dir) {
            return Ok(ModelState::DigestMismatch { file });
        }
        let lock = self.open_lock(&entry.id)?;
        let complete = self.marker_matches(entry) && self.sizes_match(entry);
        match lock.try_lock_exclusive() {
            Ok(()) => {
                // Nobody holds it: the files tell.
                let _ = FileExt::unlock(&lock);
                Ok(if complete {
                    ModelState::Verified
                } else {
                    ModelState::Absent
                })
            }
            Err(_) => {
                // Held: a pull (exclusive) leaves partial files; an engine
                // (shared) holds a complete, verified model.
                if complete && !self.has_partial(entry) {
                    Ok(ModelState::InUse)
                } else {
                    Ok(ModelState::Downloading)
                }
            }
        }
    }

    fn marker_matches(&self, entry: &ModelEntry) -> bool {
        let path = self.model_dir(&entry.id).join(VERIFIED_FILE);
        fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<VerifiedMarker>(&b).ok())
            .is_some_and(|m| m == VerifiedMarker::of(entry))
    }

    fn sizes_match(&self, entry: &ModelEntry) -> bool {
        let dir = self.model_dir(&entry.id);
        entry
            .files
            .iter()
            .all(|f| fs::metadata(dir.join(&f.path)).is_ok_and(|m| m.len() == f.size))
    }

    fn has_partial(&self, entry: &ModelEntry) -> bool {
        let dir = self.model_dir(&entry.id);
        entry.files.iter().any(|f| partial_path(&dir.join(&f.path)).exists())
    }

    fn bytes_present(&self, entry: &ModelEntry) -> u64 {
        let dir = self.model_dir(&entry.id);
        entry
            .files
            .iter()
            .map(|f| {
                let path = dir.join(&f.path);
                let full = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let part = fs::metadata(partial_path(&path)).map(|m| m.len()).unwrap_or(0);
                full.max(part)
            })
            .sum()
    }

    /// Every catalog model, with its state, ordered by id.
    pub fn list(
        &self,
        catalog: &Catalog,
        enabled: &BTreeSet<String>,
    ) -> Result<Vec<ModelStatus>, ModelError> {
        catalog
            .models()
            .map(|entry| {
                Ok(ModelStatus {
                    id: entry.id.clone(),
                    state: self.state(entry)?,
                    size: entry.total_size(),
                    bytes_present: self.bytes_present(entry),
                    enabled: enabled.contains(&entry.id),
                })
            })
            .collect()
    }

    /// Downloads every file of `entry` that is not already in place, verifies
    /// it, and marks the model verified. `progress` is called with the bytes
    /// written so far and the model's total.
    pub async fn pull(
        &self,
        entry: &ModelEntry,
        progress: &(dyn Fn(u64, u64) + Sync),
    ) -> Result<(), ModelError> {
        let lock = self.open_lock(&entry.id)?;
        lock.try_lock_exclusive().map_err(|_| ModelError::Busy(entry.id.clone()))?;
        let dir = self.model_dir(&entry.id);
        let total = entry.total_size();
        let mut done_before = 0u64;
        // A pull replaces whatever a failed verification flagged.
        remove_if_exists(&dir.join(MISMATCH_FILE))?;
        for file in &entry.files {
            let dest = dir.join(&file.path);
            // A file already in place is kept when the last verification
            // listed it, or when it hashes to the catalog digest now (a pull
            // interrupted after some files completed leaves no marker).
            let in_place = fs::metadata(&dest).is_ok_and(|m| m.len() == file.size);
            let already =
                in_place && (self.marker_matches(entry) || verify_file(&dest, file).is_ok());
            if in_place && !already {
                remove_if_exists(&dest)?;
            }
            if !already {
                remove_if_exists(&dir.join(VERIFIED_FILE))?;
                let mut last_err = None;
                for _ in 0..self.attempts {
                    let report = |have: u64| progress(done_before + have, total);
                    match self.download_file(file, &dest, &report).await {
                        Ok(()) => {
                            last_err = None;
                            break;
                        }
                        // Only an interrupted or failed transfer is worth retrying.
                        Err(
                            e @ (ModelError::Interrupted { .. } | ModelError::Transport { .. }),
                        ) => last_err = Some(e),
                        Err(e) => return Err(e),
                    }
                }
                if let Some(e) = last_err {
                    return Err(e);
                }
            }
            done_before += file.size;
            progress(done_before, total);
        }
        write_marker(&dir, entry)?;
        drop(lock);
        Ok(())
    }

    fn source_url(&self, file: &ModelFile) -> Result<Url, ModelError> {
        match &self.mirror {
            None => Ok(file.url.clone()),
            Some(mirror) => {
                let mut base = mirror.clone();
                if !base.path().ends_with('/') {
                    base.set_path(&format!("{}/", base.path()));
                }
                base.join(&file.sha256).map_err(|e| ModelError::Io {
                    path: mirror.to_string(),
                    source: io::Error::new(io::ErrorKind::InvalidInput, e),
                })
            }
        }
    }

    async fn download_file(
        &self,
        file: &ModelFile,
        dest: &Path,
        progress: &(dyn Fn(u64) + Sync),
    ) -> Result<(), ModelError> {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(io_err(parent))?;
        }
        let partial = partial_path(dest);
        let mut have = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
        if have > file.size {
            remove_if_exists(&partial)?;
            have = 0;
        }
        // Hash what an earlier attempt already wrote, so the digest covers
        // the whole file without downloading it again.
        let mut hasher = Sha256::new();
        if have > 0 {
            hash_prefix(&partial, have, &mut hasher)?;
        }
        if have < file.size {
            let url = self.source_url(file)?;
            let mut request = self.client.get(url.clone());
            if have > 0 {
                request = request.header(reqwest::header::RANGE, format!("bytes={have}-"));
            }
            let response = request.send().await.map_err(|source| ModelError::Transport {
                url: url.to_string(),
                source,
            })?;
            let status = response.status().as_u16();
            match status {
                206 if have > 0 && content_range_start(&response) == Some(have) => {}
                200 | 206 => {
                    // The source ignored or mis-answered the range: start over.
                    if have > 0 {
                        remove_if_exists(&partial)?;
                        have = 0;
                        hasher = Sha256::new();
                    }
                }
                _ => {
                    return Err(ModelError::Http {
                        url: url.to_string(),
                        status,
                    });
                }
            }
            let mut out = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&partial)
                .map_err(io_err(&partial))?;
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = match chunk {
                    Ok(c) => c,
                    Err(_) => break, // An interrupted body: report below, keep the partial.
                };
                if have + chunk.len() as u64 > file.size {
                    drop(out);
                    remove_if_exists(&partial)?;
                    return Err(ModelError::TooLong {
                        file: file.path.clone(),
                        total: file.size,
                    });
                }
                out.write_all(&chunk).map_err(io_err(&partial))?;
                hasher.update(&chunk);
                have += chunk.len() as u64;
                progress(have);
            }
            out.sync_all().map_err(io_err(&partial))?;
            if have < file.size {
                return Err(ModelError::Interrupted {
                    file: file.path.clone(),
                    have,
                    total: file.size,
                });
            }
        }
        let actual = hex::encode(hasher.finalize());
        if actual != file.sha256 {
            remove_if_exists(&partial)?;
            return Err(ModelError::DigestMismatch {
                file: file.path.clone(),
                expected: file.sha256.clone(),
                actual,
            });
        }
        fs::rename(&partial, dest).map_err(io_err(dest))?;
        Ok(())
    }

    /// Re-hashes every file of `entry` against the catalog. On success the
    /// model is marked verified; on a mismatch it is marked
    /// `digest-mismatch` and the error names the file.
    pub fn verify(&self, entry: &ModelEntry) -> Result<(), ModelError> {
        let lock = self.open_lock(&entry.id)?;
        // Shared: verification may run while an engine serves the model, but
        // not while a pull rewrites it.
        lock.try_lock_shared().map_err(|_| ModelError::Busy(entry.id.clone()))?;
        let dir = self.model_dir(&entry.id);
        for file in &entry.files {
            let path = dir.join(&file.path);
            let result = verify_file(&path, file);
            if let Err(err) = result {
                remove_if_exists(&dir.join(VERIFIED_FILE))?;
                if matches!(
                    err,
                    ModelError::DigestMismatch { .. } | ModelError::SizeMismatch { .. }
                ) {
                    fs::write(dir.join(MISMATCH_FILE), &file.path).map_err(io_err(&dir))?;
                }
                return Err(err);
            }
        }
        remove_if_exists(&dir.join(MISMATCH_FILE))?;
        write_marker(&dir, entry)?;
        Ok(())
    }

    /// Takes a shared lease on a verified model for an engine to serve.
    /// With `full_verify`, every file is re-hashed first (IN-AREQ2); without
    /// it, the `.verified` marker and the file sizes must match.
    pub fn lease(&self, entry: &ModelEntry, full_verify: bool) -> Result<ModelLease, ModelError> {
        if full_verify {
            self.verify(entry)?;
        }
        let lock = self.open_lock(&entry.id)?;
        lock.try_lock_shared().map_err(|_| ModelError::Busy(entry.id.clone()))?;
        let dir = self.model_dir(&entry.id);
        if let Some(file) = read_mismatch(&dir) {
            return Err(ModelError::NotReady {
                model: entry.id.clone(),
                state: ModelState::DigestMismatch { file },
            });
        }
        if !(self.marker_matches(entry) && self.sizes_match(entry)) {
            return Err(ModelError::NotReady {
                model: entry.id.clone(),
                state: ModelState::Absent,
            });
        }
        Ok(ModelLease { _lock: lock, dir })
    }

    /// Removes every model directory whose id is not in `keep`, including
    /// directories of models the catalog no longer names. A directory whose
    /// lock is held (an engine serves it, or a pull writes it) is never
    /// removed. With `dry_run`, only reports.
    pub fn prune(&self, keep: &BTreeSet<String>, dry_run: bool) -> Result<PruneReport, ModelError> {
        let mut report = PruneReport::default();
        let entries = match fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(report),
            Err(e) => return Err(io_err(&self.dir)(e)),
        };
        let mut names: Vec<String> = Vec::new();
        for item in entries {
            let item = item.map_err(io_err(&self.dir))?;
            let name = item.file_name().to_string_lossy().into_owned();
            // Only directories the manager could have made.
            if item.file_type().map_err(io_err(&item.path()))?.is_dir() && is_valid_model_id(&name)
            {
                names.push(name);
            }
        }
        names.sort();
        for name in names {
            if keep.contains(&name) {
                continue;
            }
            let lock = self.open_lock(&name)?;
            if lock.try_lock_exclusive().is_err() {
                report.busy.push(name);
                continue;
            }
            let dir = self.model_dir(&name);
            let size = dir_size(&dir);
            if !dry_run {
                fs::remove_dir_all(&dir).map_err(io_err(&dir))?;
            }
            report.removed.push((name, size));
        }
        Ok(report)
    }
}

fn partial_path(dest: &Path) -> PathBuf {
    let mut s = dest.as_os_str().to_owned();
    s.push(PARTIAL_SUFFIX);
    PathBuf::from(s)
}

fn read_mismatch(dir: &Path) -> Option<String> {
    fs::read_to_string(dir.join(MISMATCH_FILE)).ok()
}

fn remove_if_exists(path: &Path) -> Result<(), ModelError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(path)(e)),
    }
}

fn write_marker(dir: &Path, entry: &ModelEntry) -> Result<(), ModelError> {
    let path = dir.join(VERIFIED_FILE);
    let tmp = dir.join(format!("{VERIFIED_FILE}.tmp"));
    let body =
        serde_json::to_vec_pretty(&VerifiedMarker::of(entry)).expect("the marker serialises");
    fs::write(&tmp, body).map_err(io_err(&tmp))?;
    fs::rename(&tmp, &path).map_err(io_err(&path))
}

fn content_range_start(response: &reqwest::Response) -> Option<u64> {
    // "Content-Range: bytes <start>-<end>/<size>" (RFC 9110 §14.4).
    let value = response.headers().get(reqwest::header::CONTENT_RANGE)?.to_str().ok()?;
    let rest = value.strip_prefix("bytes ")?;
    rest.split('-').next()?.trim().parse().ok()
}

fn hash_prefix(path: &Path, len: u64, hasher: &mut Sha256) -> Result<(), ModelError> {
    let mut f = File::open(path).map_err(io_err(path))?;
    let mut remaining = len;
    let mut buf = vec![0u8; HASH_BUFFER];
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        f.read_exact(&mut buf[..want]).map_err(io_err(path))?;
        hasher.update(&buf[..want]);
        remaining -= want as u64;
    }
    Ok(())
}

fn verify_file(path: &Path, file: &ModelFile) -> Result<(), ModelError> {
    let meta = fs::metadata(path).map_err(io_err(path))?;
    if meta.len() != file.size {
        return Err(ModelError::SizeMismatch {
            file: file.path.clone(),
            expected: file.size,
            actual: meta.len(),
        });
    }
    let mut hasher = Sha256::new();
    hash_prefix(path, file.size, &mut hasher)?;
    let actual = hex::encode(hasher.finalize());
    if actual != file.sha256 {
        return Err(ModelError::DigestMismatch {
            file: file.path.clone(),
            expected: file.sha256.clone(),
            actual,
        });
    }
    Ok(())
}

fn dir_size(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push(e.path()),
                Ok(_) => total += e.metadata().map(|m| m.len()).unwrap_or(0),
                Err(_) => {}
            }
        }
    }
    total
}
