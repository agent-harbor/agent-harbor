// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1 Layer-1 unit tests for the deploy step.
//!
//! These prove the upload/skip decision logic without any real SSH, using a
//! small in-test `RemoteExecutor` that models a real remote filesystem:
//! `sha256sum <path>` reflects exactly what `copy_to` has written, and the
//! `chmod` is a no-op. With that fidelity we can assert that:
//!
//!   * a first deploy uploads (remote absent) and verifies the checksum, and
//!   * a second deploy of the *same* binary skips the upload (checksum match),
//!
//! which is precisely the `remote_deploy_uploads_and_checksum_matches`
//! behavior at the lowest layer. The Layer-2 loopback test repeats it over real
//! `scp` + `sha256sum`.
//!
//! @tag ah-remote-session ssh-remote-sessions m1 deploy layer1
//! @spec specs/Public/SSH-Remote-Sessions.md

use ah_remote_exec::{ExecOutput, RemoteExecError, RemoteExecutor, Result};
use ah_remote_session::deploy::{DeployOutcome, deploy_daemon, sha256_bytes, sha256_file};
use async_trait::async_trait;
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// A `RemoteExecutor` that models a remote filesystem so `sha256sum` reflects
/// what `copy_to` wrote. Only the commands the deploy step issues are handled.
#[derive(Default)]
struct FsModelExecutor {
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    uploads: Arc<AtomicUsize>,
    chmods: Arc<AtomicUsize>,
}

#[async_trait]
impl RemoteExecutor for FsModelExecutor {
    async fn exec(&self, command: &str, _timeout: Duration) -> Result<ExecOutput> {
        // sha256sum '<path>' 2>/dev/null || true
        if let Some(rest) = command.strip_prefix("sha256sum '") {
            let path = rest.split('\'').next().unwrap_or("");
            let files = self.files.lock().unwrap();
            return Ok(match files.get(path) {
                Some(bytes) => ExecOutput::success(
                    format!("{}  {path}\n", sha256_bytes(bytes)),
                    Duration::ZERO,
                ),
                None => ExecOutput::success(String::new(), Duration::ZERO),
            });
        }
        if command.starts_with("chmod 0755 '") {
            self.chmods.fetch_add(1, Ordering::SeqCst);
            return Ok(ExecOutput::success(String::new(), Duration::ZERO));
        }
        Err(RemoteExecError::Other(anyhow::anyhow!(
            "unexpected command: {command}"
        )))
    }

    async fn copy_to(&self, local: &Path, remote: &str) -> Result<()> {
        let bytes = std::fs::read(local)
            .map_err(|e| RemoteExecError::Other(anyhow::anyhow!("read local: {e}")))?;
        self.files.lock().unwrap().insert(remote.to_string(), bytes);
        self.uploads.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn copy_from(&self, _remote: &str, _local: &Path) -> Result<()> {
        unreachable!("deploy never copies from remote")
    }

    async fn is_reachable(&self, _timeout: Duration) -> Result<bool> {
        Ok(true)
    }

    fn host(&self) -> &str {
        "model"
    }
    fn username(&self) -> &str {
        "model"
    }
}

/// A first deploy uploads and verifies the checksum; a second deploy of the
/// unchanged binary skips re-upload because the remote checksum already matches.
///
/// @tag ah-remote-session ssh-remote-sessions m1 deploy layer1
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn remote_deploy_uploads_then_skips_on_match() {
    let mut tmp = tempfile::NamedTempFile::new().unwrap();
    tmp.write_all(b"daemon-binary-v1").unwrap();
    let local = tmp.path().to_path_buf();
    let local_hash = sha256_file(&local).unwrap();
    let remote_path = "/tmp/scratch/ah-remote-session-daemon";

    let exec = FsModelExecutor::default();

    // First deploy: remote absent -> upload + checksum verify.
    let first = deploy_daemon(&exec, &local, remote_path).await.expect("first deploy");
    assert_eq!(first, DeployOutcome::Uploaded);
    assert_eq!(exec.uploads.load(Ordering::SeqCst), 1, "one upload");
    assert_eq!(exec.chmods.load(Ordering::SeqCst), 1, "chmod after upload");

    // The remote now holds the byte-identical binary with the local hash.
    {
        let files = exec.files.lock().unwrap();
        assert_eq!(sha256_bytes(files.get(remote_path).unwrap()), local_hash);
    }

    // Second deploy of the unchanged binary: skip.
    let second = deploy_daemon(&exec, &local, remote_path).await.expect("second deploy");
    assert_eq!(second, DeployOutcome::SkippedUpToDate);
    assert_eq!(
        exec.uploads.load(Ordering::SeqCst),
        1,
        "no second upload on unchanged binary"
    );
}

/// A changed binary triggers a re-upload (checksum differs).
///
/// @tag ah-remote-session ssh-remote-sessions m1 deploy layer1
/// @spec specs/Public/SSH-Remote-Sessions.md
#[tokio::test]
async fn remote_deploy_reuploads_on_change() {
    let remote_path = "/tmp/scratch/ah-remote-session-daemon";
    let exec = FsModelExecutor::default();

    let mut v1 = tempfile::NamedTempFile::new().unwrap();
    v1.write_all(b"daemon-binary-v1").unwrap();
    assert_eq!(
        deploy_daemon(&exec, v1.path(), remote_path).await.unwrap(),
        DeployOutcome::Uploaded
    );

    let mut v2 = tempfile::NamedTempFile::new().unwrap();
    v2.write_all(b"daemon-binary-v2-changed").unwrap();
    assert_eq!(
        deploy_daemon(&exec, v2.path(), remote_path).await.unwrap(),
        DeployOutcome::Uploaded
    );
    assert_eq!(
        exec.uploads.load(Ordering::SeqCst),
        2,
        "changed binary re-uploads"
    );
}
