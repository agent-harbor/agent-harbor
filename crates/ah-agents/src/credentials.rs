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
///
/// `dst_base` is an Agent Harbor-managed home, which the agent itself can
/// write: each file is written there through [`crate::managed_home_files`],
/// which refuses a symbolic link on the way or at the file (the copy fails
/// with an error naming it, and nothing is written behind the link). A link
/// left there would otherwise have the operator's credentials copied over —
/// or next to — whatever file it names. `files` are plain paths relative to
/// both bases.
pub async fn copy_files(files: &[PathBuf], src_base: &Path, dst_base: &Path) -> AgentResult<()> {
    for file in files {
        let src_path = src_base.join(file);
        let dst_path = dst_base.join(file);

        if src_path.exists() {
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
            // silently discarding the configuration. Nothing is written in
            // that case, so the link is not followed for a write either.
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

            let contents = fs::read(&src_path).await.map_err(|e| {
                AgentError::CredentialCopyFailed(format!("Failed to read {:?}: {}", src_path, e))
            })?;
            crate::managed_home_files::write(dst_base, file, &contents).map_err(|e| {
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    async fn a_destination_that_links_back_to_the_source_is_not_copied_over() {
        let temp = TempDir::new().unwrap();
        let src = temp.path().join("src");
        let dst = temp.path().join("dst");
        let files = vec![PathBuf::from(".copilot/config.json")];

        fs::create_dir_all(src.join(".copilot")).await.unwrap();
        write(src.join(".copilot/config.json"), r#"{"theme":"dark"}"#).unwrap();

        // The agent's migration, reproduced: the destination becomes a link to
        // the source.
        fs::create_dir_all(dst.join(".copilot")).await.unwrap();
        #[cfg(unix)]
        tokio::fs::symlink(
            src.join(".copilot/config.json"),
            dst.join(".copilot/config.json"),
        )
        .await
        .unwrap();
        #[cfg(windows)]
        tokio::fs::symlink_file(
            src.join(".copilot/config.json"),
            dst.join(".copilot/config.json"),
        )
        .await
        .unwrap();

        copy_files(&files, &src, &dst)
            .await
            .expect("copying a file onto itself must succeed");

        assert_eq!(
            fs::read_to_string(src.join(".copilot/config.json")).await.unwrap(),
            r#"{"theme":"dark"}"#,
            "the file must survive the copy that had nothing to do"
        );
    }

    /// A destination the managed home's agent replaced with a link to a file
    /// elsewhere — one that exists, or one that does not — or a directory on
    /// the way it made a link, is refused: the operator's credentials are
    /// neither copied over the file the link names nor next to it.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_destination_planted_as_a_link_elsewhere_is_refused() {
        const OUTSIDE: &str = "the operator's other file\n";
        for planted in ["at the file", "at a missing file", "at the directory"] {
            let temp = TempDir::new().unwrap();
            let src = temp.path().join("src");
            let dst = temp.path().join("dst");
            let outside = temp.path().join("outside");
            std::fs::create_dir_all(src.join(".agent")).unwrap();
            write(src.join(".agent/creds.json"), "secret").unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            write(outside.join("creds.json"), OUTSIDE).unwrap();
            if planted == "at the directory" {
                std::fs::create_dir_all(&dst).unwrap();
                std::os::unix::fs::symlink(&outside, dst.join(".agent")).unwrap();
            } else {
                std::fs::create_dir_all(dst.join(".agent")).unwrap();
                let target = if planted == "at the file" {
                    outside.join("creds.json")
                } else {
                    outside.join("stolen.json")
                };
                std::os::unix::fs::symlink(target, dst.join(".agent/creds.json")).unwrap();
            }

            let error = copy_files(&[PathBuf::from(".agent/creds.json")], &src, &dst)
                .await
                .expect_err("a planted link must be refused");
            assert!(
                error.to_string().contains("is a symbolic link"),
                "link {planted}: {error}"
            );
            assert_eq!(
                std::fs::read_to_string(outside.join("creds.json")).unwrap(),
                OUTSIDE,
                "link {planted}"
            );
            let beside: Vec<_> = std::fs::read_dir(&outside)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(beside, ["creds.json"], "link {planted}: nothing created");
        }
    }

    /// Verifies directory copied recursively including subdirectories.
    #[tokio::test]
    #[serial_test::parallel(env)]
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
