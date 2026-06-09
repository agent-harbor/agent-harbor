// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace materialization for delegated agents (Phase F.3).
//!
//! Given a [`WorkspaceTemplate`], this crate materializes its
//! components into a fresh per-session directory:
//!
//! - [`WorkspaceTemplateComponent::LiteralFile`] -> write content at
//!   the workspace-relative path.
//! - [`WorkspaceTemplateComponent::RepoClone`] -> `git clone` (sparse
//!   when `sparse_paths` is set) at `target_subdir`.
//! - [`WorkspaceTemplateComponent::KbExport`] -> export KB-index
//!   contents into `target_subdir` in the configured format.
//! - [`WorkspaceTemplateComponent::SyntheticDoc`] -> fetch
//!   `source_url` and write the bytes at `target_path`.
//! - [`WorkspaceTemplateComponent::SecretRef`] -> resolve the
//!   referenced secret and accumulate either a tmpfs-mount request
//!   (so the session runtime mounts the secret read-only at
//!   `target_path`) or an env-var assignment.  Secrets are
//!   deliberately *not* written to the on-disk workspace tree.
//!
//! All filesystem operations are confined to the materialization
//! root: any component whose resolved path escapes the root via
//! `..`, an absolute path, or otherwise canonicalizes outside the
//! root is rejected with
//! [`MaterializeError::PathEscapesRoot`].  The path-traversal check
//! is a security boundary (see the Phase F spec, §"Workspace
//! template model").
//!
//! Materialization is reproducible: given the same template and the
//! same external state (KB index, git repo at the pinned ref, secret
//! contents, synthetic-doc source), the on-disk tree is structurally
//! identical from one run to the next.  Reproducibility is verified
//! by [`tests`] below.
//!
//! # Wiring
//!
//! The session runtime constructs a [`Materializer`] with concrete
//! implementations of [`SecretResolver`], [`KbResolver`],
//! [`GitRunner`], and [`HttpFetcher`].  This crate ships:
//!
//! - [`RealGitRunner`] - shells out to `git` via `tokio::process`.
//! - [`ReqwestHttpFetcher`] - fetches bytes via `reqwest`.
//!
//! and stub implementations for tests in [`stubs`].  The real
//! resolvers for secrets and KB indexes live in their respective
//! host crates (Phase D + future KB layer) and are out of scope for
//! F.3.
//!
//! # What this crate does *not* do
//!
//! - It does not apply tmpfs mounts itself.  The
//!   [`MaterializedWorkspace::tmpfs_mounts`] list is handed back to
//!   the session runtime, which mounts each entry inside the sandbox
//!   at the recorded path.
//! - It does not set environment variables itself; same pattern via
//!   [`MaterializedWorkspace::env`].
//! - It does not interpret AGENTS.md content.  That happens in F.5.

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::delegated_agent::{
    KbExportFilter, KbExportFormat, SecretMountKind, WorkspaceTemplate, WorkspaceTemplateComponent,
};
use async_trait::async_trait;
use thiserror::Error;

pub mod stubs;

// ---------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------

/// All possible failures from [`Materializer::materialize`].
#[derive(Debug, Error)]
pub enum MaterializeError {
    /// A component referenced a path that escaped the materialization
    /// root (absolute path, `..` after canonicalization, or otherwise
    /// outside the per-session directory).
    #[error("path escapes materialization root: {0:?}")]
    PathEscapesRoot(PathBuf),

    /// The materialization root could not be created or the per-session
    /// subdirectory was already taken.
    #[error("failed to create materialization root: {0}")]
    RootCreation(std::io::Error),

    /// A required secret could not be resolved.
    #[error("secret resolver failed: {0}")]
    Secret(#[from] SecretResolverError),

    /// A KB export failed.
    #[error("kb resolver failed: {0}")]
    Kb(#[from] KbResolverError),

    /// A `git clone` failed.
    #[error("git runner failed: {0}")]
    Git(#[from] GitRunnerError),

    /// An HTTP fetch for a synthetic doc failed.
    #[error("http fetcher failed: {0}")]
    Http(#[from] HttpFetcherError),

    /// Filesystem operation failed.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Error type returned by [`SecretResolver`].
#[derive(Debug, Error)]
#[error("secret resolver: {message}")]
pub struct SecretResolverError {
    /// Human-readable detail.
    pub message: String,
}

impl SecretResolverError {
    /// Construct an error with a descriptive message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Error type returned by [`KbResolver`].
#[derive(Debug, Error)]
#[error("kb resolver: {message}")]
pub struct KbResolverError {
    /// Human-readable detail.
    pub message: String,
}

impl KbResolverError {
    /// Construct an error with a descriptive message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Error type returned by [`GitRunner`].
#[derive(Debug, Error)]
#[error("git runner: {message}")]
pub struct GitRunnerError {
    /// Human-readable detail.
    pub message: String,
}

impl GitRunnerError {
    /// Construct an error with a descriptive message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Error type returned by [`HttpFetcher`].
#[derive(Debug, Error)]
#[error("http fetcher: {message}")]
pub struct HttpFetcherError {
    /// Human-readable detail.
    pub message: String,
}

impl HttpFetcherError {
    /// Construct an error with a descriptive message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

// ---------------------------------------------------------------------
// Resolver traits
// ---------------------------------------------------------------------

/// Resolves a secret-id to its byte payload.  The real implementation
/// lives in `ah-credentials`; tests use [`stubs::StubSecretResolver`].
#[async_trait]
pub trait SecretResolver: Send + Sync {
    /// Look up the secret identified by `secret_id` and return its raw
    /// bytes.  The caller treats the result as opaque (it can be a
    /// UTF-8 token, a binary key, etc.).
    async fn resolve(&self, secret_id: &str) -> Result<Vec<u8>, SecretResolverError>;
}

/// Exports a knowledge-base index into a directory.  The real
/// implementation will live in the future KB layer; tests use
/// [`stubs::StubKbResolver`].
#[async_trait]
pub trait KbResolver: Send + Sync {
    /// Export the filtered contents of `index_id` into `target_subdir`,
    /// formatted per `format`.
    async fn export(
        &self,
        index_id: &str,
        filter: Option<&KbExportFilter>,
        target_subdir: &Path,
        format: KbExportFormat,
    ) -> Result<(), KbResolverError>;
}

/// Performs `git clone`, optionally sparse and/or shallow.  Production
/// uses [`RealGitRunner`]; tests use [`stubs::StubGitRunner`].
#[async_trait]
pub trait GitRunner: Send + Sync {
    /// Clone `url` at `r#ref` into `target_dir`, optionally restricted
    /// to `sparse_paths`, with an optional shallow `depth`, and with
    /// submodules iff `submodules` is true.
    async fn clone_sparse(
        &self,
        url: &str,
        r#ref: &str,
        sparse_paths: Option<&[String]>,
        depth: Option<u32>,
        submodules: bool,
        target_dir: &Path,
    ) -> Result<(), GitRunnerError>;
}

/// Fetches a remote document by URL.  Production uses
/// [`ReqwestHttpFetcher`]; tests use [`stubs::StubHttpFetcher`].
#[async_trait]
pub trait HttpFetcher: Send + Sync {
    /// Fetch `url` and return the raw response bytes.
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, HttpFetcherError>;
}

// ---------------------------------------------------------------------
// MaterializedWorkspace
// ---------------------------------------------------------------------

/// Result of [`Materializer::materialize`].
#[derive(Debug, Clone, Default)]
pub struct MaterializedWorkspace {
    /// Absolute path to the per-session workspace directory.
    pub root: PathBuf,
    /// Subdirectories under `root` that the session runtime should
    /// treat as ephemeral scratch space.
    pub ephemeral_dirs: Vec<PathBuf>,
    /// Environment variables (from `SecretRef { mount_kind: EnvVar }`)
    /// the session runtime should set when launching the agent.
    pub env: BTreeMap<String, Vec<u8>>,
    /// Tmpfs mounts to apply (from `SecretRef { mount_kind: TmpfsMount
    /// }`): `(mount_path, resolved_secret_bytes, mode)`.  The session
    /// runtime mounts a tmpfs at `mount_path` and writes the bytes
    /// inside.  The bytes never touch the host filesystem outside the
    /// mount.
    pub tmpfs_mounts: Vec<TmpfsMountRequest>,
}

/// One tmpfs-mount request returned by [`Materializer::materialize`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmpfsMountRequest {
    /// Absolute path inside the workspace where the tmpfs should be
    /// mounted (the spec models this as a file path; the runtime
    /// creates the tmpfs containing one file).
    pub mount_path: PathBuf,
    /// Resolved secret contents to expose inside the tmpfs.
    pub contents: Vec<u8>,
    /// POSIX mode the runtime should apply to the secret file.
    pub mode: u32,
}

// ---------------------------------------------------------------------
// Materializer
// ---------------------------------------------------------------------

/// Materializes [`WorkspaceTemplate`]s into per-session directories.
///
/// One [`Materializer`] is constructed per host process and reused
/// across sessions.  All resolvers are shared via `Arc` so the
/// materializer is `Send + Sync`.
pub struct Materializer {
    secret_resolver: Arc<dyn SecretResolver>,
    kb_resolver: Arc<dyn KbResolver>,
    git_runner: Arc<dyn GitRunner>,
    http_fetcher: Arc<dyn HttpFetcher>,
}

impl Materializer {
    /// Construct a new materializer with the four supplied resolvers.
    pub fn new(
        secret_resolver: Arc<dyn SecretResolver>,
        kb_resolver: Arc<dyn KbResolver>,
        git_runner: Arc<dyn GitRunner>,
        http_fetcher: Arc<dyn HttpFetcher>,
    ) -> Self {
        Self {
            secret_resolver,
            kb_resolver,
            git_runner,
            http_fetcher,
        }
    }

    /// Materialize `template` into a fresh subdirectory under
    /// `parent_dir`.  The session id (or any unique label) determines
    /// the subdirectory name.  On success, returns a
    /// [`MaterializedWorkspace`] describing the populated tree plus
    /// any secret mounts / env vars the session runtime must apply.
    pub async fn materialize(
        &self,
        template: &WorkspaceTemplate,
        parent_dir: &Path,
        session_label: &str,
    ) -> Result<MaterializedWorkspace, MaterializeError> {
        let root = parent_dir.join(session_label);
        std::fs::create_dir_all(&root).map_err(MaterializeError::RootCreation)?;

        let mut out = MaterializedWorkspace {
            root: root.clone(),
            ..MaterializedWorkspace::default()
        };

        for component in &template.components {
            self.materialize_component(component, &root, &mut out).await?;
        }

        // Create ephemeral_dirs as empty directories under root.
        for ephem in &template.ephemeral_dirs {
            let resolved = resolve_within_root(&root, ephem)?;
            std::fs::create_dir_all(&resolved)?;
            out.ephemeral_dirs.push(resolved);
        }

        Ok(out)
    }

    async fn materialize_component(
        &self,
        component: &WorkspaceTemplateComponent,
        root: &Path,
        out: &mut MaterializedWorkspace,
    ) -> Result<(), MaterializeError> {
        match component {
            WorkspaceTemplateComponent::LiteralFile {
                path,
                content,
                mode,
                ..
            } => {
                let resolved = resolve_within_root(root, path)?;
                if let Some(parent) = resolved.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&resolved, content.as_bytes())?;
                apply_mode(&resolved, *mode)?;
            }

            WorkspaceTemplateComponent::RepoClone {
                url,
                r#ref,
                sparse_paths,
                target_subdir,
                depth,
                submodules,
            } => {
                let resolved = resolve_within_root(root, target_subdir)?;
                std::fs::create_dir_all(&resolved)?;
                self.git_runner
                    .clone_sparse(
                        url,
                        r#ref,
                        sparse_paths.as_deref(),
                        *depth,
                        *submodules,
                        &resolved,
                    )
                    .await?;
            }

            WorkspaceTemplateComponent::KbExport {
                index_id,
                filter,
                target_subdir,
                format,
            } => {
                let resolved = resolve_within_root(root, target_subdir)?;
                std::fs::create_dir_all(&resolved)?;
                self.kb_resolver.export(index_id, filter.as_ref(), &resolved, *format).await?;
            }

            WorkspaceTemplateComponent::SyntheticDoc {
                source_url,
                target_path,
            } => {
                let resolved = resolve_within_root(root, target_path)?;
                if let Some(parent) = resolved.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let bytes = self.http_fetcher.fetch(source_url).await?;
                std::fs::write(&resolved, &bytes)?;
            }

            WorkspaceTemplateComponent::SecretRef {
                secret_id,
                target_path,
                mode,
                mount_kind,
            } => {
                let bytes = self.secret_resolver.resolve(secret_id).await?;
                match mount_kind {
                    SecretMountKind::TmpfsMount => {
                        // The tmpfs mount path is intentionally treated as an
                        // absolute path requested by the configuration; we
                        // record it verbatim so the session runtime can mount
                        // it inside the sandbox.  We do NOT write the bytes to
                        // disk — that would defeat the point of a tmpfs
                        // mount (the bytes must never persist on the host
                        // workspace tree).
                        out.tmpfs_mounts.push(TmpfsMountRequest {
                            mount_path: PathBuf::from(target_path),
                            contents: bytes,
                            mode: *mode,
                        });
                    }
                    SecretMountKind::EnvVar { var_name } => {
                        // Stash the (possibly binary) secret bytes against the
                        // requested env-var name.  The session runtime is
                        // responsible for turning the bytes into a UTF-8
                        // env-var value (most secrets are UTF-8 tokens; if
                        // they aren't, that's a configuration error caught
                        // at launch time).
                        out.env.insert(var_name.clone(), bytes);
                    }
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Path-traversal guard
// ---------------------------------------------------------------------

/// Resolve a workspace-relative `path` against `root`, rejecting any
/// path that would escape (`..`, absolute paths, or normalization
/// going outside `root`).
///
/// Symlinks are not resolved here because the materialization root is
/// freshly created and the path is expected not to exist yet (we are
/// about to write it).  The guard is structural: it operates on the
/// path components, not on what they resolve to on disk.
fn resolve_within_root(root: &Path, raw: &str) -> Result<PathBuf, MaterializeError> {
    let candidate = PathBuf::from(raw);

    // Reject absolute paths outright: every component path is
    // workspace-relative per the spec.
    if candidate.is_absolute() {
        return Err(MaterializeError::PathEscapesRoot(candidate));
    }

    // Walk components, rejecting any `..` (could escape) or `RootDir`
    // (would re-anchor).  `CurDir` (`.`) is harmless.
    let mut normalized = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                return Err(MaterializeError::PathEscapesRoot(candidate));
            }
            Component::ParentDir => {
                return Err(MaterializeError::PathEscapesRoot(candidate));
            }
            Component::CurDir => {}
            Component::Normal(part) => {
                normalized.push(part);
            }
        }
    }

    // Defensive: empty path is not a valid target.
    if normalized.as_os_str().is_empty() {
        return Err(MaterializeError::PathEscapesRoot(candidate));
    }

    Ok(root.join(normalized))
}

// ---------------------------------------------------------------------
// Mode application
// ---------------------------------------------------------------------

#[cfg(unix)]
fn apply_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(path, perms)
}

#[cfg(not(unix))]
fn apply_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    // POSIX mode is not meaningful on Windows; the spec says ignore.
    Ok(())
}

// ---------------------------------------------------------------------
// Real implementations
// ---------------------------------------------------------------------

/// Production [`GitRunner`] that shells out to the `git` binary via
/// `tokio::process::Command`.
pub struct RealGitRunner {
    /// Path to the `git` executable (default `"git"`).
    pub git_bin: String,
}

impl Default for RealGitRunner {
    fn default() -> Self {
        Self {
            git_bin: "git".to_string(),
        }
    }
}

#[async_trait]
impl GitRunner for RealGitRunner {
    async fn clone_sparse(
        &self,
        url: &str,
        r#ref: &str,
        sparse_paths: Option<&[String]>,
        depth: Option<u32>,
        submodules: bool,
        target_dir: &Path,
    ) -> Result<(), GitRunnerError> {
        use tokio::process::Command;

        // We use `git -c <opt>` instead of `git clone --sparse` because
        // the latter requires a recent git; the multi-step form (init,
        // remote add, sparse-checkout, fetch, checkout) is the
        // portable equivalent and is what the spec recommends.
        //
        // Steps:
        //   1) git init <target_dir>
        //   2) git -C <dir> remote add origin <url>
        //   3) if sparse_paths: git -C <dir> sparse-checkout init --cone
        //      then git -C <dir> sparse-checkout set <paths...>
        //   4) git -C <dir> fetch --depth=N origin <ref>
        //   5) git -C <dir> checkout FETCH_HEAD
        //   6) if submodules: git -C <dir> submodule update --init --recursive

        let run = |args: Vec<String>| {
            let git_bin = self.git_bin.clone();
            async move {
                let output = Command::new(&git_bin)
                    .args(&args)
                    .output()
                    .await
                    .map_err(|e| GitRunnerError::new(format!("spawn git: {e}")))?;
                if !output.status.success() {
                    let stderr = String::from_utf8_lossy(&output.stderr);
                    return Err(GitRunnerError::new(format!(
                        "git {args:?} failed: {stderr}"
                    )));
                }
                Ok::<_, GitRunnerError>(())
            }
        };

        let target = target_dir.to_string_lossy().into_owned();

        run(vec!["init".into(), target.clone()]).await?;
        run(vec![
            "-C".into(),
            target.clone(),
            "remote".into(),
            "add".into(),
            "origin".into(),
            url.to_string(),
        ])
        .await?;

        if let Some(paths) = sparse_paths {
            run(vec![
                "-C".into(),
                target.clone(),
                "sparse-checkout".into(),
                "init".into(),
                "--cone".into(),
            ])
            .await?;
            let mut args = vec![
                "-C".into(),
                target.clone(),
                "sparse-checkout".into(),
                "set".into(),
            ];
            args.extend(paths.iter().cloned());
            run(args).await?;
        }

        let mut fetch = vec!["-C".into(), target.clone(), "fetch".into()];
        if let Some(d) = depth {
            fetch.push(format!("--depth={d}"));
        }
        fetch.push("origin".into());
        fetch.push(r#ref.to_string());
        run(fetch).await?;

        run(vec![
            "-C".into(),
            target.clone(),
            "checkout".into(),
            "FETCH_HEAD".into(),
        ])
        .await?;

        if submodules {
            run(vec![
                "-C".into(),
                target,
                "submodule".into(),
                "update".into(),
                "--init".into(),
                "--recursive".into(),
            ])
            .await?;
        }

        Ok(())
    }
}

/// Production [`HttpFetcher`] backed by `reqwest`.
pub struct ReqwestHttpFetcher {
    /// Underlying client.  Construct with default settings or supply a
    /// pre-configured one (timeouts, redirects, etc.).
    pub client: reqwest::Client,
}

impl Default for ReqwestHttpFetcher {
    fn default() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

#[async_trait]
impl HttpFetcher for ReqwestHttpFetcher {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, HttpFetcherError> {
        let resp = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| HttpFetcherError::new(format!("GET {url}: {e}")))?;
        if !resp.status().is_success() {
            return Err(HttpFetcherError::new(format!(
                "GET {url}: status {}",
                resp.status()
            )));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| HttpFetcherError::new(format!("read body {url}: {e}")))?;
        Ok(bytes.to_vec())
    }
}

// ---------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::stubs::*;
    use super::*;
    use ah_domain_types::delegated_agent::{
        ContentFormat, KbExportFilter, KbExportFormat, SecretMountKind, WorkspaceTemplate,
        WorkspaceTemplateComponent,
    };
    use chrono::Utc;
    use std::sync::Arc;
    use tempfile::TempDir;

    fn empty_template(components: Vec<WorkspaceTemplateComponent>) -> WorkspaceTemplate {
        let now = Utc::now();
        WorkspaceTemplate {
            id: "tpl-test".into(),
            tenant_id: "tenant-test".into(),
            name: "test".into(),
            description: None,
            components,
            ephemeral_dirs: vec![],
            created_by_ah_user_id: "user".into(),
            created_at: now,
            updated_at: now,
        }
    }

    fn make_materializer(
        secret: Arc<StubSecretResolver>,
        kb: Arc<StubKbResolver>,
        git: Arc<StubGitRunner>,
        http: Arc<StubHttpFetcher>,
    ) -> Materializer {
        Materializer::new(secret, kb, git, http)
    }

    fn default_materializer_and_stubs() -> (
        Materializer,
        Arc<StubSecretResolver>,
        Arc<StubKbResolver>,
        Arc<StubGitRunner>,
        Arc<StubHttpFetcher>,
    ) {
        let s = Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new()));
        let k = Arc::new(StubKbResolver::default());
        let g = Arc::new(StubGitRunner::default());
        let h = Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new()));
        let m = make_materializer(s.clone(), k.clone(), g.clone(), h.clone());
        (m, s, k, g, h)
    }

    #[tokio::test]
    async fn materialize_literal_file_writes_content_with_mode() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::LiteralFile {
            path: "AGENTS.md".into(),
            content: "# hi\n".into(),
            format: ContentFormat::Markdown,
            mode: 0o600,
        }]);

        let ws = m.materialize(&tpl, tmp.path(), "sess-1").await.unwrap();
        let file_path = ws.root.join("AGENTS.md");
        let written = std::fs::read_to_string(&file_path).unwrap();
        assert_eq!(written, "# hi\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let meta = std::fs::metadata(&file_path).unwrap();
            // We compare only the low 12 mode bits; higher bits are
            // file-type indicators and not what we set.
            assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        }
    }

    #[tokio::test]
    async fn materialize_literal_file_creates_parent_dirs() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::LiteralFile {
            path: "docs/strategy/launch.md".into(),
            content: "plan".into(),
            format: ContentFormat::Markdown,
            mode: 0o644,
        }]);
        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();
        let s = std::fs::read_to_string(ws.root.join("docs/strategy/launch.md")).unwrap();
        assert_eq!(s, "plan");
    }

    #[tokio::test]
    async fn materialize_blocks_path_traversal_with_dotdot() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::LiteralFile {
            path: "../escape.txt".into(),
            content: "evil".into(),
            format: ContentFormat::PlainText,
            mode: 0o644,
        }]);
        let err = m.materialize(&tpl, tmp.path(), "s").await.unwrap_err();
        assert!(matches!(err, MaterializeError::PathEscapesRoot(_)));
        assert!(!tmp.path().join("escape.txt").exists());
    }

    #[tokio::test]
    async fn materialize_blocks_path_traversal_with_absolute() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::LiteralFile {
            path: "/etc/passwd".into(),
            content: "evil".into(),
            format: ContentFormat::PlainText,
            mode: 0o644,
        }]);
        let err = m.materialize(&tpl, tmp.path(), "s").await.unwrap_err();
        assert!(matches!(err, MaterializeError::PathEscapesRoot(_)));
    }

    #[tokio::test]
    async fn materialize_blocks_path_traversal_with_embedded_dotdot() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::LiteralFile {
            path: "docs/../../escape.txt".into(),
            content: "evil".into(),
            format: ContentFormat::PlainText,
            mode: 0o644,
        }]);
        let err = m.materialize(&tpl, tmp.path(), "s").await.unwrap_err();
        assert!(matches!(err, MaterializeError::PathEscapesRoot(_)));
    }

    #[tokio::test]
    async fn materialize_repo_clone_calls_git_runner() {
        let tmp = TempDir::new().unwrap();
        let (m, _s, _k, g, _h) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::RepoClone {
            url: "https://github.com/acme/product-docs".into(),
            r#ref: "main".into(),
            sparse_paths: Some(vec!["docs/public/**".into()]),
            target_subdir: "docs/product".into(),
            depth: Some(1),
            submodules: false,
        }]);

        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();

        let calls = g.calls();
        assert_eq!(calls.len(), 1);
        let c = &calls[0];
        assert_eq!(c.url, "https://github.com/acme/product-docs");
        assert_eq!(c.r#ref, "main");
        assert_eq!(
            c.sparse_paths.as_deref(),
            Some(&["docs/public/**".into()][..])
        );
        assert_eq!(c.depth, Some(1));
        assert!(!c.submodules);
        assert_eq!(c.target_dir, ws.root.join("docs/product"));
        assert!(c.target_dir.exists());
    }

    #[tokio::test]
    async fn materialize_kb_export_calls_kb_resolver() {
        let tmp = TempDir::new().unwrap();
        let (m, _s, k, _g, _h) = default_materializer_and_stubs();
        let tpl = empty_template(vec![WorkspaceTemplateComponent::KbExport {
            index_id: "kb-1".into(),
            filter: Some(KbExportFilter {
                tags: vec!["public".into()],
                since: None,
                max_documents: Some(100),
            }),
            target_subdir: "docs/kb".into(),
            format: KbExportFormat::Markdown,
        }]);

        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();

        let calls = k.calls();
        assert_eq!(calls.len(), 1);
        let c = &calls[0];
        assert_eq!(c.index_id, "kb-1");
        assert_eq!(c.format, KbExportFormat::Markdown);
        assert_eq!(c.target_subdir, ws.root.join("docs/kb"));
        let filter = c.filter.as_ref().unwrap();
        assert_eq!(filter.tags, vec!["public".to_string()]);
        assert_eq!(filter.max_documents, Some(100));
    }

    #[tokio::test]
    async fn materialize_synthetic_doc_writes_fetched_content() {
        let tmp = TempDir::new().unwrap();
        let bytes: &[u8] = b"plan-doc";
        let http = Arc::new(StubHttpFetcher::new(vec![("manager://launch-plan", bytes)]));
        let m = make_materializer(
            Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            http.clone(),
        );

        let tpl = empty_template(vec![WorkspaceTemplateComponent::SyntheticDoc {
            source_url: "manager://launch-plan".into(),
            target_path: "docs/strategy/launch.md".into(),
        }]);

        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();
        let read = std::fs::read(ws.root.join("docs/strategy/launch.md")).unwrap();
        assert_eq!(read, bytes);

        let calls = http.calls();
        assert_eq!(calls, vec!["manager://launch-plan".to_string()]);
    }

    #[tokio::test]
    async fn materialize_secret_ref_tmpfs_mount_adds_to_tmpfs_list() {
        let tmp = TempDir::new().unwrap();
        let secret = Arc::new(StubSecretResolver::new(vec![(
            "secret-mastodon-token",
            &b"abc123"[..],
        )]));
        let m = make_materializer(
            secret.clone(),
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
        );

        let tpl = empty_template(vec![WorkspaceTemplateComponent::SecretRef {
            secret_id: "secret-mastodon-token".into(),
            target_path: "/run/secrets/mastodon".into(),
            mode: 0o400,
            mount_kind: SecretMountKind::TmpfsMount,
        }]);
        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();

        assert_eq!(ws.tmpfs_mounts.len(), 1);
        let req = &ws.tmpfs_mounts[0];
        assert_eq!(req.mount_path, PathBuf::from("/run/secrets/mastodon"));
        assert_eq!(req.contents, b"abc123".to_vec());
        assert_eq!(req.mode, 0o400);

        // No on-disk file was written for the secret.
        assert!(!ws.root.join("run/secrets/mastodon").exists());
        // And nothing at the literal absolute path (we didn't even
        // try to write there).
        let lookups = secret.calls();
        assert_eq!(lookups, vec!["secret-mastodon-token".to_string()]);
    }

    #[tokio::test]
    async fn materialize_secret_ref_env_var_adds_to_env() {
        let tmp = TempDir::new().unwrap();
        let secret = Arc::new(StubSecretResolver::new(vec![(
            "secret-llm-key",
            &b"sk-xyz"[..],
        )]));
        let m = make_materializer(
            secret.clone(),
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
        );

        let tpl = empty_template(vec![WorkspaceTemplateComponent::SecretRef {
            secret_id: "secret-llm-key".into(),
            target_path: "ENV".into(),
            mode: 0o400,
            mount_kind: SecretMountKind::EnvVar {
                var_name: "LLM_API_KEY".into(),
            },
        }]);
        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();

        assert_eq!(ws.env.len(), 1);
        assert_eq!(
            ws.env.get("LLM_API_KEY").map(|v| v.as_slice()),
            Some(&b"sk-xyz"[..])
        );

        // No on-disk file written.
        assert!(ws.tmpfs_mounts.is_empty());
        assert!(!ws.root.join("ENV").exists());
    }

    #[tokio::test]
    async fn materialize_ephemeral_dirs_created_empty() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let mut tpl = empty_template(vec![]);
        tpl.ephemeral_dirs = vec!["notes/".into(), "scratch/work".into()];
        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();
        assert_eq!(ws.ephemeral_dirs.len(), 2);
        for dir in &ws.ephemeral_dirs {
            assert!(dir.is_dir());
            // Empty.
            assert_eq!(std::fs::read_dir(dir).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn materialize_ephemeral_dirs_blocks_path_traversal() {
        let tmp = TempDir::new().unwrap();
        let (m, ..) = default_materializer_and_stubs();
        let mut tpl = empty_template(vec![]);
        tpl.ephemeral_dirs = vec!["../bad".into()];
        let err = m.materialize(&tpl, tmp.path(), "s").await.unwrap_err();
        assert!(matches!(err, MaterializeError::PathEscapesRoot(_)));
    }

    #[tokio::test]
    async fn materialize_reproducible_with_same_inputs() {
        let tmp_a = TempDir::new().unwrap();
        let tmp_b = TempDir::new().unwrap();

        let make = || {
            let s = Arc::new(StubSecretResolver::new(vec![("sec", &b"secret-bytes"[..])]));
            let k = Arc::new(StubKbResolver::with_files(vec![(
                "index.md".into(),
                b"# kb-index\n".to_vec(),
            )]));
            let g = Arc::new(StubGitRunner::with_file_drop(
                "README.md",
                b"# cloned\n".to_vec(),
            ));
            let h = Arc::new(StubHttpFetcher::new(vec![("manager://x", &b"synth"[..])]));
            (s, k, g, h)
        };

        let tpl = empty_template(vec![
            WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# agents\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            },
            WorkspaceTemplateComponent::RepoClone {
                url: "https://x/y".into(),
                r#ref: "main".into(),
                sparse_paths: None,
                target_subdir: "docs/clone".into(),
                depth: None,
                submodules: false,
            },
            WorkspaceTemplateComponent::KbExport {
                index_id: "kb".into(),
                filter: None,
                target_subdir: "docs/kb".into(),
                format: KbExportFormat::Markdown,
            },
            WorkspaceTemplateComponent::SyntheticDoc {
                source_url: "manager://x".into(),
                target_path: "docs/strat.md".into(),
            },
            WorkspaceTemplateComponent::SecretRef {
                secret_id: "sec".into(),
                target_path: "/run/secrets/x".into(),
                mode: 0o400,
                mount_kind: SecretMountKind::TmpfsMount,
            },
        ]);

        let (sa, ka, ga, ha) = make();
        let ws_a = make_materializer(sa, ka, ga, ha)
            .materialize(&tpl, tmp_a.path(), "s")
            .await
            .unwrap();

        let (sb, kb, gb, hb) = make();
        let ws_b = make_materializer(sb, kb, gb, hb)
            .materialize(&tpl, tmp_b.path(), "s")
            .await
            .unwrap();

        // Structural equality: walk both trees, gather (rel_path,
        // content_hash) pairs, compare.
        let walk = |root: &Path| -> Vec<(PathBuf, Vec<u8>)> {
            let mut out = Vec::new();
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir).unwrap() {
                    let e = entry.unwrap();
                    let p = e.path();
                    if p.is_dir() {
                        stack.push(p);
                    } else {
                        let rel = p.strip_prefix(root).unwrap().to_path_buf();
                        let content = std::fs::read(&p).unwrap();
                        out.push((rel, content));
                    }
                }
            }
            out.sort();
            out
        };

        let tree_a = walk(&ws_a.root);
        let tree_b = walk(&ws_b.root);
        assert_eq!(tree_a, tree_b);

        // Tmpfs requests are also identical.
        assert_eq!(ws_a.tmpfs_mounts, ws_b.tmpfs_mounts);
    }

    #[tokio::test]
    async fn materialize_complex_template_all_component_kinds() {
        let tmp = TempDir::new().unwrap();
        let secret = Arc::new(StubSecretResolver::new(vec![
            ("sec-tmpfs", &b"t-bytes"[..]),
            ("sec-env", &b"e-bytes"[..]),
        ]));
        let kb = Arc::new(StubKbResolver::with_files(vec![
            ("doc1.md".into(), b"# d1\n".to_vec()),
            ("doc2.md".into(), b"# d2\n".to_vec()),
        ]));
        let git = Arc::new(StubGitRunner::with_file_drop(
            "README.md",
            b"# cloned\n".to_vec(),
        ));
        let http = Arc::new(StubHttpFetcher::new(vec![(
            "manager://launch-plan",
            &b"plan"[..],
        )]));

        let m = make_materializer(secret.clone(), kb.clone(), git.clone(), http.clone());

        let mut tpl = empty_template(vec![
            WorkspaceTemplateComponent::LiteralFile {
                path: "AGENTS.md".into(),
                content: "# Agent\n".into(),
                format: ContentFormat::Markdown,
                mode: 0o644,
            },
            WorkspaceTemplateComponent::RepoClone {
                url: "https://github.com/acme/docs".into(),
                r#ref: "main".into(),
                sparse_paths: Some(vec!["docs/public/**".into()]),
                target_subdir: "docs/product".into(),
                depth: Some(1),
                submodules: false,
            },
            WorkspaceTemplateComponent::KbExport {
                index_id: "kb-1".into(),
                filter: None,
                target_subdir: "docs/kb".into(),
                format: KbExportFormat::Markdown,
            },
            WorkspaceTemplateComponent::SyntheticDoc {
                source_url: "manager://launch-plan".into(),
                target_path: "docs/strategy/launch.md".into(),
            },
            WorkspaceTemplateComponent::SecretRef {
                secret_id: "sec-tmpfs".into(),
                target_path: "/run/secrets/mastodon".into(),
                mode: 0o400,
                mount_kind: SecretMountKind::TmpfsMount,
            },
            WorkspaceTemplateComponent::SecretRef {
                secret_id: "sec-env".into(),
                target_path: "ENV".into(),
                mode: 0o400,
                mount_kind: SecretMountKind::EnvVar {
                    var_name: "LLM_API_KEY".into(),
                },
            },
        ]);
        tpl.ephemeral_dirs = vec!["notes/".into()];

        let ws = m.materialize(&tpl, tmp.path(), "s").await.unwrap();

        // All on-disk artifacts present.
        assert!(ws.root.join("AGENTS.md").exists());
        assert!(ws.root.join("docs/product").is_dir());
        assert!(ws.root.join("docs/product/README.md").exists());
        assert!(ws.root.join("docs/kb").is_dir());
        assert!(ws.root.join("docs/kb/doc1.md").exists());
        assert!(ws.root.join("docs/kb/doc2.md").exists());
        assert!(ws.root.join("docs/strategy/launch.md").exists());
        assert!(ws.root.join("notes").is_dir());

        // Secret-Ref side channels populated.
        assert_eq!(ws.tmpfs_mounts.len(), 1);
        assert_eq!(ws.env.len(), 1);
        assert_eq!(
            ws.env.get("LLM_API_KEY").map(|v| v.as_slice()),
            Some(&b"e-bytes"[..])
        );

        // No secrets on disk.
        assert!(!ws.root.join("run/secrets/mastodon").exists());
        assert!(!ws.root.join("ENV").exists());

        // Stub call counts.
        assert_eq!(secret.calls().len(), 2);
        assert_eq!(kb.calls().len(), 1);
        assert_eq!(git.calls().len(), 1);
        assert_eq!(http.calls().len(), 1);
    }

    #[tokio::test]
    async fn secret_resolver_error_is_propagated() {
        let tmp = TempDir::new().unwrap();
        let secret = Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new()));
        let m = make_materializer(
            secret,
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
        );
        let tpl = empty_template(vec![WorkspaceTemplateComponent::SecretRef {
            secret_id: "missing".into(),
            target_path: "/run/secrets/x".into(),
            mode: 0o400,
            mount_kind: SecretMountKind::TmpfsMount,
        }]);
        let err = m.materialize(&tpl, tmp.path(), "s").await.unwrap_err();
        assert!(matches!(err, MaterializeError::Secret(_)));
    }

    #[tokio::test]
    async fn http_fetcher_error_is_propagated() {
        let tmp = TempDir::new().unwrap();
        let m = make_materializer(
            Arc::new(StubSecretResolver::new(Vec::<(&str, &[u8])>::new())),
            Arc::new(StubKbResolver::default()),
            Arc::new(StubGitRunner::default()),
            Arc::new(StubHttpFetcher::new(Vec::<(&str, &[u8])>::new())),
        );
        let tpl = empty_template(vec![WorkspaceTemplateComponent::SyntheticDoc {
            source_url: "manager://missing".into(),
            target_path: "missing.md".into(),
        }]);
        let err = m.materialize(&tpl, tmp.path(), "s").await.unwrap_err();
        assert!(matches!(err, MaterializeError::Http(_)));
    }
}
