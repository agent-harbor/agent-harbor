// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The digest of a migration root, which every build compiles in
//! (`specs/Database-Promotion-Gates.md` § Rules, rule 4; DBISO-AREQ11).
//!
//! # Why a build compiles in a digest
//!
//! `sqlx::migrate!` (sqlx-macros-core 0.8.0) `include_str!`s the migration
//! files that exist *when the macro expands*. Cargo then rebuilds the crate
//! when one of those files is edited or deleted, but not when a file is
//! **added**: the macro would have to declare the directory with
//! `proc_macro::tracked_path`, which SQLx only does under the unstable
//! `sqlx_macros_unstable` cfg. An incremental build after adding a migration
//! therefore kept embedding the old set. The fix is a `build.rs` in every
//! crate that embeds migrations ([`crate::build_script`]): it declares each
//! root with `cargo:rerun-if-changed=<root>` (Cargo rescans a directory for
//! any change, additions included, and rebuilding the crate re-expands
//! `migrate!`) and compiles in the root's [`EmbeddedMigrationSet`], so the
//! binary can report what it embedded and a test can compare that with the
//! tree.
//!
//! # The definition
//!
//! A root's **listing** is one entry per file `sqlx::migrate!` embeds from it
//! (the rules of sqlx-core 0.8.0's `resolve_blocking`, mirrored by
//! [`MigrationSetListing::scan`]): every regular file (symbolic links
//! followed) directly in the root — not in a subdirectory — whose name has the
//! form `<VERSION>_<DESCRIPTION>` with the part after the first `_` ending in
//! `.sql`. Each entry is the file's **path**, relative to the crate's manifest
//! directory with `/` separators (for example
//! `migrations/postgres/20260921000001_genesis.up.sql`), and its **normalized
//! checksum** ([`crate::checksum`]: the SHA-384 of the normalized SQL, the
//! value the runner records in its tracking table).
//!
//! The **set digest** is the SHA-384 of the UTF-8 text made of one line per
//! entry, in ascending byte order of the path:
//!
//! ```text
//! <normalized checksum, 96 lowercase hex digits><two spaces><path>\n
//! ```
//!
//! which is the `sha384sum` line format of the pin manifests
//! (`crates/ah-local-db/tests/fixtures/migration_checksums.sha384`), with
//! paths relative to the crate instead of the repository, so the digest does
//! not depend on where the crate's source sits (a submodule, a Nix store
//! path). An empty root has the digest of the empty text. Because the
//! checksums are normalized, a comment-only edit leaves the digest unchanged,
//! exactly as it leaves the tracking-table rows unchanged. The **head
//! version** is the highest version in the listing.

use crate::normalize::{CHECKSUM_LEN, checksum};
use sha2::{Digest, Sha384};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Length in bytes of a set digest (SHA-384).
pub const SET_DIGEST_LEN: usize = 48;

/// Number of hex digits of a digest shown in human-readable output.
pub const SHORT_DIGEST_LEN: usize = 12;

/// The migration set one build embedded from one root, as its `build.rs`
/// computed it ([`crate::build_script`]). Consumers expose one constant per
/// root; `ah health` reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EmbeddedMigrationSet {
    /// The root, relative to the crate's manifest directory (`migrations`,
    /// `migrations/postgres`).
    pub root: &'static str,
    /// Highest version in the set; `None` for an empty root.
    pub head_version: Option<i64>,
    /// Number of files in the set (up and down files count separately).
    pub file_count: usize,
    /// The set digest, 96 lowercase hex digits.
    pub digest_hex: &'static str,
}

impl EmbeddedMigrationSet {
    /// The first [`SHORT_DIGEST_LEN`] hex digits of the digest, for
    /// human-readable output.
    pub fn short_digest(&self) -> &'static str {
        // The digest is ASCII hex, so any byte index is a char boundary.
        &self.digest_hex[..self.digest_hex.len().min(SHORT_DIGEST_LEN)]
    }

    /// Whether `listing` is the set this constant describes: same root, head
    /// version, file count and digest.
    pub fn matches(&self, listing: &MigrationSetListing) -> bool {
        self.root == listing.root()
            && self.head_version == listing.head_version()
            && self.file_count == listing.file_count()
            && self.digest_hex == listing.digest_hex()
    }
}

/// One file of a [`MigrationSetListing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationSetEntry {
    /// Path relative to the crate's manifest directory, `/`-separated.
    pub path: String,
    /// The version prefix of the file name.
    pub version: i64,
    /// The normalized checksum ([`crate::checksum`]) of the file's SQL.
    pub checksum: [u8; CHECKSUM_LEN],
}

/// The listing of one migration root, from which the set digest and head
/// version are computed (see the [module documentation](self)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationSetListing {
    root: String,
    /// Sorted by `path` in ascending byte order.
    entries: Vec<MigrationSetEntry>,
}

/// Why a migration root could not be listed. A scan error other than
/// [`ScanError::InvalidRoot`] and [`ScanError::NonUtf8FileName`] (which this
/// crate refuses on its own account) also makes `sqlx::migrate!` fail to
/// expand, so a build that fails here would have failed anyway.
#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// The root is not a relative, `/`-separated path of plain components.
    #[error("migration root {root:?} is invalid: {reason}")]
    InvalidRoot { root: String, reason: &'static str },
    /// The root directory could not be read.
    #[error("cannot read migration root {}: {source}", path.display())]
    ReadDirectory { path: PathBuf, source: io::Error },
    /// A directory entry or its metadata could not be read.
    #[error("cannot inspect {}: {source}", path.display())]
    Inspect { path: PathBuf, source: io::Error },
    /// A file name is not UTF-8. SQLx would embed it under a lossy name;
    /// the digest's paths must be exact, so it is refused instead.
    #[error("migration file name {} is not UTF-8", path.display())]
    NonUtf8FileName { path: PathBuf },
    /// A `*_*.sql` file whose prefix is not an integer version.
    #[error(
        "migration file {} has no integer version prefix (expected `<VERSION>_<DESCRIPTION>.sql`)",
        path.display()
    )]
    InvalidVersion { path: PathBuf },
    /// An embedded path is not `<root>/<VERSION>_<DESCRIPTION>.sql`
    /// ([`MigrationSetListing::from_embedded_files`]).
    #[error("embedded migration {path:?} is not a migration file directly in {root:?}")]
    NotAMigrationOfRoot { path: String, root: String },
    /// A migration file could not be read as UTF-8 text.
    #[error("cannot read migration file {}: {source}", path.display())]
    ReadFile { path: PathBuf, source: io::Error },
}

/// Reject anything but a relative path of plain `/`-separated components, so
/// the paths in the digest are the same on every platform and checkout.
fn validate_root(root: &str) -> Result<(), ScanError> {
    let invalid = |reason| ScanError::InvalidRoot {
        root: root.to_owned(),
        reason,
    };
    if root.is_empty() {
        return Err(invalid("it is empty"));
    }
    if root.contains('\\') {
        return Err(invalid("it must use `/` separators"));
    }
    if root.split('/').any(str::is_empty) {
        return Err(invalid(
            "it has an empty component (leading, trailing or doubled `/`)",
        ));
    }
    let all_plain = Path::new(root)
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    if !all_plain {
        return Err(invalid(
            "it must be relative to the crate and contain no `.` or `..` components",
        ));
    }
    Ok(())
}

/// The version of a file `sqlx::migrate!` embeds, `Ok(None)` for a file it
/// ignores. The same split as sqlx-core 0.8.0's `resolve_blocking`: at the
/// first `_`, and the rest must end in `.sql`.
fn migration_version(file_name: &str, path: &Path) -> Result<Option<i64>, ScanError> {
    let Some((version, rest)) = file_name.split_once('_') else {
        return Ok(None);
    };
    if !rest.ends_with(".sql") {
        return Ok(None);
    }
    version.parse::<i64>().map(Some).map_err(|_| ScanError::InvalidVersion {
        path: path.to_owned(),
    })
}

impl MigrationSetListing {
    /// A listing of `root` from its entries, in any order.
    pub fn new(root: impl Into<String>, mut entries: Vec<MigrationSetEntry>) -> Self {
        // `String`'s `Ord` is byte order, the order the definition fixes.
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        Self {
            root: root.into(),
            entries,
        }
    }

    /// List the migration files of `root` (relative to `manifest_dir`) as
    /// `sqlx::migrate!` resolves them (see the [module documentation](self)).
    pub fn scan(manifest_dir: &Path, root: &str) -> Result<Self, ScanError> {
        validate_root(root)?;
        let directory = manifest_dir.join(root);
        let read_dir = fs::read_dir(&directory).map_err(|source| ScanError::ReadDirectory {
            path: directory.clone(),
            source,
        })?;
        let mut entries = Vec::new();
        for entry in read_dir {
            let entry = entry.map_err(|source| ScanError::Inspect {
                path: directory.clone(),
                source,
            })?;
            let path = entry.path();
            // `fs::metadata` follows symbolic links, as SQLx does: a link to a
            // file is embedded, a dangling link fails the build.
            let metadata = fs::metadata(&path).map_err(|source| ScanError::Inspect {
                path: path.clone(),
                source,
            })?;
            if !metadata.is_file() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                // Only a name SQLx would embed matters; anything else is
                // ignored by both, whatever its encoding.
                let lossy = file_name.to_string_lossy();
                if lossy.contains('_') && lossy.ends_with(".sql") {
                    return Err(ScanError::NonUtf8FileName { path });
                }
                continue;
            };
            let Some(version) = migration_version(file_name, &path)? else {
                continue;
            };
            let sql = fs::read_to_string(&path).map_err(|source| ScanError::ReadFile {
                path: path.clone(),
                source,
            })?;
            entries.push(MigrationSetEntry {
                path: format!("{root}/{file_name}"),
                version,
                checksum: checksum(&sql),
            });
        }
        Ok(Self::new(root, entries))
    }

    /// The listing of migrations a crate embeds one by one (with
    /// `include_str!`) instead of with `sqlx::migrate!`: `(path, sql)` pairs,
    /// each path `<root>/<file name>` as in the tree. Tests compare it with
    /// [`Self::scan`] to prove the crate embeds every file of its root.
    /// Refuses a path outside `root` or a file name `sqlx::migrate!` would not
    /// resolve, since such a file could never be in the tree's listing.
    pub fn from_embedded_files(root: &str, files: &[(&str, &str)]) -> Result<Self, ScanError> {
        validate_root(root)?;
        let entries = files
            .iter()
            .map(|(path, sql)| {
                let invalid = || ScanError::NotAMigrationOfRoot {
                    path: (*path).to_owned(),
                    root: root.to_owned(),
                };
                let file_name = path
                    .strip_prefix(root)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .filter(|name| !name.contains('/'))
                    .ok_or_else(invalid)?;
                let version = migration_version(file_name, Path::new(path))?.ok_or_else(invalid)?;
                Ok(MigrationSetEntry {
                    path: (*path).to_owned(),
                    version,
                    checksum: checksum(sql),
                })
            })
            .collect::<Result<Vec<_>, ScanError>>()?;
        Ok(Self::new(root, entries))
    }

    /// The listing of what a compiled `Migrator` actually embedded, for
    /// tests that compare it with the build script's [`EmbeddedMigrationSet`]
    /// and with the tree.
    ///
    /// SQLx keeps each file's version, description and type but not its
    /// name, so the path is rebuilt as `<root>/<version>_<description with
    /// spaces as underscores><type suffix>` — the inverse of how SQLx derives
    /// the description. A file whose name contains a space (none does)
    /// would come back with an underscore and not match the tree.
    #[cfg(feature = "runner")]
    pub fn from_migrator(root: &str, migrator: &sqlx::migrate::Migrator) -> Self {
        let entries = migrator
            .iter()
            .map(|migration| MigrationSetEntry {
                path: format!(
                    "{root}/{}_{}{}",
                    migration.version,
                    migration.description.replace(' ', "_"),
                    migration.migration_type.suffix()
                ),
                version: migration.version,
                checksum: checksum(&migration.sql),
            })
            .collect();
        Self::new(root, entries)
    }

    /// The root, relative to the crate's manifest directory.
    pub fn root(&self) -> &str {
        &self.root
    }

    /// The entries, in ascending byte order of their paths.
    pub fn entries(&self) -> &[MigrationSetEntry] {
        &self.entries
    }

    /// Highest version in the listing; `None` when it is empty.
    pub fn head_version(&self) -> Option<i64> {
        self.entries.iter().map(|entry| entry.version).max()
    }

    /// Number of files in the listing.
    pub fn file_count(&self) -> usize {
        self.entries.len()
    }

    /// The text the set digest is the SHA-384 of: one
    /// `<checksum hex>  <path>\n` line per entry, in path order.
    pub fn digest_input(&self) -> String {
        self.entries
            .iter()
            .map(|entry| format!("{}  {}\n", hex::encode(entry.checksum), entry.path))
            .collect()
    }

    /// The set digest (see the [module documentation](self)).
    pub fn digest(&self) -> [u8; SET_DIGEST_LEN] {
        Sha384::digest(self.digest_input().as_bytes()).into()
    }

    /// [`Self::digest`] as 96 lowercase hex digits.
    pub fn digest_hex(&self) -> String {
        hex::encode(self.digest())
    }
}

/// Check that a build embedded exactly the files on disk: `set` (the build
/// script's constant) and `migrator` (what `sqlx::migrate!` compiled in) must
/// both equal the listing of `set.root` under `manifest_dir` now. Returns the
/// tree's listing; the error names the first disagreement. The embedding
/// test of every consumer (`tests/embedded_set.rs`) is this call with
/// `env!("CARGO_MANIFEST_DIR")`.
#[cfg(feature = "runner")]
pub fn verify_embedded_set(
    manifest_dir: &Path,
    set: &EmbeddedMigrationSet,
    migrator: &sqlx::migrate::Migrator,
) -> Result<MigrationSetListing, String> {
    let tree =
        MigrationSetListing::scan(manifest_dir, set.root).map_err(|error| error.to_string())?;
    let describe = |listing: &MigrationSetListing| {
        format!(
            "head {:?}, {} files, digest {}",
            listing.head_version(),
            listing.file_count(),
            listing.digest_hex()
        )
    };
    if !set.matches(&tree) {
        return Err(format!(
            "the set compiled in for {} ({set:?}) is not the set on disk ({})",
            set.root,
            describe(&tree)
        ));
    }
    let compiled = MigrationSetListing::from_migrator(set.root, migrator);
    if compiled != tree {
        let tree_paths: std::collections::BTreeSet<_> =
            tree.entries().iter().map(|entry| &entry.path).collect();
        let compiled_paths: std::collections::BTreeSet<_> =
            compiled.entries().iter().map(|entry| &entry.path).collect();
        let changed: Vec<_> = compiled
            .entries()
            .iter()
            .filter(|entry| {
                tree.entries()
                    .iter()
                    .any(|other| other.path == entry.path && other.checksum != entry.checksum)
            })
            .map(|entry| &entry.path)
            .collect();
        return Err(format!(
            "sqlx::migrate! embedded a different set than the files in {} \
             (embedded {}, on disk {}); missing from the build: {:?}; \
             not on disk: {:?}; different SQL: {changed:?}",
            set.root,
            describe(&compiled),
            describe(&tree),
            tree_paths.difference(&compiled_paths).collect::<Vec<_>>(),
            compiled_paths.difference(&tree_paths).collect::<Vec<_>>(),
        ));
    }
    Ok(tree)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(dir: &Path, name: &str, contents: &str) {
        fs::write(dir.join(name), contents).expect("write migration fixture");
    }

    /// A crate directory with a `migrations` root holding two files.
    fn fixture() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("migrations");
        fs::create_dir_all(root.join("postgres")).expect("create roots");
        write(&root, "2_second.up.sql", "CREATE TABLE b (id TEXT);");
        write(&root, "1_first.sql", "CREATE TABLE a (id TEXT);");
        dir
    }

    #[test]
    fn digest_is_sha384_of_sorted_checksum_path_lines() {
        let dir = fixture();
        let listing = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        let expected_text = format!(
            "{}  migrations/1_first.sql\n{}  migrations/2_second.up.sql\n",
            crate::checksum_hex("CREATE TABLE a (id TEXT);"),
            crate::checksum_hex("CREATE TABLE b (id TEXT);"),
        );
        assert_eq!(listing.digest_input(), expected_text);
        assert_eq!(
            listing.digest_hex(),
            hex::encode(Sha384::digest(expected_text.as_bytes()))
        );
        assert_eq!(listing.head_version(), Some(2));
        assert_eq!(listing.file_count(), 2);
    }

    #[test]
    fn empty_root_has_the_digest_of_the_empty_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir(dir.path().join("migrations")).expect("create root");
        let listing = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        assert_eq!(listing.head_version(), None);
        assert_eq!(listing.digest_hex(), hex::encode(Sha384::digest(b"")));
    }

    #[test]
    fn scan_ignores_what_sqlx_ignores_and_not_more() {
        let dir = fixture();
        let root = dir.path().join("migrations");
        let before = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        // Not embedded by sqlx: no `_`, not `.sql`, a subdirectory's files,
        // a directory named like a migration.
        write(&root, "README.md", "notes");
        write(&root, "3.sql", "SELECT 1;");
        write(&root, "4_notes.txt", "SELECT 1;");
        write(&root.join("postgres"), "5_pg.sql", "SELECT 1;");
        fs::create_dir(root.join("6_dir.sql")).expect("create directory");
        let after = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        assert_eq!(before, after);
    }

    #[test]
    fn additions_deletions_and_meat_edits_change_the_digest_comment_edits_do_not() {
        let dir = fixture();
        let root = dir.path().join("migrations");
        let digest =
            || MigrationSetListing::scan(dir.path(), "migrations").expect("scan").digest_hex();
        let original = digest();

        write(&root, "3_third.up.sql", "CREATE TABLE c (id TEXT);");
        let added = digest();
        assert_ne!(added, original, "an added file changes the digest");

        write(
            &root,
            "3_third.up.sql",
            "-- why\nCREATE TABLE c (id TEXT);\n",
        );
        assert_eq!(digest(), added, "a comment-only edit keeps the digest");

        write(&root, "3_third.up.sql", "CREATE TABLE c (id INTEGER);");
        let edited = digest();
        assert_ne!(edited, added, "an edit of the SQL changes the digest");

        fs::rename(root.join("3_third.up.sql"), root.join("4_third.up.sql")).expect("rename");
        assert_ne!(digest(), edited, "a renumbered file changes the digest");

        fs::remove_file(root.join("4_third.up.sql")).expect("delete");
        assert_eq!(
            digest(),
            original,
            "deleting the addition restores the digest"
        );
    }

    #[test]
    fn scan_refuses_a_non_integer_version_like_sqlx() {
        let dir = fixture();
        write(&dir.path().join("migrations"), "v1_bad.sql", "SELECT 1;");
        let error = MigrationSetListing::scan(dir.path(), "migrations").expect_err("refused");
        assert!(matches!(error, ScanError::InvalidVersion { .. }), "{error}");
    }

    #[test]
    fn scan_refuses_non_utf8_sql() {
        let dir = fixture();
        fs::write(dir.path().join("migrations/7_bytes.sql"), [0xff, 0xfe]).expect("write");
        let error = MigrationSetListing::scan(dir.path(), "migrations").expect_err("refused");
        assert!(matches!(error, ScanError::ReadFile { .. }), "{error}");
    }

    #[test]
    fn scan_refuses_a_missing_root() {
        let dir = tempfile::tempdir().expect("tempdir");
        let error = MigrationSetListing::scan(dir.path(), "migrations").expect_err("refused");
        assert!(matches!(error, ScanError::ReadDirectory { .. }), "{error}");
    }

    #[test]
    fn roots_must_be_plain_relative_paths() {
        for root in [
            "",
            "/abs",
            "../up",
            "./migrations",
            "a//b",
            "a/",
            "a\\b",
            "a/../b",
        ] {
            let error = validate_root(root).expect_err(root);
            assert!(
                matches!(error, ScanError::InvalidRoot { .. }),
                "{root}: {error}"
            );
        }
        validate_root("migrations").expect("plain root");
        validate_root("migrations/postgres").expect("nested root");
    }

    #[test]
    fn listing_order_is_independent_of_entry_order() {
        let entry = |path: &str, version| MigrationSetEntry {
            path: path.to_owned(),
            version,
            checksum: [0; CHECKSUM_LEN],
        };
        let a = MigrationSetListing::new("m", vec![entry("m/1_a.sql", 1), entry("m/2_b.sql", 2)]);
        let b = MigrationSetListing::new("m", vec![entry("m/2_b.sql", 2), entry("m/1_a.sql", 1)]);
        assert_eq!(a.digest(), b.digest());
    }

    #[test]
    fn embedded_set_matches_only_its_own_listing() {
        let dir = fixture();
        let listing = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        let digest: &'static str = Box::leak(listing.digest_hex().into_boxed_str());
        let set = EmbeddedMigrationSet {
            root: "migrations",
            head_version: Some(2),
            file_count: 2,
            digest_hex: digest,
        };
        assert!(set.matches(&listing));
        assert_eq!(set.short_digest(), &digest[..SHORT_DIGEST_LEN]);
        let stale = EmbeddedMigrationSet {
            head_version: Some(1),
            ..set
        };
        assert!(!stale.matches(&listing));
    }

    #[test]
    fn from_embedded_files_equals_the_scan_of_the_same_files() {
        let dir = fixture();
        let tree = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        let files = [
            ("migrations/2_second.up.sql", "CREATE TABLE b (id TEXT);"),
            ("migrations/1_first.sql", "CREATE TABLE a (id TEXT);"),
        ];
        let embedded =
            MigrationSetListing::from_embedded_files("migrations", &files).expect("list");
        assert_eq!(embedded, tree);
        // A file missing from the embedded list changes the digest.
        let partial =
            MigrationSetListing::from_embedded_files("migrations", &files[..1]).expect("list");
        assert_ne!(partial.digest(), tree.digest());
        for bad in [
            "other/1_a.sql",
            "migrations/sub/1_a.sql",
            "migrations/notes.txt",
            "migrationsX/1_a.sql",
        ] {
            MigrationSetListing::from_embedded_files("migrations", &[(bad, "")]).expect_err(bad);
        }
    }

    #[cfg(feature = "runner")]
    #[test]
    fn from_migrator_rebuilds_the_tree_listing() {
        let dir = fixture();
        let root = dir.path().join("migrations");
        write(&root, "2_second.down.sql", "DROP TABLE b;");
        let migrator = resolve_at_run_time(&root);
        let tree = MigrationSetListing::scan(dir.path(), "migrations").expect("scan");
        assert_eq!(
            MigrationSetListing::from_migrator("migrations", &migrator),
            tree
        );
    }

    /// A `Migrator` resolved from `dir` at run time, the way
    /// `sqlx::migrate!` resolves it at compile time.
    #[cfg(feature = "runner")]
    fn resolve_at_run_time(dir: &Path) -> sqlx::migrate::Migrator {
        let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
        runtime
            .block_on(sqlx::migrate::Migrator::new(dir.to_owned()))
            .expect("resolve migrations")
    }
}
