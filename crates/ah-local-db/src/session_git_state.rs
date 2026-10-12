// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Workspace-owned Git inspection state. Kept below the database layer so all
//! session deletion paths (CLI and REST) can release private refs.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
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

pub fn directory(workspace: &Path) -> PathBuf {
    workspace.join(".ah/session-git")
}

pub fn manifest_path(workspace: &Path, session_id: &str) -> PathBuf {
    directory(workspace).join(format!("{}.json", key(session_id)))
}

#[derive(Deserialize)]
struct Manifest {
    workspace: PathBuf,
    session_id: String,
    repositories: Vec<Repository>,
}
#[derive(Deserialize)]
struct Repository {
    path: PathBuf,
}

/// List recorded session IDs. The caller must check the authoritative database
/// before removing an orphan; scoped query absence is not proof of deletion.
pub fn sessions(workspace: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(directory(workspace)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            let saved: Manifest = serde_json::from_slice(&fs::read(path)?)?;
            ids.push(saved.session_id);
        }
    }
    Ok(ids)
}

/// Remove refs before the manifest so a failed deletion remains retryable.
pub fn remove(workspace: &Path, session_id: &str) -> Result<()> {
    let path = manifest_path(workspace, session_id);
    if !path.exists() {
        return Ok(());
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    let saved: Manifest = serde_json::from_slice(&bytes)?;
    ensure!(
        saved.session_id == session_id,
        "inspection session mismatch"
    );
    let workspace = fs::canonicalize(workspace)?;
    ensure!(
        fs::canonicalize(&saved.workspace)? == workspace,
        "inspection workspace mismatch"
    );
    // Capture used the recorded spelling (dunce normalizes Windows prefixes).
    // Re-canonicalizing it with std::fs must not change the retained namespace.
    let retained_key = ref_key(&saved.workspace, session_id);
    for repository in saved.repositories {
        ensure!(
            repository.path.components().all(|c| matches!(c, Component::Normal(_))),
            "invalid inspection repository path"
        );
        let repo = workspace.join(repository.path);
        if !repo.join(".git").exists() {
            continue;
        }
        ensure!(
            fs::canonicalize(&repo)?.starts_with(&workspace),
            "inspection repository escaped workspace"
        );
        for endpoint in ["start", "end"] {
            let mut command = Command::new("git");
            for name in [
                "GIT_DIR",
                "GIT_COMMON_DIR",
                "GIT_WORK_TREE",
                "GIT_NAMESPACE",
                "GIT_OBJECT_DIRECTORY",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_INDEX_FILE",
                "GIT_QUARANTINE_PATH",
            ] {
                command.env_remove(name);
            }
            let output = command
                .args([
                    "-c",
                    "core.hooksPath=/dev/null",
                    "-c",
                    "core.fsmonitor=false",
                    "-C",
                ])
                .arg(&repo)
                .args([
                    "update-ref",
                    "-d",
                    &format!("refs/ah/session-git/{retained_key}/{endpoint}"),
                ])
                .output()
                .context("remove inspection ref")?;
            ensure!(
                output.status.success(),
                "remove inspection ref: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
    match fs::remove_file(path.with_extension("owner")) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    fs::remove_file(path)?;
    // Lock files are intentionally stable: unlinking a held lock allows another
    // process to create a different inode and bypass mutual exclusion.
    Ok(())
}

/// Associate an existing launch capture with its durable tenant before reaping.
/// The sidecar avoids rewriting the manifest while another process settles it.
pub fn register_owner(
    workspace: &Path,
    session_id: &str,
    tenant: &crate::TenantContext,
) -> Result<()> {
    use std::io::Write;
    let path = manifest_path(workspace, session_id);
    if !path.exists() {
        return Ok(());
    }
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    fs2::FileExt::lock_exclusive(&lock)?;
    if !path.exists() {
        return Ok(());
    }
    let owner = path.with_extension("owner");
    match fs::OpenOptions::new().write(true).create_new(true).open(&owner) {
        Ok(mut file) => file.write_all(tenant.org_id().as_str().as_bytes())?,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            ensure!(
                fs::read_to_string(owner)? == tenant.org_id().as_str(),
                "inspection owner mismatch"
            );
        }
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

/// Reap abandoned captures when a workspace next registers a session. Owned
/// captures are checked only in their tenant scope; PostgreSQL RLS absence is
/// never used to decide the fate of an unowned or another tenant's capture.
pub async fn reap(
    pool: &sqlx::AnyPool,
    workspace: &Path,
    tenant: &crate::TenantContext,
) -> Result<()> {
    let postgres = crate::db_time::backend_is_postgres(pool).await?;
    for session_id in sessions(workspace)? {
        let path = manifest_path(workspace, &session_id);
        // Capture precedes row insertion. Give unfinished registration an hour
        // before treating database absence as an orphan.
        let age = fs::metadata(&path)?.modified()?.elapsed().unwrap_or_default();
        if age < std::time::Duration::from_secs(3600) {
            continue;
        }
        let missing = match fs::read_to_string(path.with_extension("owner")) {
            Ok(owner) if owner == tenant.org_id().as_str() => {
                crate::models::SessionStore::new(pool, tenant)
                    .existing_ids(std::slice::from_ref(&session_id))
                    .await?
                    .is_empty()
            }
            Ok(_) => false,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                !postgres
                    && crate::models::SessionStore::tenant_id_for_session(pool, &session_id)
                        .await?
                        .is_none()
            }
            Err(error) => return Err(error.into()),
        };
        if missing {
            remove(workspace, &session_id)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    // Real filesystem and Git refs; no persistence or Git adapter is mocked.
    use super::*;
    use std::io::Write;

    #[test]
    fn session_git_cleanup_uses_recorded_workspace_ref_key() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let log = tempfile::NamedTempFile::new()?.keep()?.1;
        let run = |args: &[&str]| -> Result<String> {
            let output = Command::new("git").arg("-C").arg(temp.path()).args(args).output()?;
            writeln!(
                fs::OpenOptions::new().append(true).open(&log)?,
                "{args:?}: {output:?}"
            )?;
            ensure!(
                output.status.success(),
                "Git failed; log {} ({} bytes)",
                log.display(),
                fs::metadata(&log)?.len()
            );
            Ok(String::from_utf8(output.stdout)?.trim().to_owned())
        };
        run(&["init", "-q"])?;
        // Model differing canonical path spellings, such as dunce's Windows
        // path versus std::fs's extended-length prefix. Both resolve here.
        fs::create_dir(temp.path().join("child"))?;
        let recorded = temp.path().join("child/..");
        let session = "namespace-normalization";
        let tree = run(&["mktree"])?;
        let retained = format!("refs/ah/session-git/{}/start", ref_key(&recorded, session));
        run(&["update-ref", &retained, &tree])?;
        fs::create_dir_all(directory(temp.path()))?;
        fs::write(
            manifest_path(temp.path(), session),
            serde_json::to_vec(&serde_json::json!({
                "workspace": recorded, "session_id": session, "repositories": [{"path": ""}]
            }))?,
        )?;
        remove(temp.path(), session)?;
        assert!(
            run(&["for-each-ref", &retained])?.is_empty(),
            "retained ref leaked; log {} ({} bytes)",
            log.display(),
            fs::metadata(&log)?.len()
        );
        Ok(())
    }
}
