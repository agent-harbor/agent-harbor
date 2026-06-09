// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stub implementations of the resolver traits for tests.
//!
//! Each stub records the calls it received so tests can assert on
//! dispatch behavior, and returns deterministic values so tests can
//! assert on the materialized tree without depending on external
//! systems (real git, real HTTP, real secrets vault).
//!
//! Stubs are exposed as `pub` so downstream crates (F.4 session
//! runtime tests, marketing-template fixtures, etc.) can reuse them.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_domain_types::delegated_agent::{KbExportFilter, KbExportFormat};
use async_trait::async_trait;

use crate::{
    GitRunner, GitRunnerError, HttpFetcher, HttpFetcherError, KbResolver, KbResolverError,
    SecretResolver, SecretResolverError,
};

// ---------------------------------------------------------------------
// StubSecretResolver
// ---------------------------------------------------------------------

/// Test-only [`SecretResolver`] backed by an in-memory map.
pub struct StubSecretResolver {
    table: std::collections::BTreeMap<String, Vec<u8>>,
    calls: Mutex<Vec<String>>,
}

impl StubSecretResolver {
    /// Build a stub resolver with the supplied (secret_id, bytes) pairs.
    pub fn new<S: Into<String>, B: AsRef<[u8]>>(entries: Vec<(S, B)>) -> Self {
        let mut table = std::collections::BTreeMap::new();
        for (k, v) in entries {
            table.insert(k.into(), v.as_ref().to_vec());
        }
        Self {
            table,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Recorded `resolve` calls, in order.
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl SecretResolver for StubSecretResolver {
    async fn resolve(&self, secret_id: &str) -> Result<Vec<u8>, SecretResolverError> {
        self.calls.lock().unwrap().push(secret_id.to_string());
        self.table
            .get(secret_id)
            .cloned()
            .ok_or_else(|| SecretResolverError::new(format!("no such secret: {secret_id}")))
    }
}

// ---------------------------------------------------------------------
// StubKbResolver
// ---------------------------------------------------------------------

/// One recorded [`KbResolver::export`] call.
#[derive(Debug, Clone)]
pub struct StubKbCall {
    /// The KB-index id requested.
    pub index_id: String,
    /// The filter the materializer passed through (cloned).
    pub filter: Option<KbExportFilter>,
    /// The on-disk target directory the materializer resolved.
    pub target_subdir: PathBuf,
    /// The requested export format.
    pub format: KbExportFormat,
}

/// Test-only [`KbResolver`].
///
/// By default it just records the calls.  Construct via
/// [`StubKbResolver::with_files`] to also write a fixed set of files
/// into the target directory (so the resulting workspace tree contains
/// predictable content for reproducibility tests).
#[derive(Default)]
pub struct StubKbResolver {
    files: Vec<(PathBuf, Vec<u8>)>,
    calls: Mutex<Vec<StubKbCall>>,
}

impl StubKbResolver {
    /// Construct a stub that writes the supplied files (path relative
    /// to the export target dir, bytes) on every `export` call.
    pub fn with_files(files: Vec<(PathBuf, Vec<u8>)>) -> Self {
        Self {
            files,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Recorded calls, in order.
    pub fn calls(&self) -> Vec<StubKbCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl KbResolver for StubKbResolver {
    async fn export(
        &self,
        index_id: &str,
        filter: Option<&KbExportFilter>,
        target_subdir: &Path,
        format: KbExportFormat,
    ) -> Result<(), KbResolverError> {
        self.calls.lock().unwrap().push(StubKbCall {
            index_id: index_id.to_string(),
            filter: filter.cloned(),
            target_subdir: target_subdir.to_path_buf(),
            format,
        });
        for (rel, content) in &self.files {
            let full = target_subdir.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| KbResolverError::new(format!("mkdir: {e}")))?;
            }
            std::fs::write(&full, content)
                .map_err(|e| KbResolverError::new(format!("write {full:?}: {e}")))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// StubGitRunner
// ---------------------------------------------------------------------

/// One recorded [`GitRunner::clone_sparse`] call.
#[derive(Debug, Clone)]
pub struct StubGitCall {
    /// Repo URL.
    pub url: String,
    /// Ref (branch / tag / commit).
    pub r#ref: String,
    /// Sparse-checkout paths, if any.
    pub sparse_paths: Option<Vec<String>>,
    /// Shallow-clone depth, if any.
    pub depth: Option<u32>,
    /// Submodules flag.
    pub submodules: bool,
    /// The on-disk target directory.
    pub target_dir: PathBuf,
}

/// Test-only [`GitRunner`].  Records call args; optionally drops a
/// fixture file in the target directory.
#[derive(Default)]
pub struct StubGitRunner {
    drop_file: Option<(PathBuf, Vec<u8>)>,
    calls: Mutex<Vec<StubGitCall>>,
}

impl StubGitRunner {
    /// Construct a stub that drops a single fixture file at
    /// `<target_dir>/<rel>` whenever `clone_sparse` is called.
    pub fn with_file_drop(rel: impl Into<PathBuf>, contents: Vec<u8>) -> Self {
        Self {
            drop_file: Some((rel.into(), contents)),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Recorded calls, in order.
    pub fn calls(&self) -> Vec<StubGitCall> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl GitRunner for StubGitRunner {
    async fn clone_sparse(
        &self,
        url: &str,
        r#ref: &str,
        sparse_paths: Option<&[String]>,
        depth: Option<u32>,
        submodules: bool,
        target_dir: &Path,
    ) -> Result<(), GitRunnerError> {
        self.calls.lock().unwrap().push(StubGitCall {
            url: url.to_string(),
            r#ref: r#ref.to_string(),
            sparse_paths: sparse_paths.map(|s| s.to_vec()),
            depth,
            submodules,
            target_dir: target_dir.to_path_buf(),
        });

        if let Some((rel, contents)) = &self.drop_file {
            let full = target_dir.join(rel);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| GitRunnerError::new(format!("mkdir: {e}")))?;
            }
            std::fs::write(&full, contents)
                .map_err(|e| GitRunnerError::new(format!("write {full:?}: {e}")))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------
// StubHttpFetcher
// ---------------------------------------------------------------------

/// Test-only [`HttpFetcher`] backed by an in-memory map of
/// (url, bytes).
pub struct StubHttpFetcher {
    table: std::collections::BTreeMap<String, Vec<u8>>,
    calls: Mutex<Vec<String>>,
}

impl StubHttpFetcher {
    /// Construct a stub with the supplied (url, bytes) pairs.
    pub fn new<S: Into<String>, B: AsRef<[u8]>>(entries: Vec<(S, B)>) -> Self {
        let mut table = std::collections::BTreeMap::new();
        for (k, v) in entries {
            table.insert(k.into(), v.as_ref().to_vec());
        }
        Self {
            table,
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Recorded fetch calls (URLs), in order.
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl HttpFetcher for StubHttpFetcher {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, HttpFetcherError> {
        self.calls.lock().unwrap().push(url.to_string());
        self.table
            .get(url)
            .cloned()
            .ok_or_else(|| HttpFetcherError::new(format!("no such url: {url}")))
    }
}
