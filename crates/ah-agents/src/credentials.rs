// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/// Cross-platform credential management for AI agents
use crate::traits::{AgentError, AgentResult};
use std::path::{Path, PathBuf};
use tokio::fs;
use tracing::{debug, warn};

/// Copy files from source to destination, preserving directory structure
///
/// This is a helper function for copying credential files and configurations
/// from the user's home directory to a custom agent HOME directory.
pub async fn copy_files(files: &[PathBuf], src_base: &Path, dst_base: &Path) -> AgentResult<()> {
    for file in files {
        let src_path = src_base.join(file);
        let dst_path = dst_base.join(file);

        if src_path.exists() {
            // Create parent directory if needed
            if let Some(parent) = dst_path.parent() {
                fs::create_dir_all(parent).await.map_err(|e| {
                    AgentError::CredentialCopyFailed(format!(
                        "Failed to create directory {:?}: {}",
                        parent, e
                    ))
                })?;
            }

            // Copying a file onto itself is not a copy, and must not be an
            // error.
            //
            // The destination genuinely can BE the source. GitHub Copilot CLI
            // 1.0.80 performs an XDG migration on start-up: it MOVES
            // `config.json` out of the session HOME the launcher gave it and
            // leaves a symlink behind, so from the second launch onward the
            // destination this function writes is a link back to the file it is
            // reading. Windows refuses that with `os error 32` ("The process
            // cannot access the file because it is being used by another
            // process") and takes the whole session down before the agent
            // starts — every `ah copilot` session after the first one in a
            // given `AH_HOME` failed this way. POSIX is worse rather than
            // better: `copy` there SUCCEEDS and truncates the file to nothing,
            // silently discarding the configuration.
            let same_file = match (
                std::fs::canonicalize(&src_path),
                std::fs::canonicalize(&dst_path),
            ) {
                (Ok(src), Ok(dst)) => src == dst,
                _ => false,
            };
            if same_file {
                debug!(
                    "Skipped copying {:?}: the destination {:?} already resolves to it",
                    src_path, dst_path
                );
                continue;
            }

            // Copy the file
            fs::copy(&src_path, &dst_path).await.map_err(|e| {
                AgentError::CredentialCopyFailed(format!(
                    "Failed to copy {:?} to {:?}: {}",
                    src_path, dst_path, e
                ))
            })?;

            debug!("Copied {:?} to {:?}", src_path, dst_path);
        } else {
            warn!("Credential file {:?} does not exist, skipping", src_path);
        }
    }

    Ok(())
}

/// Create symlinks from destination to source, preserving directory structure.
///
/// This is used on Linux for credential files so that token refreshes performed
/// by the agent in its session HOME are written through to the real HOME via the
/// symlink. This avoids stale OAuth tokens between agent tasks.
///
/// If a destination file already exists (e.g. from a previous session), it is
/// removed before creating the symlink. If symlink creation fails for any file,
/// the error is returned immediately — callers should fall back to [`copy_files`].
pub async fn symlink_files(files: &[PathBuf], src_base: &Path, dst_base: &Path) -> AgentResult<()> {
    for file in files {
        let src_path = src_base.join(file);
        let dst_path = dst_base.join(file);

        if src_path.exists() {
            // Create parent directory if needed.
            if let Some(parent) = dst_path.parent() {
                fs::create_dir_all(parent).await.map_err(|e| {
                    AgentError::CredentialCopyFailed(format!(
                        "Failed to create directory {:?}: {}",
                        parent, e
                    ))
                })?;
            }

            // Remove any existing file/symlink at the destination so we can
            // create a fresh symlink without "file exists" errors. We check
            // symlink_metadata (sync) to detect dangling symlinks that
            // dst_path.exists() would miss.
            if dst_path.exists() || std::fs::symlink_metadata(&dst_path).is_ok() {
                let _ = fs::remove_file(&dst_path).await;
            }

            // Create a symlink: dst_path → src_path.
            // We use the absolute src_path so the symlink works regardless of
            // the current working directory.
            #[cfg(unix)]
            let symlink_result = tokio::fs::symlink(&src_path, &dst_path).await;
            #[cfg(windows)]
            let symlink_result = tokio::fs::symlink_file(&src_path, &dst_path).await;
            symlink_result.map_err(|e| {
                AgentError::CredentialCopyFailed(format!(
                    "Failed to symlink {:?} → {:?}: {}",
                    dst_path, src_path, e
                ))
            })?;

            debug!("Symlinked {:?} → {:?}", dst_path, src_path);
        } else {
            warn!(
                "Credential file {:?} does not exist, skipping symlink",
                src_path
            );
        }
    }

    Ok(())
}

/// Copy an entire directory recursively
pub async fn copy_directory(src: &Path, dst: &Path) -> AgentResult<()> {
    copy_directory_impl(src, dst).await
}

/// Internal recursive implementation
fn copy_directory_impl<'a>(
    src: &'a Path,
    dst: &'a Path,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = AgentResult<()>> + Send + 'a>> {
    Box::pin(async move {
        if !src.exists() {
            warn!("Source directory {:?} does not exist, skipping", src);
            return Ok(());
        }

        fs::create_dir_all(dst).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!(
                "Failed to create destination directory {:?}: {}",
                dst, e
            ))
        })?;

        let mut entries = fs::read_dir(src).await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to read directory {:?}: {}", src, e))
        })?;

        while let Some(entry) = entries.next_entry().await.map_err(|e| {
            AgentError::CredentialCopyFailed(format!("Failed to read directory entry: {}", e))
        })? {
            let src_path = entry.path();
            let file_name = entry.file_name();
            let dst_path = dst.join(&file_name);

            let metadata = entry.metadata().await.map_err(|e| {
                AgentError::CredentialCopyFailed(format!(
                    "Failed to read metadata for {:?}: {}",
                    src_path, e
                ))
            })?;

            if metadata.is_dir() {
                copy_directory_impl(&src_path, &dst_path).await?;
            } else {
                fs::copy(&src_path, &dst_path).await.map_err(|e| {
                    AgentError::CredentialCopyFailed(format!(
                        "Failed to copy {:?} to {:?}: {}",
                        src_path, dst_path, e
                    ))
                })?;
                debug!("Copied {:?} to {:?}", src_path, dst_path);
            }
        }

        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::write;
    use tempfile::TempDir;

    /// Verifies files copied correctly preserving directory structure.
    #[tokio::test]
    async fn test_copy_files() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");

        fs::create_dir_all(src.join(".claude")).await.unwrap();
        write(src.join(".claude/config.json"), "{}").unwrap();

        let files = vec![PathBuf::from(".claude/config.json")];
        let result = copy_files(&files, &src, &dst).await;

        assert!(result.is_ok());
        assert!(dst.join(".claude/config.json").exists());
    }

    /// A destination that already resolves to the source is left alone.
    ///
    /// This is the shape GitHub Copilot CLI leaves behind: it migrates
    /// `config.json` out of the session HOME the launcher gave it and puts a
    /// symlink in its place, so the next launch's credential copy has a
    /// destination that IS the source. Copying it must not fail (Windows
    /// refuses with `os error 32` and the session dies at launch) and must not
    /// truncate the file (POSIX `copy` onto the same path does exactly that).
    #[tokio::test]
    async fn a_destination_that_links_back_to_the_source_is_not_copied_over() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");
        let files = vec![PathBuf::from(".copilot/config.json")];

        fs::create_dir_all(src.join(".copilot")).await.unwrap();
        write(src.join(".copilot/config.json"), r#"{"theme":"dark"}"#).unwrap();

        // The agent's migration, reproduced: the destination becomes a link to
        // the source.
        symlink_files(&files, &src, &dst).await.unwrap();

        copy_files(&files, &src, &dst)
            .await
            .expect("copying a file onto itself must succeed");

        assert_eq!(
            fs::read_to_string(src.join(".copilot/config.json")).await.unwrap(),
            r#"{"theme":"dark"}"#,
            "the file must survive the copy that had nothing to do"
        );
    }

    /// Verifies symlinks are created pointing to source files.
    #[tokio::test]
    async fn test_symlink_files_creates_symlinks() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");

        fs::create_dir_all(src.join(".claude")).await.unwrap();
        write(src.join(".claude/creds.json"), r#"{"token":"abc"}"#).unwrap();

        let files = vec![PathBuf::from(".claude/creds.json")];
        let result = symlink_files(&files, &src, &dst).await;
        assert!(result.is_ok());

        let dst_file = dst.join(".claude/creds.json");
        // The destination should be a symlink.
        let meta = fs::symlink_metadata(&dst_file).await.unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "destination must be a symlink"
        );

        // Reading through the symlink should return the source content.
        let content = fs::read_to_string(&dst_file).await.unwrap();
        assert_eq!(content, r#"{"token":"abc"}"#);

        // Writing through the symlink should update the source.
        fs::write(&dst_file, r#"{"token":"refreshed"}"#).await.unwrap();
        let src_content = fs::read_to_string(src.join(".claude/creds.json")).await.unwrap();
        assert_eq!(src_content, r#"{"token":"refreshed"}"#);
    }

    /// Symlink creation replaces existing files at the destination.
    #[tokio::test]
    async fn test_symlink_files_replaces_existing() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");

        fs::create_dir_all(src.join(".claude")).await.unwrap();
        write(src.join(".claude/creds.json"), "new-content").unwrap();

        // Pre-create a regular file at the destination (simulating stale copy).
        fs::create_dir_all(dst.join(".claude")).await.unwrap();
        write(dst.join(".claude/creds.json"), "old-content").unwrap();

        let files = vec![PathBuf::from(".claude/creds.json")];
        let result = symlink_files(&files, &src, &dst).await;
        assert!(result.is_ok());

        let meta = fs::symlink_metadata(dst.join(".claude/creds.json")).await.unwrap();
        assert!(
            meta.file_type().is_symlink(),
            "should replace file with symlink"
        );
    }

    /// Symlink skips files that don't exist in source (with warning).
    #[tokio::test]
    async fn test_symlink_files_skips_missing() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");
        fs::create_dir_all(&src).await.unwrap();

        let files = vec![PathBuf::from("nonexistent.json")];
        let result = symlink_files(&files, &src, &dst).await;
        assert!(result.is_ok());
        assert!(!dst.join("nonexistent.json").exists());
    }

    /// Verifies directory copied recursively including subdirectories.
    #[tokio::test]
    async fn test_copy_directory() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");

        fs::create_dir_all(&src).await.unwrap();
        write(src.join("file1.txt"), "content").unwrap();

        let subdir = src.join("subdir");
        fs::create_dir_all(&subdir).await.unwrap();
        write(subdir.join("file2.txt"), "content2").unwrap();

        let result = copy_directory(&src, &dst).await;

        assert!(result.is_ok());
        assert!(dst.join("file1.txt").exists());
        assert!(dst.join("subdir/file2.txt").exists());
    }
}
