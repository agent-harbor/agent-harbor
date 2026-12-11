// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The gated, operator-run conversion of an existing plaintext SQLite
//! database (`daemon.sqlite`) to a SQLCipher page-encrypted one
//! (`specs/Encrypted-Chat-History-Database.md` § "Converting an existing
//! database is a gated step (SDS-AREQ14, SDS-AREQ15)").
//!
//! No open converts an existing file (SDS-AREQ14): the daemon's start opens a
//! plaintext `daemon.sqlite` as it is, and a keyed open refuses one
//! ([`crate::Error::PlaintextNotConverted`]). The conversion is this step
//! alone, run by an operator in a planned window (`ah server
//! encrypt-database`). Pin 25.3 converted the fleet hub's 42 GB file at its
//! first start, with no switch, no backup and no key escrow: 53 minutes down
//! and no rollback. So [`convert_database`]
//!
//! 1. checks the key escrow before anything else (SDS-AREQ15): a file outside
//!    the database's directory holding the same key ([`check_key_escrow`]);
//!    and refuses a backup path inside a directory sandboxed agents read, and
//!    a database whose SDS3 copy of the chat history is not verified, since
//!    step 5 removes that migration's backup (issue #71);
//! 2. takes SQLite's exclusive lock, so a running daemon, recorder or viewer
//!    makes it refuse with the file unchanged (decision 3b);
//! 3. holding the lock, writes the backup with `VACUUM INTO`
//!    (<https://www.sqlite.org/lang_vacuum.html#vacuuminto>) into a new file
//!    readable by its owner only, syncs it, and
//!    verifies it: `PRAGMA integrity_check`
//!    (<https://www.sqlite.org/pragma.html#pragma_integrity_check>) answers
//!    `ok` and every table has the source's row count;
//! 4. exports the database into a keyed copy with `sqlcipher_export`
//!    (<https://www.zetetic.net/sqlcipher/sqlcipher-api/#sqlcipher_export>,
//!    the conversion SDS2 proved), checks every table's row count in the copy,
//!    and only then renames the copy into place;
//! 5. removes the SDS3 migration's backup of the database
//!    (`*.pre-sds3.bak` and its sidecars,
//!    [`crate::history::migration::remove_pre_migration_backup`]): a
//!    plaintext copy of the database that would otherwise stay beside the
//!    encrypted file;
//!
//! and reports each phase as it starts and ends, and the size of the file it
//! is writing every [`ConversionRequest::progress_interval`] while a phase
//! runs. A refusal or failure before the rename leaves the database
//! byte-identical.

use std::path::{Path, PathBuf};
use std::str::FromStr as _;
use std::time::{Duration, Instant};

use ah_vault_crypto::SymmetricKey;
use sqlx::{ConnectOptions as _, Connection as _, Executor as _};
use zeroize::Zeroizing;

/// How long the conversion waits for SQLite's exclusive lock: long enough for
/// connections that are closing, short enough to report a holder at once.
pub const EXCLUSIVITY_WAIT: Duration = Duration::from_secs(1);

/// How often a running phase reports the size of the file it writes, by
/// default (a 42 GB export runs for tens of minutes).
pub const PROGRESS_INTERVAL: Duration = Duration::from_secs(30);

/// The suffix of the keyed copy written beside the database before it
/// replaces it.
pub const ENCRYPTED_COPY_SUFFIX: &str = ".sds3-enc.tmp";

/// What the replaced plaintext inode holds after the conversion: not a SQLite
/// header, so a connection still holding that inode fails with "file is not a
/// database" instead of writing where nothing reads.
#[cfg(not(windows))]
const REPLACED_FILE_MARKER: &[u8] =
    b"agent-harbor: replaced by an encrypted copy of this database (SDS3)\n";

/// A phase of [`convert_database`], in the order they run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversionPhase {
    /// Taking SQLite's exclusive lock and counting every table's rows.
    Lock,
    /// Writing the backup with `VACUUM INTO`.
    Backup,
    /// `integrity_check` and row counts of the backup.
    VerifyBackup,
    /// Writing the keyed copy with `sqlcipher_export`.
    Export,
    /// Row counts of the keyed copy.
    VerifyExport,
    /// Renaming the keyed copy into place and neutralizing the old inode.
    Replace,
}

impl ConversionPhase {
    /// The phase's name in a progress line.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Lock => "lock",
            Self::Backup => "backup",
            Self::VerifyBackup => "verify-backup",
            Self::Export => "export",
            Self::VerifyExport => "verify-export",
            Self::Replace => "replace",
        }
    }
}

/// One progress report of [`convert_database`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversionProgress {
    /// A phase started.
    Started {
        /// The phase.
        phase: ConversionPhase,
    },
    /// A phase that writes a file is still running; the file has `bytes`.
    Writing {
        /// The phase.
        phase: ConversionPhase,
        /// The file it writes.
        path: PathBuf,
        /// Its size now.
        bytes: u64,
    },
    /// A phase ended.
    Finished {
        /// The phase.
        phase: ConversionPhase,
        /// How long it ran.
        elapsed: Duration,
        /// The size of the file it wrote, for a phase that writes one.
        bytes: Option<u64>,
    },
}

impl std::fmt::Display for ConversionProgress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Started { phase } => write!(f, "{}: started", phase.name()),
            Self::Writing { phase, path, bytes } => {
                write!(
                    f,
                    "{}: {} holds {bytes} bytes",
                    phase.name(),
                    path.display()
                )
            }
            Self::Finished {
                phase,
                elapsed,
                bytes: Some(bytes),
            } => write!(
                f,
                "{}: done in {:.1}s ({bytes} bytes)",
                phase.name(),
                elapsed.as_secs_f64()
            ),
            Self::Finished {
                phase,
                elapsed,
                bytes: None,
            } => write!(f, "{}: done in {:.1}s", phase.name(), elapsed.as_secs_f64()),
        }
    }
}

/// The key escrow a conversion requires (SDS-AREQ15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEscrow<'a> {
    /// A file outside the database's directory holding the key itself (32
    /// raw bytes or 64 hexadecimal characters), compared with the key. Read
    /// only, so a read-only secret mount (agenix's `/run/agenix/…`) serves.
    File(&'a Path),
    /// A declared escrow: the age-encrypted key `ah server export-key`
    /// wrote, committed and published in its repository (the infra
    /// repository's agenix secret), which this host need not be able to
    /// decrypt ([`check_declared_escrow`]).
    Declared(&'a Path),
}

impl KeyEscrow<'_> {
    /// The escrow's path.
    #[must_use]
    pub fn path(&self) -> &Path {
        match self {
            Self::File(path) | Self::Declared(path) => path,
        }
    }
}

/// What [`convert_database`] converts, and how.
pub struct ConversionRequest<'a> {
    /// The plaintext database to convert in place.
    pub database: &'a Path,
    /// Where to write the verified plaintext backup. Must not exist.
    pub backup: &'a Path,
    /// The key escrow, outside the database's directory ([`KeyEscrow`]).
    pub key_escrow: KeyEscrow<'a>,
    /// The key the database is encrypted under.
    pub key: &'a SymmetricKey,
    /// Receives every progress report, in order.
    pub progress: &'a (dyn Fn(&ConversionProgress) + Send + Sync),
    /// How often a running phase reports its file's size
    /// ([`PROGRESS_INTERVAL`] in production).
    pub progress_interval: Duration,
}

/// What a completed conversion did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversionReport {
    /// Tables whose rows were counted in the source, the backup and the copy.
    pub tables: usize,
    /// Rows across those tables.
    pub rows: u64,
    /// The backup's size.
    pub backup_bytes: u64,
    /// The encrypted database's size.
    pub encrypted_bytes: u64,
    /// The plaintext backups of the database removed once the encrypted copy
    /// replaced it: the SDS3 migration's `*.pre-sds3.bak` and its sidecars
    /// that were there. The conversion's own backup is not among them.
    pub removed_plaintext_backups: Vec<PathBuf>,
}

/// Why [`convert_database`] refused or failed. Before the rename the database
/// is unchanged in every case; [`ConversionError::PlaintextBackupLeft`] is the
/// one error after it.
#[derive(Debug, thiserror::Error)]
pub enum ConversionError {
    /// There is no file to convert.
    #[error("no database at {}", .0.display())]
    Missing(PathBuf),
    /// The file is not a plaintext SQLite database: it is already encrypted,
    /// empty, or not a database.
    #[error("{} is not a plaintext SQLite database (already encrypted, empty, or not a database); nothing was converted", .0.display())]
    NotPlaintext(PathBuf),
    /// The escrow cannot be read or is not a key.
    #[error("the key escrow {} cannot be used: {reason}", path.display())]
    EscrowUnusable {
        /// The escrow named.
        path: PathBuf,
        /// Why. Never contains key material.
        reason: String,
    },
    /// The escrow lies inside the database's directory, where a loss of the
    /// directory takes it too (SDS-AREQ15).
    #[error(
        "the key escrow {} is inside {}, the database's directory; an escrow is held outside \
         it (SDS-AREQ15)",
        escrow.display(),
        directory.display()
    )]
    EscrowInsideDatabaseDirectory {
        /// The escrow, resolved.
        escrow: PathBuf,
        /// The database's directory, resolved.
        directory: PathBuf,
    },
    /// The escrow holds another key than the one the database would be
    /// encrypted under.
    #[error(
        "the key escrow {} holds a different key from the daemon key; escrow the daemon key \
         itself before converting (SDS-AREQ15)",
        .0.display()
    )]
    EscrowKeyMismatch(PathBuf),
    /// A declared escrow is not an age file.
    #[error("the declared key escrow {} is not an age file (its first line is not `age-encryption.org/v1`)", .0.display())]
    EscrowNotAge(PathBuf),
    /// A declared escrow's fingerprint names another key.
    #[error(
        "the declared key escrow {} is of another key (its fingerprint file does not name the \
         daemon key); export this host's key with `ah server export-key` (SDS-AREQ15)",
        .0.display()
    )]
    EscrowFingerprintMismatch(PathBuf),
    /// A declared escrow is not committed and published in its repository.
    #[error(
        "the declared key escrow {} is not committed and published: {reason}; commit it and its \
         fingerprint to the infra repository and push them first (SDS-AREQ15)",
        path.display()
    )]
    EscrowNotPublished {
        /// The escrow named.
        path: PathBuf,
        /// What git reported.
        reason: String,
    },
    /// The backup path exists; a backup is always written to a new path.
    #[error("{} exists; the backup is written to a new path", .0.display())]
    BackupExists(PathBuf),
    /// The backup path lies inside a directory sandboxed agents read: the
    /// database's own directory, or an Agent Harbor state, configuration or
    /// credentials directory, where a sandbox reads every file the hide list
    /// does not name (issue #71). The backup is a plaintext copy of the
    /// database.
    #[error(
        "{} is inside {}, which sandboxed agents can read; write the plaintext backup outside \
         the database's directory and every Agent Harbor state, configuration and credentials \
         directory",
        backup.display(),
        directory.display()
    )]
    BackupInSandboxReadableDirectory {
        /// The backup path, as given.
        backup: PathBuf,
        /// The directory it lies in, resolved.
        directory: PathBuf,
    },
    /// The SDS3 migration's copy of the chat history beside the database is
    /// not verified ([`crate::history::MigrationRecord`]), so its
    /// pre-migration backup, which the conversion removes, may hold the only
    /// copy of a record (issue #71).
    #[error(
        "the SDS3 migration's copy of the chat history beside {} is not verified ({record}); \
         start the server so it checks the copy, and convert once the copy is verified; nothing \
         was converted",
        database.display()
    )]
    HistoryCopyUnverified {
        /// The database.
        database: PathBuf,
        /// What the migration recorded.
        record: String,
    },
    /// The backup path names one of the files the conversion removes once the
    /// database is converted (the SDS3 migration's `*.pre-sds3.bak` of the
    /// database, or a sidecar of it), so the verified backup would be removed
    /// with them.
    #[error(
        "{} names the SDS3 migration's plaintext backup of the database, which the conversion \
         removes; write the backup to another path",
        .0.display()
    )]
    BackupWouldBeRemoved(PathBuf),
    /// Another connection has the database open, or its readers cannot be
    /// seen (decision 3b).
    #[error(
        "{} is in use, so it was not converted (stop the daemon and every process using the \
         database, then run the conversion again): {reason}",
        path.display()
    )]
    InUse {
        /// The database.
        path: PathBuf,
        /// What SQLite reported, or why readers cannot be seen.
        reason: String,
    },
    /// The backup did not verify; it was removed, and the database is
    /// unchanged.
    #[error("the backup {} failed verification and was removed; the database is unchanged: {reason}", path.display())]
    BackupUnverified {
        /// The backup path.
        path: PathBuf,
        /// What did not match.
        reason: String,
    },
    /// The keyed copy did not verify; it was removed, and the database is
    /// unchanged.
    #[error("the encrypted copy of {} failed verification and was removed; the database is unchanged: {reason}", database.display())]
    ExportUnverified {
        /// The database.
        database: PathBuf,
        /// What did not match.
        reason: String,
    },
    /// The database WAS converted, but a plaintext backup of it beside it (the
    /// SDS3 migration's `*.pre-sds3.bak` or one of its sidecars) could not be
    /// removed, and must be deleted by hand.
    #[error(
        "{} is encrypted, but a plaintext backup of it could not be removed; delete it: {reason}",
        database.display()
    )]
    PlaintextBackupLeft {
        /// The converted database.
        database: PathBuf,
        /// Which file, and why.
        reason: String,
    },
    /// A step failed.
    #[error("{context}: {message}")]
    Failed {
        /// What was being done.
        context: String,
        /// The error.
        message: String,
    },
}

fn failed(context: &str, error: impl std::fmt::Display) -> ConversionError {
    ConversionError::Failed {
        context: context.to_string(),
        message: error.to_string(),
    }
}

/// `path` with `suffix` appended to its file name.
fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Whether `backup` names one of the files a completed conversion of
/// `database` removes: the SDS3 migration's `*.pre-sds3.bak` of it and its
/// sidecars ([`crate::history::migration::backup_files_for`]). The
/// directories are compared resolved (so `.`, `..` and symbolic links name the
/// same one) and the file names without regard to ASCII case (so a
/// case-insensitive file system's other spelling of the same file counts).
fn names_a_removed_backup(database: &Path, backup: &Path) -> bool {
    let Some(name) = backup.file_name() else {
        return false;
    };
    let directory_of = |path: &Path| {
        let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty());
        let parent = parent.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        std::fs::canonicalize(&parent).unwrap_or(parent)
    };
    directory_of(backup) == directory_of(database)
        && crate::history::migration::backup_files_for(database)
            .iter()
            .filter_map(|file| file.file_name())
            .any(|removed| removed.eq_ignore_ascii_case(name))
}

/// The directory a backup at `backup` would lie in, when sandboxed agents read
/// it: the database's own directory, or an Agent Harbor state, configuration
/// or credentials directory of this platform, resolved through `env`
/// ([`ah_domain_types::agent_harbor_state::agent_harbor_state_roots`]), where
/// a sandbox reads every file the hide list does not name (issue #71).
///
/// The backup does not exist yet, so its directory is compared, resolved (so
/// `.`, `..` and symbolic links name the same one), with each directory,
/// resolved when it exists.
fn sandbox_readable_directory_holding(
    database: &Path,
    backup: &Path,
    env: ah_domain_types::agent_harbor_state::EnvLookup<'_>,
) -> Option<PathBuf> {
    use ah_domain_types::agent_harbor_state::{StatePlatform, agent_harbor_state_roots};
    let resolved = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let parent = backup.parent().filter(|parent| !parent.as_os_str().is_empty());
    let directory = resolved(&parent.map_or_else(|| PathBuf::from("."), Path::to_path_buf));
    let roots = agent_harbor_state_roots(StatePlatform::current(), env);
    resolved(database)
        .parent()
        .map(Path::to_path_buf)
        .into_iter()
        .chain(roots.state_roots)
        .chain(roots.config_dirs)
        .chain(roots.credential_dirs)
        .map(|root| resolved(&root))
        .find(|root| directory.starts_with(root))
}

/// What keeps the conversion of `database` from removing its SDS3
/// pre-migration backup, if anything: a copy the migration recorded as
/// unverified, one an older build recorded without checking it, or a backup
/// there with no copy recorded at all (issue #71).
fn unverified_history_copy(database: &Path) -> Option<String> {
    use crate::history::MigrationRecord;
    match crate::history::migration_record_beside(database) {
        MigrationRecord::Verified => None,
        MigrationRecord::None => crate::history::migration::backup_files_for(database)
            .iter()
            .any(|file| std::fs::symlink_metadata(file).is_ok())
            .then(|| "no copy is recorded, and its pre-migration backup is there".to_string()),
        record @ (MigrationRecord::Unverified(_) | MigrationRecord::Unchecked) => {
            Some(record.to_string())
        }
    }
}

/// The first line of an age file (<https://age-encryption.org/v1>).
pub const AGE_HEADER: &str = "age-encryption.org/v1";

/// The prefix of a key escrow fingerprint ([`escrow_fingerprint`]).
pub const ESCROW_FINGERPRINT_PREFIX: &str = "ah-daemon-key-v1:";

/// The label the fingerprint hashes before the key, so a fingerprint is never
/// the SHA-256 of the key alone.
const ESCROW_FINGERPRINT_LABEL: &[u8] = b"AH/daemon-db/escrow-fingerprint/v1";

/// The suffix of a declared escrow's fingerprint file.
pub const ESCROW_FINGERPRINT_SUFFIX: &str = ".fingerprint";

/// The fingerprint that names `key` in a declared escrow
/// (`ah-daemon-key-v1:` and the hexadecimal SHA-256 of
/// [`ESCROW_FINGERPRINT_LABEL`] followed by the key). It reveals nothing of a
/// key of 256 random bits.
#[must_use]
pub fn escrow_fingerprint(key: &SymmetricKey) -> String {
    use sha2::Digest as _;
    let mut hasher = sha2::Sha256::new();
    hasher.update(ESCROW_FINGERPRINT_LABEL);
    hasher.update(key.as_bytes());
    format!(
        "{ESCROW_FINGERPRINT_PREFIX}{}",
        hex::encode(hasher.finalize())
    )
}

/// The escrow at `escrow`, resolved through symbolic links, after checking
/// that it lies outside the resolved directory of `database` (SDS-AREQ15).
///
/// Both paths are resolved first, so an escrow named outside that links into
/// the directory is refused, and one named inside that links out (a key file
/// installed from a read-only secret mount) is the copy outside.
fn escrow_outside_database_directory(
    database: &Path,
    escrow: &Path,
) -> Result<PathBuf, ConversionError> {
    let database = std::fs::canonicalize(database)
        .map_err(|_| ConversionError::Missing(database.to_path_buf()))?;
    let directory = database.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    let resolved =
        std::fs::canonicalize(escrow).map_err(|error| ConversionError::EscrowUnusable {
            path: escrow.to_path_buf(),
            reason: error.to_string(),
        })?;
    if resolved.starts_with(&directory) {
        return Err(ConversionError::EscrowInsideDatabaseDirectory {
            escrow: resolved,
            directory,
        });
    }
    Ok(resolved)
}

/// The key the escrow for `database` holds, after checking that the escrow
/// lies outside the database's directory (SDS-AREQ15). The escrow is only
/// read: never created, changed or re-permissioned, so a read-only secret
/// mount serves.
///
/// # Errors
///
/// [`ConversionError::Missing`] when the database does not exist,
/// [`ConversionError::EscrowUnusable`] when the escrow cannot be read or is
/// not a key, [`ConversionError::EscrowInsideDatabaseDirectory`] when it lies
/// inside the database's directory.
pub fn read_key_escrow(database: &Path, escrow: &Path) -> Result<SymmetricKey, ConversionError> {
    let resolved = escrow_outside_database_directory(database, escrow)?;
    crate::chat_history_keys::read_master_key_file(&resolved).map_err(|error| {
        ConversionError::EscrowUnusable {
            path: escrow.to_path_buf(),
            reason: error.to_string(),
        }
    })
}

/// Run `git` in `directory` with `args`; its standard output, or why it
/// failed.
fn git_in(directory: &Path, args: &[&str]) -> Result<String, String> {
    use ah_process_output::ReliableOutput as _;
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args(args)
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ))
    }
}

/// Check a declared escrow for `database` under `key` (SDS-AREQ15,
/// workstations): the age file `escrow` that `ah server export-key` wrote,
/// which this host need not be able to decrypt.
///
/// It is accepted when it lies outside the database's directory (resolved),
/// its first line is [`AGE_HEADER`], its fingerprint file
/// (`<escrow>.fingerprint`) holds [`escrow_fingerprint`] of `key`, and both
/// files are tracked and unmodified in their git checkout, in a commit that a
/// remote-tracking branch contains: committed and published, as an agenix
/// secret in the infra repository is once pushed. The fingerprint is the
/// export's claim about the ciphertext; the one export writes both, and the
/// commit is where they are reviewed.
///
/// # Errors
///
/// [`ConversionError::EscrowInsideDatabaseDirectory`],
/// [`ConversionError::EscrowUnusable`], [`ConversionError::EscrowNotAge`],
/// [`ConversionError::EscrowFingerprintMismatch`] or
/// [`ConversionError::EscrowNotPublished`].
pub fn check_declared_escrow(
    database: &Path,
    escrow: &Path,
    key: &SymmetricKey,
) -> Result<(), ConversionError> {
    let resolved = escrow_outside_database_directory(database, escrow)?;
    let unusable = |reason: String| ConversionError::EscrowUnusable {
        path: escrow.to_path_buf(),
        reason,
    };
    let mut header = [0u8; AGE_HEADER.len()];
    {
        use std::io::Read as _;
        std::fs::File::open(&resolved)
            .and_then(|mut file| file.read_exact(&mut header))
            .map_err(|_| ConversionError::EscrowNotAge(escrow.to_path_buf()))?;
    }
    if header != AGE_HEADER.as_bytes() {
        return Err(ConversionError::EscrowNotAge(escrow.to_path_buf()));
    }
    let fingerprint_file = sidecar(&resolved, ESCROW_FINGERPRINT_SUFFIX);
    let declared = std::fs::read_to_string(&fingerprint_file).map_err(|error| {
        unusable(format!(
            "cannot read its fingerprint {}: {error}",
            fingerprint_file.display()
        ))
    })?;
    if declared.trim() != escrow_fingerprint(key) {
        return Err(ConversionError::EscrowFingerprintMismatch(
            escrow.to_path_buf(),
        ));
    }

    let not_published = |reason: String| ConversionError::EscrowNotPublished {
        path: escrow.to_path_buf(),
        reason,
    };
    let directory = resolved.parent().map_or_else(|| PathBuf::from("/"), Path::to_path_buf);
    let names: Vec<String> = [&resolved, &fingerprint_file]
        .iter()
        .map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
        .collect();
    for name in &names {
        git_in(&directory, &["ls-files", "--error-unmatch", "--", name])
            .map_err(|_| not_published(format!("{name} is not tracked by git")))?;
    }
    let mut status_args = vec!["status", "--porcelain", "--"];
    status_args.extend(names.iter().map(String::as_str));
    let status = git_in(&directory, &status_args).map_err(not_published)?;
    if !status.trim().is_empty() {
        return Err(not_published(format!(
            "it has uncommitted changes ({})",
            status.trim()
        )));
    }
    let mut log_args = vec!["log", "-1", "--format=%H", "--"];
    log_args.extend(names.iter().map(String::as_str));
    let commit = git_in(&directory, &log_args).map_err(not_published)?;
    let commit = commit.trim();
    if commit.is_empty() {
        return Err(not_published("no commit holds it".to_string()));
    }
    let branches =
        git_in(&directory, &["branch", "-r", "--contains", commit]).map_err(not_published)?;
    if branches.trim().is_empty() {
        return Err(not_published(format!(
            "commit {commit} is on no remote-tracking branch (push it)"
        )));
    }
    Ok(())
}

/// Check the escrow of a conversion of `database` under `key`
/// ([`check_key_escrow`] or [`check_declared_escrow`]).
///
/// # Errors
///
/// As those.
pub fn check_escrow(
    database: &Path,
    escrow: KeyEscrow<'_>,
    key: &SymmetricKey,
) -> Result<(), ConversionError> {
    match escrow {
        KeyEscrow::File(path) => check_key_escrow(database, path, key),
        KeyEscrow::Declared(path) => check_declared_escrow(database, path, key),
    }
}

/// Check that `escrow` is a key escrow for `database` holding `key`
/// ([`read_key_escrow`], then a constant-time comparison).
///
/// # Errors
///
/// As [`read_key_escrow`], and [`ConversionError::EscrowKeyMismatch`] when
/// the escrow holds another key.
pub fn check_key_escrow(
    database: &Path,
    escrow: &Path,
    key: &SymmetricKey,
) -> Result<(), ConversionError> {
    let escrowed = read_key_escrow(database, escrow)?;
    let difference = escrowed
        .as_bytes()
        .iter()
        .zip(key.as_bytes().iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if difference == 0 {
        Ok(())
    } else {
        Err(ConversionError::EscrowKeyMismatch(escrow.to_path_buf()))
    }
}

/// The size of the file at `path`, 0 when it is not there yet.
fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

/// Report `progress`, and log it: the step logs its progress whether or not
/// the caller prints it.
fn report(request: &ConversionRequest<'_>, progress: &ConversionProgress) {
    tracing::info!(database = %request.database.display(), "database conversion: {progress}");
    (request.progress)(progress);
}

/// Run `work`, reporting the size of `writing` every
/// `request.progress_interval` until it ends.
async fn while_writing<F: std::future::Future>(
    request: &ConversionRequest<'_>,
    phase: ConversionPhase,
    writing: &Path,
    work: F,
) -> F::Output {
    let mut work = std::pin::pin!(work);
    let mut ticks = tokio::time::interval(request.progress_interval);
    // The first tick of an interval is immediate; the first report is due
    // one interval in.
    ticks.tick().await;
    loop {
        tokio::select! {
            output = &mut work => return output,
            _ = ticks.tick() => report(request, &ConversionProgress::Writing {
                phase,
                path: writing.to_path_buf(),
                bytes: file_size(writing),
            }),
        }
    }
}

/// Every ordinary table of `schema` with its row count, by name. SQLite's own
/// tables (`sqlite_…`) and virtual tables are left out: a virtual table's
/// rows live in its shadow tables, which are ordinary tables and are counted.
async fn table_row_counts(
    conn: &mut sqlx::SqliteConnection,
    schema: &str,
) -> sqlx::Result<Vec<(String, u64)>> {
    let names: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT name FROM {schema}.sqlite_master WHERE type = 'table' \
         AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\' \
         AND sql NOT LIKE 'CREATE VIRTUAL TABLE%' ORDER BY name"
    ))
    .fetch_all(&mut *conn)
    .await?;
    let mut counts = Vec::with_capacity(names.len());
    for name in names {
        let quoted = name.replace('"', "\"\"");
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {schema}.\"{quoted}\""))
            .fetch_one(&mut *conn)
            .await?;
        counts.push((name, u64::try_from(count).unwrap_or(0)));
    }
    Ok(counts)
}

/// How `found` differs from `expected`, or `None` when they are equal.
fn count_difference(expected: &[(String, u64)], found: &[(String, u64)]) -> Option<String> {
    if expected == found {
        return None;
    }
    let expected_names: Vec<&str> = expected.iter().map(|(name, _)| name.as_str()).collect();
    let found_names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
    if expected_names != found_names {
        return Some(format!(
            "the tables differ: {} in the source, {} in the copy",
            expected_names.len(),
            found_names.len()
        ));
    }
    expected
        .iter()
        .zip(found)
        .find(|(a, b)| a.1 != b.1)
        .map(|((name, want), (_, got))| format!("table {name} has {got} rows, the source {want}"))
}

/// Whether the SQLite file at `path` is in WAL mode: its header's file format
/// write and read versions (bytes 18 and 19) are 2
/// (<https://www.sqlite.org/fileformat2.html#the_database_header>).
fn sqlite_file_is_in_wal_mode(path: &Path) -> std::io::Result<bool> {
    let mut header = [0u8; 20];
    if crate::connection::read_sqlite_file_prefix(path, &mut header)? < header.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("{} is shorter than a SQLite header", path.display()),
        ));
    }
    Ok(header[18] == 2 && header[19] == 2)
}

/// Write the backup with `VACUUM INTO` on the locked connection, sync it, and
/// verify it on a connection of its own.
async fn write_verified_backup(
    request: &ConversionRequest<'_>,
    conn: &mut sqlx::SqliteConnection,
    source_counts: &[(String, u64)],
) -> Result<u64, ConversionError> {
    let backup = request.backup;
    let backup_text = backup
        .to_str()
        .ok_or_else(|| {
            failed(
                "name the backup",
                format!("{} is not UTF-8", backup.display()),
            )
        })?
        .to_string();

    report(
        request,
        &ConversionProgress::Started {
            phase: ConversionPhase::Backup,
        },
    );
    let started = Instant::now();
    // The backup is a plaintext copy of the database: its file is created
    // empty and readable by its owner only, and `VACUUM INTO` writes into it
    // (it accepts an empty file; issue #71).
    if let Err(error) = crate::connection::create_owner_only(backup) {
        return Err(failed("create the backup", error));
    }
    let written = while_writing(request, ConversionPhase::Backup, backup, async {
        sqlx::query("VACUUM INTO ?").bind(&backup_text).execute(&mut *conn).await
    })
    .await;
    if let Err(error) = written {
        let _ = std::fs::remove_file(backup);
        return Err(failed("write the backup", error));
    }
    let synced = std::fs::File::open(backup).and_then(|file| file.sync_all());
    if let Err(error) = synced {
        let _ = std::fs::remove_file(backup);
        return Err(failed("sync the backup", error));
    }
    if let Some(parent) = backup.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        // Persist the new directory entry too; not every platform can open
        // a directory for syncing, so a failure here is not fatal.
        let _ = std::fs::File::open(parent).and_then(|dir| dir.sync_all());
    }
    let backup_bytes = file_size(backup);
    report(
        request,
        &ConversionProgress::Finished {
            phase: ConversionPhase::Backup,
            elapsed: started.elapsed(),
            bytes: Some(backup_bytes),
        },
    );

    report(
        request,
        &ConversionProgress::Started {
            phase: ConversionPhase::VerifyBackup,
        },
    );
    let started = Instant::now();
    let verified = async {
        let mut check = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(backup)
            .read_only(true)
            .create_if_missing(false)
            .disable_statement_logging()
            .connect()
            .await
            .map_err(|error| error.to_string())?;
        let answers: Vec<String> = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_all(&mut check)
            .await
            .map_err(|error| error.to_string())?;
        if answers != ["ok"] {
            let _ = check.close().await;
            return Err(format!("integrity_check answered {}", answers.join("; ")));
        }
        let counts =
            table_row_counts(&mut check, "main").await.map_err(|error| error.to_string())?;
        let _ = check.close().await;
        match count_difference(source_counts, &counts) {
            None => Ok::<(), String>(()),
            Some(difference) => Err(difference),
        }
    }
    .await;
    if let Err(reason) = verified {
        let _ = std::fs::remove_file(backup);
        return Err(ConversionError::BackupUnverified {
            path: backup.to_path_buf(),
            reason,
        });
    }
    report(
        request,
        &ConversionProgress::Finished {
            phase: ConversionPhase::VerifyBackup,
            elapsed: started.elapsed(),
            bytes: None,
        },
    );
    Ok(backup_bytes)
}

/// Export the locked database into the keyed copy at `encrypted` and check
/// its row counts; the copy is detached afterwards.
async fn export_verified_copy(
    request: &ConversionRequest<'_>,
    conn: &mut sqlx::SqliteConnection,
    encrypted: &Path,
    source_counts: &[(String, u64)],
) -> Result<u64, ConversionError> {
    report(
        request,
        &ConversionProgress::Started {
            phase: ConversionPhase::Export,
        },
    );
    let started = Instant::now();
    // The raw-key blob literal SQLCipher expects (`"x'<64 hex>'"`), wiped on
    // drop. Spliced, not bound: ATTACH ... KEY takes no parameters.
    let key_literal = Zeroizing::new(format!("\"x'{}'\"", hex::encode(request.key.as_bytes())));
    let attach = Zeroizing::new(format!(
        "ATTACH DATABASE '{}' AS encrypted KEY {}",
        encrypted.display().to_string().replace('\'', "''"),
        key_literal.as_str()
    ));
    (&mut *conn)
        .execute(attach.as_str())
        .await
        .map_err(|error| failed("attach the keyed copy", error))?;
    drop(attach);
    let exported = while_writing(request, ConversionPhase::Export, encrypted, async {
        (&mut *conn).execute("SELECT sqlcipher_export('encrypted')").await
    })
    .await;
    if let Err(error) = exported {
        let _ = (&mut *conn).execute("DETACH DATABASE encrypted").await;
        return Err(failed("sqlcipher_export", error));
    }
    let encrypted_bytes = file_size(encrypted);
    report(
        request,
        &ConversionProgress::Finished {
            phase: ConversionPhase::Export,
            elapsed: started.elapsed(),
            bytes: Some(encrypted_bytes),
        },
    );

    report(
        request,
        &ConversionProgress::Started {
            phase: ConversionPhase::VerifyExport,
        },
    );
    let started = Instant::now();
    let counts = table_row_counts(conn, "encrypted").await;
    (&mut *conn)
        .execute("DETACH DATABASE encrypted")
        .await
        .map_err(|error| failed("detach the keyed copy", error))?;
    let counts = counts.map_err(|error| failed("count the keyed copy's rows", error))?;
    if let Some(reason) = count_difference(source_counts, &counts) {
        return Err(ConversionError::ExportUnverified {
            database: request.database.to_path_buf(),
            reason,
        });
    }
    report(
        request,
        &ConversionProgress::Finished {
            phase: ConversionPhase::VerifyExport,
            elapsed: started.elapsed(),
            bytes: None,
        },
    );
    Ok(encrypted_bytes)
}

/// Convert the plaintext SQLite database `request.database` to a SQLCipher
/// database keyed with `request.key`, in place, as the gated step
/// (SDS-AREQ14, SDS-AREQ15; module documentation).
///
/// **Exclusivity (decision 3b).** The converting connection sets
/// `PRAGMA locking_mode = EXCLUSIVE`
/// (<https://www.sqlite.org/pragma.html#pragma_locking_mode>) before its
/// first read and takes the write lock, waiting at most [`EXCLUSIVITY_WAIT`].
/// A connection to a WAL database holds a shared lock on the file for as long
/// as it is open, idle or not (<https://www.sqlite.org/walformat.html>,
/// "Locks"), so the lock is granted only when no other connection exists. A
/// file not in WAL mode is refused, because an idle reader of it holds no
/// lock and cannot be seen; every `Database::open` puts the file in WAL mode.
/// Once granted, the lock stays until the connection closes, so the backup,
/// the export and the rename all see one state of the file.
///
/// **Replacement.** The database leaves WAL mode first
/// (`journal_mode = DELETE`, which checkpoints the WAL into the file), so the
/// backup and the export see every committed page. A process that opened the
/// old file during the conversion and waits on the lock would keep reading
/// and writing the replaced inode after the rename, so, still holding the
/// lock, that inode is overwritten with a short marker that is not a SQLite
/// header: such a waiter fails with "file is not a database" instead of
/// writing where nothing reads, and no plaintext page stays in that inode
/// (the file system may keep freed blocks). On Windows the connection closes
/// before the rename, which the platform refuses while another process has
/// the file open.
///
/// # Errors
///
/// [`ConversionError`]; before the rename the database is byte-identical in
/// every case, and a backup that did not verify is removed. After the rename
/// the one error is [`ConversionError::PlaintextBackupLeft`]: the database is
/// converted, and a plaintext backup of it named in the error is still there.
pub async fn convert_database(
    request: &ConversionRequest<'_>,
) -> Result<ConversionReport, ConversionError> {
    let path = request.database;
    if !path.is_file() {
        return Err(ConversionError::Missing(path.to_path_buf()));
    }
    let plaintext = crate::connection::sqlite_file_is_plaintext(path)
        .map_err(|error| failed("read the database header", error))?;
    if !plaintext {
        return Err(ConversionError::NotPlaintext(path.to_path_buf()));
    }
    // SDS-AREQ15 first: nothing is locked or written without an escrow.
    check_escrow(path, request.key_escrow, request.key)?;
    if std::fs::symlink_metadata(request.backup).is_ok() {
        return Err(ConversionError::BackupExists(request.backup.to_path_buf()));
    }
    if names_a_removed_backup(path, request.backup) {
        return Err(ConversionError::BackupWouldBeRemoved(
            request.backup.to_path_buf(),
        ));
    }
    if let Some(directory) =
        sandbox_readable_directory_holding(path, request.backup, &|key| std::env::var_os(key))
    {
        return Err(ConversionError::BackupInSandboxReadableDirectory {
            backup: request.backup.to_path_buf(),
            directory,
        });
    }
    if let Some(record) = unverified_history_copy(path) {
        return Err(ConversionError::HistoryCopyUnverified {
            database: path.to_path_buf(),
            record,
        });
    }
    if !sqlite_file_is_in_wal_mode(path)
        .map_err(|error| failed("read the database header", error))?
    {
        return Err(ConversionError::InUse {
            path: path.to_path_buf(),
            reason: "the database is not in WAL mode, so its readers cannot be detected; open it \
                     once with ah (which sets WAL mode) and run the conversion again"
                .to_string(),
        });
    }

    report(
        request,
        &ConversionProgress::Started {
            phase: ConversionPhase::Lock,
        },
    );
    let started = Instant::now();
    let source_url = crate::connection::sqlite_url_from_path(path)
        .map_err(|error| failed("name the database", error))?;
    let mut conn = sqlx::sqlite::SqliteConnectOptions::from_str(&source_url)
        .map_err(|error| failed("name the database", error))?
        // The URL creates missing files (`mode=rwc`), which the attached
        // keyed copy needs: ATTACH inherits the main database's open flags.
        // Set before the first read, so the connection never uses the shared
        // WAL index and its first lock is the exclusive one.
        .locking_mode(sqlx::sqlite::SqliteLockingMode::Exclusive)
        .busy_timeout(EXCLUSIVITY_WAIT)
        .disable_statement_logging()
        .connect()
        .await
        .map_err(|error| failed("open the plaintext database", error))?;
    if let Err(error) = conn.execute("BEGIN EXCLUSIVE").await {
        // SQLITE_BUSY (5) or SQLITE_LOCKED (6), extended codes included.
        let in_use = matches!(
            &error,
            sqlx::Error::Database(db)
                if db.code().and_then(|code| code.parse::<i32>().ok())
                    .is_some_and(|code| matches!(code & 0xff, 5 | 6))
        );
        let _ = conn.close().await;
        return Err(if in_use {
            ConversionError::InUse {
                path: path.to_path_buf(),
                reason: error.to_string(),
            }
        } else {
            failed("lock the plaintext database", error)
        });
    }
    // The lock stays after the commit (exclusive locking mode).
    let locked = async {
        conn.execute("COMMIT").await?;
        conn.execute("PRAGMA journal_mode = DELETE").await?;
        table_row_counts(&mut conn, "main").await
    }
    .await;
    let source_counts = match locked {
        Ok(counts) => counts,
        Err(error) => {
            let _ = conn.close().await;
            return Err(failed("prepare the locked database", error));
        }
    };
    let rows = source_counts.iter().map(|(_, rows)| rows).sum();
    report(
        request,
        &ConversionProgress::Finished {
            phase: ConversionPhase::Lock,
            elapsed: started.elapsed(),
            bytes: None,
        },
    );

    let backup_bytes = match write_verified_backup(request, &mut conn, &source_counts).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let _ = conn.close().await;
            return Err(error);
        }
    };

    let encrypted = sidecar(path, ENCRYPTED_COPY_SUFFIX);
    // A stale copy from an interrupted run would make ATTACH fail.
    let _ = std::fs::remove_file(&encrypted);
    let encrypted_bytes =
        match export_verified_copy(request, &mut conn, &encrypted, &source_counts).await {
            Ok(bytes) => bytes,
            Err(error) => {
                let _ = std::fs::remove_file(&encrypted);
                let _ = conn.close().await;
                return Err(error);
            }
        };

    report(
        request,
        &ConversionProgress::Started {
            phase: ConversionPhase::Replace,
        },
    );
    let started = Instant::now();
    replace_with_encrypted_copy(path, &encrypted, conn).await?;
    report(
        request,
        &ConversionProgress::Finished {
            phase: ConversionPhase::Replace,
            elapsed: started.elapsed(),
            bytes: Some(file_size(path)),
        },
    );
    // The SDS3 migration's backup of this file is a plaintext copy of the
    // database as it was before the migration, and nothing else removes it:
    // beside the encrypted file it would undo the conversion. The encrypted
    // copy has verified and replaced the plaintext file, and this conversion
    // has written and verified its own backup at `request.backup`, which the
    // operator keeps until the converted database has served.
    let removed_plaintext_backups = crate::history::migration::remove_pre_migration_backup(path)
        .map_err(|error| ConversionError::PlaintextBackupLeft {
            database: path.to_path_buf(),
            reason: error.to_string(),
        })?;
    Ok(ConversionReport {
        tables: source_counts.len(),
        rows,
        backup_bytes,
        encrypted_bytes,
        removed_plaintext_backups,
    })
}

/// Rename the keyed copy over the database, drop the plaintext journal
/// sidecars, and (off Windows) overwrite the replaced inode while the lock is
/// still held ([`convert_database`], "Replacement").
async fn replace_with_encrypted_copy(
    path: &Path,
    encrypted: &Path,
    conn: sqlx::SqliteConnection,
) -> Result<(), ConversionError> {
    // Windows refuses to replace a file that is open, so there the converting
    // connection closes first; the exclusive lock was the check, and an open
    // by another process now makes the rename fail rather than lose writes.
    #[cfg(windows)]
    conn.close()
        .await
        .map_err(|error| failed("close the plaintext database", error))?;

    // The old inode, kept open so it can be neutralized after the rename.
    #[cfg(not(windows))]
    let old_file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| failed("open the plaintext file", error))?;

    if let Err(error) = std::fs::rename(encrypted, path) {
        let _ = std::fs::remove_file(encrypted);
        return Err(failed(
            "replace the database with the encrypted copy",
            error,
        ));
    }
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(sidecar(path, suffix));
    }

    #[cfg(not(windows))]
    {
        use std::io::Write as _;
        let mut old_file = old_file;
        old_file
            .set_len(0)
            .and_then(|()| old_file.write_all(REPLACED_FILE_MARKER))
            .and_then(|()| old_file.sync_all())
            .map_err(|error| failed("overwrite the replaced plaintext file", error))?;
        drop(old_file);
        conn.close()
            .await
            .map_err(|error| failed("close the plaintext database", error))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_difference_names_the_first_table_that_differs() {
        let source = vec![("a".to_string(), 1), ("b".to_string(), 2)];
        assert_eq!(count_difference(&source, &source), None);
        let fewer = vec![("a".to_string(), 1), ("b".to_string(), 1)];
        assert_eq!(
            count_difference(&source, &fewer).as_deref(),
            Some("table b has 1 rows, the source 2")
        );
        let missing = vec![("a".to_string(), 1)];
        assert!(
            count_difference(&source, &missing).is_some_and(|text| text.contains("tables differ"))
        );
    }

    #[test]
    fn progress_lines_name_the_phase() {
        let line = ConversionProgress::Finished {
            phase: ConversionPhase::Backup,
            elapsed: Duration::from_millis(1500),
            bytes: Some(4096),
        }
        .to_string();
        assert_eq!(line, "backup: done in 1.5s (4096 bytes)");
    }
}
