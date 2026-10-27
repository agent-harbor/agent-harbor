// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `build.rs` of every crate that embeds migrations
//! (`specs/Database-Promotion-Gates.md` § Rules, rule 4; DBISO-AREQ11).
//!
//! For each migration root the script
//!
//! 1. prints `cargo:rerun-if-changed=<root>`. Cargo rescans a directory named
//!    there for any change — an added, edited or deleted file, the directory's
//!    own modification time included
//!    (<https://doc.rust-lang.org/cargo/reference/build-scripts.html#rerun-if-changed>)
//!    — and rebuilding the crate re-expands `sqlx::migrate!`, which then
//!    embeds the new set;
//! 2. lists the root ([`MigrationSetListing::scan`]) and writes an
//!    [`EmbeddedMigrationSet`] constant for it into
//!    `$OUT_DIR/`[`GENERATED_FILE_NAME`], which the crate `include!`s.
//!
//! A consumer's `build.rs` is therefore one call:
//!
//! ```no_run
//! use ah_db_migrations::build_script::{EmbeddedRoot, run};
//!
//! fn main() {
//!     run(&[EmbeddedRoot { const_name: "SQLITE_EMBEDDED_SET", root: "migrations" }]);
//! }
//! ```
//!
//! and the crate includes the constants next to its `sqlx::migrate!` call:
//!
//! ```ignore
//! include!(concat!(env!("OUT_DIR"), "/embedded_migration_sets.rs"));
//! ```
//!
//! Once a build script prints any `rerun-if-changed`, Cargo stops rerunning it
//! for other changes to the package; it still reruns it when the script
//! itself changes, since that rebuilds the script.

use crate::embedded_set::{EmbeddedMigrationSet, MigrationSetListing, ScanError};
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Name of the file written into `OUT_DIR`.
pub const GENERATED_FILE_NAME: &str = "embedded_migration_sets.rs";

/// One migration root of the crate and the constant it is compiled into.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedRoot<'a> {
    /// The constant's name, an upper-case Rust identifier
    /// (`SQLITE_EMBEDDED_SET`).
    pub const_name: &'a str,
    /// The root, relative to the crate's manifest directory, as passed to
    /// `sqlx::migrate!` without the leading `./` (`migrations/postgres`).
    pub root: &'a str,
}

/// Why the build script failed.
#[derive(Debug, thiserror::Error)]
pub enum BuildScriptError {
    /// A variable Cargo sets for build scripts is missing.
    #[error("{0} is not set; run this build script through Cargo")]
    MissingCargoVariable(&'static str),
    /// A constant name is not an upper-case identifier, or repeats.
    #[error("invalid embedded-set constant name {name:?}: {reason}")]
    InvalidConstName { name: String, reason: &'static str },
    /// A root could not be listed.
    #[error(transparent)]
    Scan(#[from] ScanError),
    /// Writing the generated file or Cargo's directives failed.
    #[error("cannot write {}: {source}", path.display())]
    Write { path: PathBuf, source: io::Error },
}

/// The whole build script: [`emit`] with Cargo's environment and stdout.
/// On failure it prints the error (Cargo shows a failed script's stderr) and
/// exits with status 1, failing the build.
pub fn run(roots: &[EmbeddedRoot<'_>]) {
    let result = (|| {
        let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
            .ok_or(BuildScriptError::MissingCargoVariable("CARGO_MANIFEST_DIR"))?;
        let out_dir =
            std::env::var_os("OUT_DIR").ok_or(BuildScriptError::MissingCargoVariable("OUT_DIR"))?;
        emit(
            Path::new(&manifest_dir),
            Path::new(&out_dir),
            roots,
            &mut io::stdout().lock(),
        )
    })();
    if let Err(error) = result {
        let _ = writeln!(io::stderr().lock(), "error: {error}");
        std::process::exit(1);
    }
}

/// Print the `rerun-if-changed` directives for `roots` to `directives` and
/// write their constants to `out_dir/`[`GENERATED_FILE_NAME`]. Returns the
/// listings, so callers (and tests) can inspect what was compiled in.
pub fn emit(
    manifest_dir: &Path,
    out_dir: &Path,
    roots: &[EmbeddedRoot<'_>],
    directives: &mut dyn Write,
) -> Result<Vec<MigrationSetListing>, BuildScriptError> {
    validate_const_names(roots)?;
    let mut listings = Vec::with_capacity(roots.len());
    for root in roots {
        // Before scanning, so a root that fails to list is still watched and
        // the build reruns once it is fixed.
        writeln!(directives, "cargo:rerun-if-changed={}", root.root).map_err(|source| {
            BuildScriptError::Write {
                path: PathBuf::from("<cargo directives>"),
                source,
            }
        })?;
        listings.push(MigrationSetListing::scan(manifest_dir, root.root)?);
    }
    let path = out_dir.join(GENERATED_FILE_NAME);
    let source = render(roots, &listings);
    std::fs::write(&path, source).map_err(|source| BuildScriptError::Write { path, source })?;
    Ok(listings)
}

fn validate_const_names(roots: &[EmbeddedRoot<'_>]) -> Result<(), BuildScriptError> {
    for (index, root) in roots.iter().enumerate() {
        let invalid = |reason| BuildScriptError::InvalidConstName {
            name: root.const_name.to_owned(),
            reason,
        };
        let mut bytes = root.const_name.bytes();
        let starts_upper = bytes.next().is_some_and(|byte| byte.is_ascii_uppercase());
        if !starts_upper
            || !bytes.all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
        {
            return Err(invalid(
                "expected an upper-case identifier such as SQLITE_EMBEDDED_SET",
            ));
        }
        if roots[..index].iter().any(|earlier| earlier.const_name == root.const_name) {
            return Err(invalid("it is used for two roots"));
        }
    }
    Ok(())
}

/// The generated Rust source: one [`EmbeddedMigrationSet`] constant per root.
/// `roots` and `listings` correspond by index.
fn render(roots: &[EmbeddedRoot<'_>], listings: &[MigrationSetListing]) -> String {
    let mut source = String::from(
        "// @generated by ah_db_migrations::build_script from the migration files on disk.\n\
         // Do not edit; see crates/ah-db-migrations/src/embedded_set.rs.\n",
    );
    for (root, listing) in roots.iter().zip(listings) {
        let head = match listing.head_version() {
            Some(version) => format!("::core::option::Option::Some({version}i64)"),
            None => "::core::option::Option::None".to_owned(),
        };
        // `{:?}` of a `str` is a valid Rust string literal.
        let _ = write!(
            source,
            "\n/// The migration set of `{root_path}` this build embedded \
             (specs/Database-Promotion-Gates.md § Rules, rule 4).\n\
             pub const {name}: ::ah_db_migrations::EmbeddedMigrationSet = \
             ::ah_db_migrations::EmbeddedMigrationSet {{\n    \
             root: {root_literal:?},\n    \
             head_version: {head},\n    \
             file_count: {count}usize,\n    \
             digest_hex: {digest:?},\n}};\n",
            root_path = root.root,
            name = root.const_name,
            root_literal = listing.root(),
            count = listing.file_count(),
            digest = listing.digest_hex(),
        );
    }
    source
}

/// Keep [`EmbeddedMigrationSet`]'s field list and [`render`] in step: this
/// fails to compile when a field is added without being rendered.
#[allow(dead_code)]
fn rendered_fields_are_exhaustive(set: EmbeddedMigrationSet) {
    let EmbeddedMigrationSet {
        root: _,
        head_version: _,
        file_count: _,
        digest_hex: _,
    } = set;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn crate_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("migrations");
        fs::create_dir_all(root.join("postgres")).expect("create roots");
        fs::write(root.join("1_a.up.sql"), "CREATE TABLE a (id TEXT);").expect("write");
        fs::write(root.join("1_a.down.sql"), "DROP TABLE a;").expect("write");
        dir
    }

    const ROOTS: &[EmbeddedRoot<'static>] = &[
        EmbeddedRoot {
            const_name: "SQLITE_EMBEDDED_SET",
            root: "migrations",
        },
        EmbeddedRoot {
            const_name: "POSTGRES_EMBEDDED_SET",
            root: "migrations/postgres",
        },
    ];

    #[test]
    fn emit_watches_every_root_and_writes_one_constant_each() {
        let dir = crate_dir();
        let out = tempfile::tempdir().expect("out dir");
        let mut directives = Vec::new();
        let listings = emit(dir.path(), out.path(), ROOTS, &mut directives).expect("emit");
        assert_eq!(
            String::from_utf8(directives).expect("utf-8"),
            "cargo:rerun-if-changed=migrations\ncargo:rerun-if-changed=migrations/postgres\n"
        );
        let generated = fs::read_to_string(out.path().join(GENERATED_FILE_NAME)).expect("read");
        assert!(
            generated.contains("pub const SQLITE_EMBEDDED_SET"),
            "{generated}"
        );
        assert!(generated.contains("head_version: ::core::option::Option::Some(1i64)"));
        assert!(generated.contains("file_count: 2usize"));
        assert!(generated.contains(&format!("digest_hex: {:?}", listings[0].digest_hex())));
        assert!(generated.contains("pub const POSTGRES_EMBEDDED_SET"));
        assert!(generated.contains("head_version: ::core::option::Option::None"));
    }

    #[test]
    fn emit_refuses_bad_constant_names() {
        let dir = crate_dir();
        let out = tempfile::tempdir().expect("out dir");
        for name in ["", "lower", "1X", "A-B"] {
            let roots = [EmbeddedRoot {
                const_name: name,
                root: "migrations",
            }];
            let error = emit(dir.path(), out.path(), &roots, &mut io::sink()).expect_err(name);
            assert!(
                matches!(error, BuildScriptError::InvalidConstName { .. }),
                "{error}"
            );
        }
        let repeated = [ROOTS[0], ROOTS[0]];
        let error = emit(dir.path(), out.path(), &repeated, &mut io::sink()).expect_err("dup");
        assert!(
            matches!(error, BuildScriptError::InvalidConstName { .. }),
            "{error}"
        );
    }

    #[test]
    fn emit_watches_a_root_it_cannot_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let out = tempfile::tempdir().expect("out dir");
        let mut directives = Vec::new();
        let error =
            emit(dir.path(), out.path(), &ROOTS[..1], &mut directives).expect_err("missing");
        assert!(matches!(error, BuildScriptError::Scan(_)), "{error}");
        assert_eq!(directives, b"cargo:rerun-if-changed=migrations\n");
    }
}
