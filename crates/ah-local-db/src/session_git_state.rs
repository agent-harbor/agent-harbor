// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Host-owned inspection state. No workspace file is an authority.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    path::{Component, Path, PathBuf},
    process::Command,
};

pub fn key(session_id: &str) -> String {
    format!("{:x}", Sha256::digest(session_id.as_bytes()))
}

/// Private refs also include the workspace: linked worktrees share a ref store.
pub fn ref_key(workspace: &Path, session_id: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(workspace.as_os_str().as_encoded_bytes());
    digest.update([0]);
    digest.update(session_id.as_bytes());
    format!("{:x}", digest.finalize())
}

/// One repository's private ref for one `endpoint` (`start`, `end` or
/// `stat`) of a session's inspection. Repositories of one workspace can share
/// a ref store as well: linked worktrees of one repository, as sibling
/// workspaces often hold, share their common directory's refs. So the name
/// also carries the repository's path in the workspace; without it, two such
/// worktrees pin the same ref, and the second either fails on the first's
/// lock or replaces its target.
pub fn endpoint_ref(
    workspace: &Path,
    session_id: &str,
    repository: &Path,
    endpoint: &str,
) -> String {
    let path = repository.to_string_lossy().replace('\\', "/");
    let repository_key = format!("{:x}", Sha256::digest(path.as_bytes()));
    format!(
        "refs/ah/session-git/{}/{}/{endpoint}",
        ref_key(workspace, session_id),
        &repository_key[..16]
    )
}

/// The ref every repository of a session shared for `endpoint` before
/// [`endpoint_ref`]: still read and removed for sessions recorded then.
pub fn legacy_endpoint_ref(workspace: &Path, session_id: &str, endpoint: &str) -> String {
    format!(
        "refs/ah/session-git/{}/{endpoint}",
        ref_key(workspace, session_id)
    )
}

/// Atomic publication: the baseline and first finalized endpoint win.
/// Implementations must bound database/lock waits and never hold a transaction
/// while capturing Git. The value is private host data, not client session input.
#[async_trait::async_trait]
pub trait Store: Send + Sync {
    async fn inspection_load(&self, session_id: &str) -> Result<Option<String>>;
    async fn inspection_cas(
        &self,
        session_id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> Result<bool>;
}

/// Ephemeral servers retain inspection state in host memory.
#[derive(Default)]
pub struct MemoryStore(tokio::sync::Mutex<std::collections::HashMap<String, String>>);
#[async_trait::async_trait]
impl Store for MemoryStore {
    async fn inspection_load(&self, session_id: &str) -> Result<Option<String>> {
        Ok(
            tokio::time::timeout(std::time::Duration::from_secs(5), self.0.lock())
                .await?
                .get(session_id)
                .cloned(),
        )
    }
    async fn inspection_cas(
        &self,
        session_id: &str,
        expected: Option<&str>,
        value: &str,
    ) -> Result<bool> {
        let mut values =
            tokio::time::timeout(std::time::Duration::from_secs(5), self.0.lock()).await?;
        if values.get(session_id).map(String::as_str) != expected {
            return Ok(false);
        }
        values.insert(session_id.to_owned(), value.to_owned());
        Ok(true)
    }
}
impl MemoryStore {
    pub async fn remove(&self, session_id: &str) -> Result<()> {
        let value = tokio::time::timeout(std::time::Duration::from_secs(5), self.0.lock())
            .await?
            .remove(session_id);
        if let Some(value) = value {
            remove_refs(value).await?;
        }
        Ok(())
    }
}

/// Ref cleanup runs off the async runtime. Stored paths are host-owned, and
/// deleting a session never opens or waits on an agent-controlled lock file.
pub async fn remove_refs(value: String) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        #[derive(serde::Deserialize)]
        struct Manifest {
            workspace: PathBuf,
            session_id: String,
            repositories: Vec<Repository>,
        }
        #[derive(serde::Deserialize)]
        struct Repository {
            path: PathBuf,
        }
        let saved: Manifest = serde_json::from_str(&value)?;
        let workspace = std::fs::canonicalize(&saved.workspace)?;
        cleanup_legacy(&workspace, &saved.session_id)?;
        for repository in saved.repositories {
            ensure!(
                repository.path.components().all(|c| matches!(c, Component::Normal(_))),
                "invalid inspection path"
            );
            let repo = saved.workspace.join(&repository.path);
            if !repo.join(".git").exists() {
                continue;
            }
            ensure!(
                std::fs::canonicalize(&repo)?.starts_with(&workspace),
                "inspection repository escaped workspace"
            );
            let names = ["start", "end", "stat"].into_iter().flat_map(|endpoint| {
                [
                    endpoint_ref(
                        &saved.workspace,
                        &saved.session_id,
                        &repository.path,
                        endpoint,
                    ),
                    legacy_endpoint_ref(&saved.workspace, &saved.session_id, endpoint),
                ]
            });
            for name in names {
                let mut command = Command::new("git");
                for (name, _) in std::env::vars_os() {
                    if name.to_string_lossy().starts_with("GIT_") {
                        command.env_remove(name);
                    }
                }
                let output = git_output(
                    command
                        .args([
                            "-c",
                            "core.hooksPath=/dev/null",
                            "-c",
                            "core.fsmonitor=false",
                            "-C",
                        ])
                        .arg(&repo)
                        .args(["update-ref", "-d", &name]),
                    None,
                )
                .context("remove inspection ref")?;
                ensure!(output.status.success(), "remove inspection ref failed");
            }
        }
        Ok(())
    })
    .await?
}

/// Remove only obsolete inspection artifacts; never read their content or lock
/// them. Do not follow symlinks into unrelated user directories.
pub fn cleanup_legacy(workspace: &Path, session_id: &str) -> Result<()> {
    let root = match cap_std::fs::Dir::open_ambient_dir(workspace, cap_std::ambient_authority()) {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let directory = match root.open_dir(".ah/session-git") {
        Ok(dir) => dir,
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    for extension in ["json", "lock", "owner"] {
        match directory.remove_file(format!("{}.{extension}", key(session_id))) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let _ = root.remove_dir(".ah/session-git");
    let _ = root.remove_dir(".ah");
    Ok(())
}

/// Run Git with a bounded wait and file-backed output, so large batches cannot
/// deadlock on full pipes. A killed child is always reaped before returning.
pub fn git_output(
    command: &mut Command,
    destination: Option<&std::fs::File>,
) -> Result<std::process::Output> {
    use std::io::{Read, Seek};
    use std::process::Stdio;
    use wait_timeout::ChildExt;
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    command.stdout(Stdio::from(destination.unwrap_or(&stdout).try_clone()?));
    command.stderr(Stdio::from(stderr.try_clone()?));
    let mut child = command.spawn()?;
    let status = match child.wait_timeout(std::time::Duration::from_secs(30))? {
        Some(status) => status,
        None => {
            child.kill()?;
            child.wait()?;
            anyhow::bail!("Git inspection timed out");
        }
    };
    stdout.rewind()?;
    stderr.rewind()?;
    let mut out = Vec::new();
    let mut err = Vec::new();
    if destination.is_none() {
        stdout.read_to_end(&mut out)?;
    }
    stderr.read_to_end(&mut err)?;
    Ok(std::process::Output {
        status,
        stdout: out,
        stderr: err,
    })
}
