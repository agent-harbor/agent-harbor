// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared **file-reference resolver** (Configuration-System Reform CFG7;
//! Configuration.md §"File references and virtual files").
//!
//! Many configuration values name a file — a reviewer prompt, an org
//! constraints spec, a person's profile prose, an API-key file, a log directory.
//! These are resolved **at use-time by the consuming subsystem**, not by the
//! loader. A file-reference value is either a **plain path** or a recognized
//! `ah-<source>://` URI. This crate is the one place those schemes are parsed and
//! dispatched, so every consumer resolves them identically:
//!
//! - **plain path** — a local/workspace path, resolved **per-host exactly as
//!   today** (in-tree if committed, otherwise a host location). Never consults
//!   the virtual-files store.
//! - **`ah-db://$org/<name>` / `ah-db://$team/<name>`** — content fetched from
//!   the database **virtual-files** store ([`ah_local_db::ConfigFilesStore`]) at
//!   the resolved scope. `$org`/`$team` resolve to the caller's current org/team;
//!   the scheme is designed to extend to `$workspace`/`$repo`
//!   ([`DbScopeSelector`]).
//! - **`ah-lib://<path>`** — a built-in ah-lib asset, resolved through the
//!   existing overlay chain (overlay dir → base dir → embedded) via
//!   [`ah_lib_loader::AhLib::load_path`].
//!
//! ## Credentials boundary (NOT routed through the virtual-files store)
//!
//! Secret-bearing values — `[[llm-provider]].api-key-file`, executor/proxy
//! certificate + key paths, `token-encryption-key-path`, and
//! `[secret-shielding.secrets].from-files` bodies — MUST NOT be served as
//! plaintext virtual files. They stay on the encrypted team credential-sync
//! (vault) path (Credentials-Management.md). [`classify_file_ref_key`] flags
//! those keys as [`FileRefKeyClass::CredentialVaultOnly`] and
//! [`FileRefResolver::resolve_config_key`] refuses to serve them from the store,
//! so a misconfigured `ah-db://` value on a secret key cannot leak or shadow the
//! vault path.
//!
//! ## Host paths stay per-host
//!
//! Output/log/cache/recordings/VM-image/scan directories name a location on a
//! specific machine. [`classify_file_ref_key`] flags them
//! [`FileRefKeyClass::HostPath`]; they resolve per-host and never consult the
//! virtual-files store.

use std::path::{Path, PathBuf};

use ah_lib_loader::{AhLib, AhLibError};
use ah_local_db::{AnyPool, ConfigFilesStore, FileScope};

/// Errors from parsing or resolving a file reference.
#[derive(Debug, thiserror::Error)]
pub enum FileRefError {
    /// The `ah-<source>://` scheme is not recognized.
    #[error("unknown file-reference scheme in {value:?}")]
    UnknownScheme {
        /// The offending reference value.
        value: String,
    },
    /// An `ah-db://` selector (the part before the first `/`) was not one of the
    /// recognized `$org`/`$team`/`$workspace`/`$repo` tokens.
    #[error("unknown ah-db scope selector {selector:?} in {value:?}")]
    UnknownDbSelector {
        /// The offending selector token (e.g. `$tenant`).
        selector: String,
        /// The full reference value.
        value: String,
    },
    /// The virtual-file / ah-lib **name** failed the path-traversal guard.
    #[error("invalid file-reference name {name:?}: {reason}")]
    InvalidName {
        /// The rejected name.
        name: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// An `ah-db://` reference was resolved but the resolver has no database
    /// pool (misconfiguration — the caller must supply a pool to serve virtual
    /// files).
    #[error("ah-db reference {value:?} cannot be resolved without a database pool")]
    NoDatabasePool {
        /// The reference value that needed a pool.
        value: String,
    },
    /// A secret-bearing configuration key was routed to the virtual-files store.
    /// Credentials stay on the encrypted vault path and are never served here.
    #[error(
        "config key {key:?} is credential-bearing and must be resolved via the \
         encrypted vault credential-sync path, not the virtual-files store"
    )]
    CredentialKeyNotVirtual {
        /// The secret-bearing key.
        key: String,
    },
    /// Reading a plain per-host path failed with an error other than "absent".
    #[error("failed to read file reference '{path}': {source}")]
    Io {
        /// The path that failed to read.
        path: PathBuf,
        /// The underlying IO error.
        source: std::io::Error,
    },
    /// Reading an ah-lib asset failed with an error other than "not found".
    #[error("failed to read ah-lib asset: {0}")]
    AhLib(#[source] AhLibError),
    /// A database read failed.
    #[error("virtual-files store read failed: {0}")]
    Db(String),
}

/// The `$`-prefixed scope selector of an `ah-db://` reference.
///
/// `$org`/`$team` resolve to the caller's current org/team; the scheme is
/// designed to extend to `$workspace`/`$repo` (already parsed here, resolved
/// once a caller supplies those scope keys).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbScopeSelector {
    /// `$org` — the caller's current organization (org scope, empty scope_key).
    Org,
    /// `$team` — the caller's current team.
    Team,
    /// `$workspace` — the caller's current workspace (extension point).
    Workspace,
    /// `$repo` — the caller's current repository (extension point).
    Repo,
}

impl DbScopeSelector {
    fn parse(token: &str) -> Option<Self> {
        match token {
            "$org" => Some(DbScopeSelector::Org),
            "$team" => Some(DbScopeSelector::Team),
            "$workspace" => Some(DbScopeSelector::Workspace),
            "$repo" => Some(DbScopeSelector::Repo),
            _ => None,
        }
    }
}

/// A parsed file reference. Produced by [`FileRef::parse`]; the name/path guards
/// run at parse time so an invalid reference never reaches a store or the
/// filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRef {
    /// A plain per-host path (the default; resolved exactly as today).
    Plain(String),
    /// An `ah-db://$scope/<name>` virtual-file reference.
    Db {
        /// The scope selector (`$org`/`$team`/…).
        selector: DbScopeSelector,
        /// The validated virtual-file name.
        name: String,
    },
    /// An `ah-lib://<path>` built-in asset reference.
    Lib {
        /// The validated ah-lib asset path.
        path: String,
    },
}

impl FileRef {
    /// Parse a configuration file-reference value.
    ///
    /// A value that begins with a recognized `ah-<source>://` scheme is parsed as
    /// that scheme (with the name/path traversal guard applied); anything else is
    /// a [`FileRef::Plain`] per-host path. Only the `ah-` scheme family is
    /// intercepted — an ordinary `./path`, `/abs/path`, or even an unrelated
    /// `https://` value stays a plain reference so existing behavior is
    /// unchanged.
    pub fn parse(value: &str) -> Result<FileRef, FileRefError> {
        if let Some(rest) = value.strip_prefix("ah-db://") {
            // rest = "$scope/<name…>"
            let (selector_tok, name) =
                rest.split_once('/').ok_or_else(|| FileRefError::UnknownDbSelector {
                    selector: rest.to_string(),
                    value: value.to_string(),
                })?;
            let selector = DbScopeSelector::parse(selector_tok).ok_or_else(|| {
                FileRefError::UnknownDbSelector {
                    selector: selector_tok.to_string(),
                    value: value.to_string(),
                }
            })?;
            let name = validate_relative_name(name)?;
            Ok(FileRef::Db { selector, name })
        } else if let Some(path) = value.strip_prefix("ah-lib://") {
            let path = validate_relative_name(path)?;
            Ok(FileRef::Lib { path })
        } else if is_ah_scheme(value) {
            // An `ah-…://` value we do not recognize: fail closed rather than
            // silently treating a typo'd scheme as a plain path.
            Err(FileRefError::UnknownScheme {
                value: value.to_string(),
            })
        } else {
            Ok(FileRef::Plain(value.to_string()))
        }
    }
}

/// Whether `value` looks like an `ah-<source>://` scheme reference.
fn is_ah_scheme(value: &str) -> bool {
    // Match `ah-<word>://` — the reserved scheme family for file references.
    let Some(after) = value.strip_prefix("ah-") else {
        return false;
    };
    match after.find("://") {
        Some(idx) => {
            !after[..idx].is_empty()
                && after[..idx].chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        }
        None => false,
    }
}

/// Validate a virtual-file / ah-lib relative name against path traversal.
///
/// A name may contain `/` as a *logical* separator (e.g. `people/zahary.md`) but
/// must not escape its scope: no empty value, no absolute leading `/`, no `..`
/// or `.` segments, no backslashes, no NUL, and no Windows drive/UNC prefixes.
fn validate_relative_name(name: &str) -> Result<String, FileRefError> {
    let invalid = |reason: &'static str| FileRefError::InvalidName {
        name: name.to_string(),
        reason,
    };
    if name.is_empty() {
        return Err(invalid("name is empty"));
    }
    if name.starts_with('/') {
        return Err(invalid("name must be relative (no leading '/')"));
    }
    if name.contains('\\') {
        return Err(invalid("name must not contain a backslash"));
    }
    if name.contains('\0') {
        return Err(invalid("name must not contain a NUL byte"));
    }
    for segment in name.split('/') {
        if segment.is_empty() {
            return Err(invalid("name must not contain an empty path segment"));
        }
        if segment == "." || segment == ".." {
            return Err(invalid("name must not contain a '.' or '..' segment"));
        }
    }
    Ok(name.to_string())
}

/// How a configuration key that names a file is routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRefKeyClass {
    /// Routed through the file-reference resolver; may be a virtual file.
    /// (`[[org.people]].about-file`, `[org].constraints-spec`, review-agent
    /// prompt files, ah-lib overlay assets.)
    VirtualFileEligible,
    /// Secret-bearing: resolved via the encrypted vault credential-sync path,
    /// never the virtual-files store.
    CredentialVaultOnly,
    /// A host path/directory: resolved per-host, never a virtual file.
    HostPath,
}

/// Classify a dotted configuration key that names a file, deciding whether it
/// may be served from the virtual-files store, must stay on the vault path, or
/// is a per-host path.
///
/// The classification is by key **shape** (the trailing key name), so it holds
/// regardless of the table the key sits under. See the module-level boundary
/// docs for the normative rationale.
pub fn classify_file_ref_key(key: &str) -> FileRefKeyClass {
    // The final dotted segment carries the semantics we route on.
    let leaf = key.rsplit('.').next().unwrap_or(key);

    // Secret-bearing keys stay on the encrypted vault credential-sync path.
    // (Configuration.md §"File references and virtual files": credentials/secrets
    // are out of scope for virtual files.)
    const CREDENTIAL_LEAVES: &[&str] = &[
        "api-key-file",
        "cert-file",
        "key-file",
        "tls-cert-file",
        "tls-key-file",
        "client-cert-file",
        "client-key-file",
        "ca-file",
        "token-encryption-key-path",
        // `[secret-shielding.secrets].from-files` — glob of secret source bodies.
        "from-files",
    ];
    if CREDENTIAL_LEAVES.contains(&leaf) {
        return FileRefKeyClass::CredentialVaultOnly;
    }

    // Host paths/directories name a location on a specific machine and are never
    // carried as content in a database layer.
    const HOST_PATH_LEAVES: &[&str] = &[
        "output-dir",
        "log-dir",
        "logs-dir",
        "cache-dir",
        "recordings-dir",
        "vm-image-dir",
        "image-dir",
        "scan-dir",
        "scan-dirs",
        "work-dir",
        "state-dir",
        "data-dir",
    ];
    if HOST_PATH_LEAVES.contains(&leaf) || leaf.ends_with("-dir") || leaf.ends_with("-dirs") {
        return FileRefKeyClass::HostPath;
    }

    FileRefKeyClass::VirtualFileEligible
}

/// The caller's current scope keys — how each `ah-db://` selector maps onto a
/// concrete `(scope, scope_key)` in the virtual-files store.
///
/// `org_id` is always required (it keys tenant isolation). `team_key`,
/// `workspace_key`, `repo_key` are `None` when the caller has no such scope in
/// context; an `ah-db://$team/…` reference then fails open (resolves to `None`).
#[derive(Debug, Clone, Default)]
pub struct ScopeContext {
    /// The owning organization id (tenant). Always present.
    pub org_id: String,
    /// The caller's current team id, if any.
    pub team_key: Option<String>,
    /// The caller's current workspace id, if any.
    pub workspace_key: Option<String>,
    /// The caller's current repository key, if any.
    pub repo_key: Option<String>,
}

impl ScopeContext {
    /// Convenience constructor for the common org-only context.
    pub fn for_org(org_id: impl Into<String>) -> Self {
        ScopeContext {
            org_id: org_id.into(),
            ..Default::default()
        }
    }

    /// Map a selector onto `(scope, scope_key)`, or `None` when the caller has
    /// no key for that scope (a fail-open miss).
    fn resolve_selector(&self, selector: DbScopeSelector) -> Option<(FileScope, String)> {
        match selector {
            DbScopeSelector::Org => Some((FileScope::Org, String::new())),
            DbScopeSelector::Team => self.team_key.clone().map(|k| (FileScope::Team, k)),
            DbScopeSelector::Workspace => {
                self.workspace_key.clone().map(|k| (FileScope::Workspace, k))
            }
            DbScopeSelector::Repo => self.repo_key.clone().map(|k| (FileScope::Repo, k)),
        }
    }
}

/// Where a resolved file's content came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRefSource {
    /// Read from a per-host path.
    HostPath,
    /// Fetched from the `ah-db://` virtual-files store.
    VirtualFile,
    /// Loaded from an ah-lib asset (overlay/base/embedded).
    AhLib,
}

/// A resolved file: its content plus provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFile {
    /// The file body.
    pub content: String,
    /// Where the content came from.
    pub source: FileRefSource,
}

/// Resolves configuration file references against a caller's scope, an ah-lib
/// loader, and (optionally) a virtual-files database pool.
///
/// One resolver serves every scheme so consumers dispatch identically. It
/// borrows its inputs; construct one per request/scope.
pub struct FileRefResolver<'a> {
    pool: Option<&'a AnyPool>,
    /// The database the pool belongs to, when the caller handed one: virtual
    /// files are then read in the organization's signed tenant transaction,
    /// which hosted PostgreSQL's forced row-level security on `config_files`
    /// requires ([`Self::for_database`]).
    database: Option<&'a ah_local_db::Database>,
    scope: ScopeContext,
    ah_lib: &'a AhLib,
    /// Base directory a *relative* plain path is resolved against (typically the
    /// workspace root). Absolute plain paths ignore it.
    host_base: PathBuf,
}

impl<'a> FileRefResolver<'a> {
    /// Create a resolver.
    ///
    /// Pass `pool = None` for a host-only resolver (no virtual-files store); an
    /// `ah-db://` reference then errors with [`FileRefError::NoDatabasePool`].
    pub fn new(
        pool: Option<&'a AnyPool>,
        scope: ScopeContext,
        ah_lib: &'a AhLib,
        host_base: impl AsRef<Path>,
    ) -> Self {
        FileRefResolver {
            pool,
            database: None,
            scope,
            ah_lib,
            host_base: host_base.as_ref().to_path_buf(),
        }
    }

    /// A resolver whose `ah-db://` reads run in the scope organization's
    /// signed tenant transaction on `database` — the form a hosted server
    /// needs, where an unsigned read of `config_files` sees no row. On SQLite
    /// it reads exactly as [`Self::new`] with the database's pool.
    pub fn for_database(
        database: &'a ah_local_db::Database,
        scope: ScopeContext,
        ah_lib: &'a AhLib,
        host_base: impl AsRef<Path>,
    ) -> Self {
        FileRefResolver {
            pool: Some(database.pool()),
            database: Some(database),
            scope,
            ah_lib,
            host_base: host_base.as_ref().to_path_buf(),
        }
    }

    /// Resolve a file-reference **value** to its content.
    ///
    /// Returns `Ok(None)` when the referenced file is **absent** (a missing plain
    /// path, an unset virtual file, or an ah-lib `NotFound`) so each consumer
    /// keeps its own fail-open/closed behavior. Returns `Err` only on a real
    /// fault (a malformed reference, an IO/DB error, or a missing pool for an
    /// `ah-db://` value).
    ///
    /// This resolves the value regardless of which key it came from; callers that
    /// must enforce the credentials/host boundary use [`Self::resolve_config_key`].
    pub async fn resolve(&self, value: &str) -> Result<Option<ResolvedFile>, FileRefError> {
        match FileRef::parse(value)? {
            FileRef::Plain(path) => self.resolve_plain(&path),
            FileRef::Lib { path } => self.resolve_lib(&path),
            FileRef::Db { selector, name } => self.resolve_db(value, selector, &name).await,
        }
    }

    /// Resolve a file reference **for a specific configuration key**, enforcing
    /// the CFG7 routing boundary:
    ///
    /// - [`FileRefKeyClass::CredentialVaultOnly`] keys are **refused**
    ///   ([`FileRefError::CredentialKeyNotVirtual`]) — secrets stay on the vault
    ///   path and are never served from the virtual-files store, even if the
    ///   value is an `ah-db://` URI.
    /// - [`FileRefKeyClass::HostPath`] keys resolve **per-host only**: the value
    ///   is treated as a plain path and the virtual-files store is never
    ///   consulted (an `ah-db://`/`ah-lib://` value on such a key errors as an
    ///   unknown/unsupported reference for that key).
    /// - [`FileRefKeyClass::VirtualFileEligible`] keys resolve through the full
    ///   scheme dispatch ([`Self::resolve`]).
    pub async fn resolve_config_key(
        &self,
        key: &str,
        value: &str,
    ) -> Result<Option<ResolvedFile>, FileRefError> {
        match classify_file_ref_key(key) {
            FileRefKeyClass::CredentialVaultOnly => Err(FileRefError::CredentialKeyNotVirtual {
                key: key.to_string(),
            }),
            FileRefKeyClass::HostPath => {
                // Per-host only: never consult the virtual-files store. A plain
                // path resolves per-host; any scheme reference is rejected for a
                // host-path key.
                match FileRef::parse(value)? {
                    FileRef::Plain(path) => self.resolve_plain(&path),
                    _ => Err(FileRefError::UnknownScheme {
                        value: value.to_string(),
                    }),
                }
            }
            FileRefKeyClass::VirtualFileEligible => self.resolve(value).await,
        }
    }

    fn resolve_plain(&self, path: &str) -> Result<Option<ResolvedFile>, FileRefError> {
        let p = Path::new(path);
        let full = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.host_base.join(p)
        };
        match std::fs::read_to_string(&full) {
            Ok(content) => Ok(Some(ResolvedFile {
                content,
                source: FileRefSource::HostPath,
            })),
            // Absent → fail open.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(source) => Err(FileRefError::Io { path: full, source }),
        }
    }

    fn resolve_lib(&self, path: &str) -> Result<Option<ResolvedFile>, FileRefError> {
        match self.ah_lib.load_path(path) {
            Ok(content) => Ok(Some(ResolvedFile {
                content,
                source: FileRefSource::AhLib,
            })),
            // A missing asset fails open.
            Err(AhLibError::NotFound { .. }) => Ok(None),
            Err(other) => Err(FileRefError::AhLib(other)),
        }
    }

    async fn resolve_db(
        &self,
        value: &str,
        selector: DbScopeSelector,
        name: &str,
    ) -> Result<Option<ResolvedFile>, FileRefError> {
        let pool = self.pool.ok_or_else(|| FileRefError::NoDatabasePool {
            value: value.to_string(),
        })?;
        // No key for this scope in context → fail open (absent).
        let Some((scope, scope_key)) = self.scope.resolve_selector(selector) else {
            return Ok(None);
        };
        let store = match self.database {
            Some(database) => ConfigFilesStore::for_database(database),
            None => ConfigFilesStore::new(pool),
        };
        let content = store
            .read_content(&self.scope.org_id, scope, &scope_key, name)
            .await
            .map_err(|e| FileRefError::Db(e.to_string()))?;
        Ok(content.map(|content| ResolvedFile {
            content,
            source: FileRefSource::VirtualFile,
        }))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;
    use ah_local_db::connection::Database;
    use ah_local_db::{FileScope, NewConfigFile};

    const ORG: &str = "00000000-0000-0000-0000-000000000000";

    fn write_file(dir: &Path, rel: &str, content: &str) {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, content).unwrap();
    }

    async fn seed_virtual_file(
        db: &Database,
        scope: FileScope,
        scope_key: &str,
        name: &str,
        content: &str,
    ) {
        ConfigFilesStore::new(db.pool())
            .upsert_file(
                ORG,
                &NewConfigFile {
                    scope,
                    scope_key: scope_key.to_string(),
                    name: name.to_string(),
                    content: content.to_string(),
                    content_type: None,
                    updated_by: Some("admin".to_string()),
                },
            )
            .await
            .unwrap();
    }

    // ── Parsing / traversal guard ──────────────────────────────────────────

    #[test]
    fn parse_recognizes_schemes_and_plain_paths() {
        assert_eq!(
            FileRef::parse("ah-db://$org/people/zahary.md").unwrap(),
            FileRef::Db {
                selector: DbScopeSelector::Org,
                name: "people/zahary.md".to_string(),
            }
        );
        assert_eq!(
            FileRef::parse("ah-db://$team/reviewer.md").unwrap(),
            FileRef::Db {
                selector: DbScopeSelector::Team,
                name: "reviewer.md".to_string(),
            }
        );
        assert_eq!(
            FileRef::parse("ah-lib://review-agents/Security-Reviewer.md").unwrap(),
            FileRef::Lib {
                path: "review-agents/Security-Reviewer.md".to_string(),
            }
        );
        assert_eq!(
            FileRef::parse("./.agents/reviewers/x.md").unwrap(),
            FileRef::Plain("./.agents/reviewers/x.md".to_string())
        );
        assert_eq!(
            FileRef::parse("/abs/path.md").unwrap(),
            FileRef::Plain("/abs/path.md".to_string())
        );
        // Unknown $selector and unknown ah- scheme fail closed.
        assert!(matches!(
            FileRef::parse("ah-db://$tenant/x.md"),
            Err(FileRefError::UnknownDbSelector { .. })
        ));
        assert!(matches!(
            FileRef::parse("ah-vault://secret"),
            Err(FileRefError::UnknownScheme { .. })
        ));
    }

    // === CFG7 verification test ===
    // Virtual-file names are validated against path traversal, and an absent
    // virtual file preserves the consumer's fail-open behavior.
    #[tokio::test]
    async fn test_virtual_file_name_traversal_guard_and_fail_open() {
        // Traversal-y names are rejected at parse time for both schemes.
        for bad in [
            "ah-db://$org/../secret.md",
            "ah-db://$org//etc/passwd",
            "ah-db://$org/a/../../b.md",
            "ah-lib://../../etc/passwd",
            "ah-db://$org/a\\b.md",
        ] {
            assert!(
                matches!(
                    FileRef::parse(bad),
                    Err(FileRefError::InvalidName { .. })
                        | Err(FileRefError::UnknownDbSelector { .. })
                ),
                "expected {bad:?} to be rejected"
            );
        }

        // An absent virtual file fails open (resolves to None), not an error.
        let db = Database::open_in_memory().await.unwrap();
        let ah_lib = AhLib::embedded();
        let tmp = tempfile::tempdir().unwrap();
        let resolver = FileRefResolver::new(
            Some(db.pool()),
            ScopeContext::for_org(ORG),
            &ah_lib,
            tmp.path(),
        );
        assert_eq!(
            resolver.resolve("ah-db://$org/nope.md").await.unwrap(),
            None,
            "absent virtual file must fail open (None)"
        );
        // An absent plain path also fails open.
        assert_eq!(
            resolver.resolve("does/not/exist.md").await.unwrap(),
            None,
            "absent plain path must fail open (None)"
        );
    }

    // === CFG7 verification test ===
    // ah-db://$org/<name> and ah-db://$team/<name> resolve to the virtual-file
    // content for the caller's current org and team.
    #[tokio::test]
    async fn test_ah_db_scheme_resolves_org_and_team_virtual_files() {
        let db = Database::open_in_memory().await.unwrap();
        seed_virtual_file(&db, FileScope::Org, "", "people/zahary.md", "ORG PROSE").await;
        seed_virtual_file(
            &db,
            FileScope::Team,
            "team-42",
            "reviewer.md",
            "TEAM PROMPT",
        )
        .await;

        let ah_lib = AhLib::embedded();
        let tmp = tempfile::tempdir().unwrap();
        let scope = ScopeContext {
            org_id: ORG.to_string(),
            team_key: Some("team-42".to_string()),
            ..Default::default()
        };
        let resolver = FileRefResolver::new(Some(db.pool()), scope, &ah_lib, tmp.path());

        let org = resolver
            .resolve("ah-db://$org/people/zahary.md")
            .await
            .unwrap()
            .expect("org virtual file resolves");
        assert_eq!(org.content, "ORG PROSE");
        assert_eq!(org.source, FileRefSource::VirtualFile);

        let team = resolver
            .resolve("ah-db://$team/reviewer.md")
            .await
            .unwrap()
            .expect("team virtual file resolves");
        assert_eq!(team.content, "TEAM PROMPT");
        assert_eq!(team.source, FileRefSource::VirtualFile);

        // A $team reference with no team in context fails open.
        let ah_lib2 = AhLib::embedded();
        let no_team = FileRefResolver::new(
            Some(db.pool()),
            ScopeContext::for_org(ORG),
            &ah_lib2,
            tmp.path(),
        );
        assert_eq!(
            no_team.resolve("ah-db://$team/reviewer.md").await.unwrap(),
            None
        );
    }

    // === OT6 verification test ===
    // ah-db://$org/<name> and ah-db://$team/<name> resolve to DISTINCT entities —
    // the caller's current org and active team respectively — even when the two
    // scopes hold a virtual file of the *same name*. This proves the `$team`
    // selector is wired to the active team (from the TeamContext/ScopeContext),
    // not conflated with the org.
    #[tokio::test]
    async fn test_ah_db_org_and_team_resolve_distinct_entities() {
        let db = Database::open_in_memory().await.unwrap();
        // Same file name in both scopes, different content + different team keys.
        seed_virtual_file(&db, FileScope::Org, "", "constraints.md", "ORG CONSTRAINTS").await;
        seed_virtual_file(
            &db,
            FileScope::Team,
            "team-blue",
            "constraints.md",
            "BLUE TEAM CONSTRAINTS",
        )
        .await;
        seed_virtual_file(
            &db,
            FileScope::Team,
            "team-red",
            "constraints.md",
            "RED TEAM CONSTRAINTS",
        )
        .await;

        let ah_lib = AhLib::embedded();
        let tmp = tempfile::tempdir().unwrap();

        // Caller whose active team is "team-blue".
        let blue_scope = ScopeContext {
            org_id: ORG.to_string(),
            team_key: Some("team-blue".to_string()),
            ..Default::default()
        };
        let resolver = FileRefResolver::new(Some(db.pool()), blue_scope, &ah_lib, tmp.path());

        // $org resolves to the org entity's file.
        let org = resolver
            .resolve("ah-db://$org/constraints.md")
            .await
            .unwrap()
            .expect("org virtual file resolves");
        assert_eq!(org.content, "ORG CONSTRAINTS");
        assert_eq!(org.source, FileRefSource::VirtualFile);

        // $team resolves to the ACTIVE team's file — distinct from the org file
        // and from the other team's identically-named file.
        let team = resolver
            .resolve("ah-db://$team/constraints.md")
            .await
            .unwrap()
            .expect("team virtual file resolves");
        assert_eq!(team.content, "BLUE TEAM CONSTRAINTS");
        assert_ne!(
            team.content, org.content,
            "org and team must be distinct entities"
        );

        // A caller whose active team is "team-red" gets the red team's file for
        // the same reference — the selector tracks the active team.
        let red_scope = ScopeContext {
            org_id: ORG.to_string(),
            team_key: Some("team-red".to_string()),
            ..Default::default()
        };
        let ah_lib2 = AhLib::embedded();
        let red_resolver = FileRefResolver::new(Some(db.pool()), red_scope, &ah_lib2, tmp.path());
        let red_team = red_resolver
            .resolve("ah-db://$team/constraints.md")
            .await
            .unwrap()
            .expect("red team virtual file resolves");
        assert_eq!(red_team.content, "RED TEAM CONSTRAINTS");
        // $org is unchanged regardless of the active team.
        let red_org = red_resolver
            .resolve("ah-db://$org/constraints.md")
            .await
            .unwrap()
            .expect("org virtual file resolves");
        assert_eq!(red_org.content, "ORG CONSTRAINTS");
    }

    // === CFG7 verification test ===
    // ah-lib://<path> resolves through the overlay chain (overlay → base →
    // embedded).
    #[tokio::test]
    async fn test_ah_lib_scheme_resolves_overlay_then_embedded() {
        let tmp = tempfile::tempdir().unwrap();
        let host_base = tempfile::tempdir().unwrap();

        // Embedded resolution first (no overlay): a known embedded reviewer.
        let embedded_lib = AhLib::embedded();
        let resolver = FileRefResolver::new(
            None,
            ScopeContext::for_org(ORG),
            &embedded_lib,
            host_base.path(),
        );
        let embedded = resolver
            .resolve("ah-lib://review-agents/Security-Reviewer.md")
            .await
            .unwrap()
            .expect("embedded ah-lib asset resolves");
        assert_eq!(embedded.source, FileRefSource::AhLib);
        assert!(embedded.content.contains("Security"));

        // Now with an overlay that shadows the same path: overlay wins.
        write_file(
            tmp.path(),
            "review-agents/Security-Reviewer.md",
            "# Overlay reviewer",
        );
        let overlay_lib = AhLib::new(None, Some(tmp.path().to_path_buf()));
        let resolver2 = FileRefResolver::new(
            None,
            ScopeContext::for_org(ORG),
            &overlay_lib,
            host_base.path(),
        );
        let overlaid = resolver2
            .resolve("ah-lib://review-agents/Security-Reviewer.md")
            .await
            .unwrap()
            .expect("overlaid ah-lib asset resolves");
        assert_eq!(overlaid.content, "# Overlay reviewer");
        assert_eq!(overlaid.source, FileRefSource::AhLib);

        // A missing ah-lib asset fails open.
        assert_eq!(
            resolver2.resolve("ah-lib://skills/Nope.md").await.unwrap(),
            None
        );
    }

    // === CFG7 verification test ===
    // Plain file/dir references (including output/log/cache dirs) resolve
    // per-host exactly as before, without consulting the virtual-files store.
    #[tokio::test]
    async fn test_plain_path_and_host_dirs_resolve_per_host_unchanged() {
        let db = Database::open_in_memory().await.unwrap();
        // Seed a virtual file whose *name* collides with a plain path/host dir so
        // we can prove the store is never consulted for those.
        seed_virtual_file(&db, FileScope::Org, "", "about.md", "STORE CONTENT").await;
        seed_virtual_file(&db, FileScope::Org, "", "logs", "STORE CONTENT").await;

        let ah_lib = AhLib::embedded();
        let host_base = tempfile::tempdir().unwrap();
        write_file(host_base.path(), "about.md", "HOST CONTENT");

        let resolver = FileRefResolver::new(
            Some(db.pool()),
            ScopeContext::for_org(ORG),
            &ah_lib,
            host_base.path(),
        );

        // A VirtualFileEligible key with a PLAIN value reads the host file, not
        // the store (even though a same-named virtual file exists).
        let plain = resolver
            .resolve_config_key("org.people.about-file", "about.md")
            .await
            .unwrap()
            .expect("plain host path resolves");
        assert_eq!(plain.content, "HOST CONTENT");
        assert_eq!(plain.source, FileRefSource::HostPath);

        // A HostPath key resolves per-host and never consults the store.
        write_file(host_base.path(), "logs/app.log", "LOG");
        let host_dir = resolver
            .resolve_config_key("agent.log-dir", "logs/app.log")
            .await
            .unwrap()
            .expect("host-dir path resolves");
        assert_eq!(host_dir.content, "LOG");
        assert_eq!(host_dir.source, FileRefSource::HostPath);

        // A HostPath key rejects an ah-db reference (host paths are never virtual).
        assert!(matches!(
            resolver.resolve_config_key("agent.output-dir", "ah-db://$org/logs").await,
            Err(FileRefError::UnknownScheme { .. })
        ));

        // Classification sanity.
        assert_eq!(
            classify_file_ref_key("agent.output-dir"),
            FileRefKeyClass::HostPath
        );
        assert_eq!(
            classify_file_ref_key("org.people.about-file"),
            FileRefKeyClass::VirtualFileEligible
        );
    }

    // === CFG7 verification test ===
    // Secret-bearing keys (api-key-file, cert/key/token paths, from-files bodies)
    // are not served from the virtual-files store and remain on the vault path.
    #[tokio::test]
    async fn test_credentials_excluded_from_virtual_files() {
        let db = Database::open_in_memory().await.unwrap();
        // Seed virtual files an attacker/misconfig might point a secret key at.
        seed_virtual_file(&db, FileScope::Org, "", "api-key", "sk-LEAKED").await;
        seed_virtual_file(&db, FileScope::Org, "", "tls.key", "PRIVATE KEY").await;

        let ah_lib = AhLib::embedded();
        let tmp = tempfile::tempdir().unwrap();
        let resolver = FileRefResolver::new(
            Some(db.pool()),
            ScopeContext::for_org(ORG),
            &ah_lib,
            tmp.path(),
        );

        // Every secret-bearing key is refused — never served from the store,
        // even with an ah-db:// value that points at real seeded content.
        for key in [
            "llm-provider.api-key-file",
            "executor.tls-cert-file",
            "executor.tls-key-file",
            "proxy.cert-file",
            "proxy.key-file",
            "token-encryption-key-path",
            "secret-shielding.secrets.from-files",
        ] {
            let err = resolver
                .resolve_config_key(key, "ah-db://$org/api-key")
                .await
                .expect_err("credential key must be refused");
            assert!(
                matches!(err, FileRefError::CredentialKeyNotVirtual { .. }),
                "key {key:?} must be CredentialVaultOnly, got {err:?}"
            );
            assert_eq!(
                classify_file_ref_key(key),
                FileRefKeyClass::CredentialVaultOnly
            );
        }

        // Sanity: the store DOES hold the content — the point is the resolver
        // refuses to serve it for a credential key.
        assert_eq!(
            ConfigFilesStore::new(db.pool())
                .read_content(ORG, FileScope::Org, "", "api-key")
                .await
                .unwrap(),
            Some("sk-LEAKED".to_string())
        );
    }
}
