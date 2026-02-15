// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exec-based identity provider.
//!
//! Executes an external command to obtain PEM-encoded TLS materials. The command
//! writes the certificate chain, private key, and optional CA certificates to
//! stdout as PEM blocks. This is useful for integrating with custom PKI
//! tooling (step-ca, cfssl, Vault wrappers, etc.).
//!
//! # Expected Output Format
//!
//! The command must emit PEM blocks in the following order:
//!
//! 1. One or more `-----BEGIN CERTIFICATE-----` blocks (leaf + intermediates)
//! 2. A single private key block (`PRIVATE KEY`, `RSA PRIVATE KEY`, or
//!    `EC PRIVATE KEY`)
//! 3. Zero or more `-----BEGIN CERTIFICATE-----` blocks representing CA roots
//!
//! The ordering is used to distinguish the client certificate chain from
//! CA roots. If no CA blocks are present after the key, the CA store is left
//! empty and the caller must provide trust anchors separately.
//!
//! # Security Notes
//!
//! - The command output is treated as sensitive. Avoid logging stdout.
//! - The provider enforces `PeerPolicy::SanAllowlist` for peer validation.
//! - The command is executed with a configurable timeout to avoid hangs.
//!
//! # References
//!
//! - RFC 7468 (PEM): <https://www.rfc-editor.org/rfc/rfc7468>

use crate::{IdentityProvider, PeerPolicy, TlsMaterials, make_polling_watch_stream};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_core::Stream;
use rustls::RootCertStore;
use rustls::pki_types::PrivateKeyDer;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tracing::{debug, info, warn};

/// Default refresh interval for polling exec output.
pub const DEFAULT_EXEC_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// Default timeout for exec command execution.
pub const DEFAULT_EXEC_TIMEOUT: Duration = Duration::from_secs(5);

/// Identity provider that executes an external command to obtain TLS materials.
pub struct ExecIdentityProvider {
    command: PathBuf,
    args: Vec<String>,
    refresh_interval: Duration,
    timeout: Duration,
    peer_policy: PeerPolicy,
}

impl ExecIdentityProvider {
    /// Create a new exec-based identity provider.
    ///
    /// # Arguments
    ///
    /// * `command` - Path to the executable to run.
    /// * `args` - Arguments to pass to the command.
    /// * `refresh_interval` - How often to poll for updates in `watch()`.
    /// * `timeout` - Maximum time allowed for the command to run.
    /// * `peer_policy` - Peer validation policy (must be SanAllowlist).
    pub fn new(
        command: impl Into<PathBuf>,
        args: Vec<String>,
        refresh_interval: Duration,
        timeout: Duration,
        peer_policy: PeerPolicy,
    ) -> Self {
        Self {
            command: command.into(),
            args,
            refresh_interval,
            timeout,
            peer_policy,
        }
    }

    /// Parse PEM blocks from the exec command's stdout into `TlsMaterials`.
    fn parse_pem_output(&self, stdout: &[u8]) -> Result<TlsMaterials> {
        if stdout.is_empty() {
            bail!("exec command returned empty stdout (expected PEM blocks)");
        }

        let mut cursor = std::io::Cursor::new(stdout);
        let mut cert_chain = Vec::new();
        let mut ca_certs = Vec::new();
        let mut key: Option<PrivateKeyDer<'static>> = None;
        let mut seen_key = false;

        loop {
            let item = rustls_pemfile::read_one(&mut cursor)
                .context("failed to parse PEM blocks from exec stdout")?;
            let Some(item) = item else {
                break;
            };

            match item {
                rustls_pemfile::Item::X509Certificate(cert) => {
                    if seen_key {
                        ca_certs.push(cert);
                    } else {
                        cert_chain.push(cert);
                    }
                }
                rustls_pemfile::Item::Pkcs1Key(key_der) => {
                    if key.is_some() {
                        bail!("exec output contained multiple private keys");
                    }
                    if cert_chain.is_empty() {
                        bail!("exec output listed a private key before any certificates");
                    }
                    key = Some(PrivateKeyDer::from(key_der));
                    seen_key = true;
                }
                rustls_pemfile::Item::Pkcs8Key(key_der) => {
                    if key.is_some() {
                        bail!("exec output contained multiple private keys");
                    }
                    if cert_chain.is_empty() {
                        bail!("exec output listed a private key before any certificates");
                    }
                    key = Some(PrivateKeyDer::from(key_der));
                    seen_key = true;
                }
                rustls_pemfile::Item::Sec1Key(key_der) => {
                    if key.is_some() {
                        bail!("exec output contained multiple private keys");
                    }
                    if cert_chain.is_empty() {
                        bail!("exec output listed a private key before any certificates");
                    }
                    key = Some(PrivateKeyDer::from(key_der));
                    seen_key = true;
                }
                other => {
                    bail!("unsupported PEM block in exec output: {:?}", other);
                }
            }
        }

        if cert_chain.is_empty() {
            bail!("exec output contained no certificates before the private key");
        }
        let key = key.ok_or_else(|| anyhow::anyhow!("exec output contained no private key"))?;

        let mut ca_roots = RootCertStore::empty();
        if ca_certs.is_empty() {
            debug!(
                provider = "exec",
                "no CA certificates found after private key; returning empty root store"
            );
        } else {
            let mut added = 0;
            for cert in &ca_certs {
                match ca_roots.add(cert.clone()) {
                    Ok(_) => added += 1,
                    Err(e) => {
                        warn!(
                            provider = "exec",
                            error = %e,
                            "failed to add CA certificate to root store (skipping)"
                        );
                    }
                }
            }
            if added == 0 {
                bail!(
                    "none of the {} CA certificates could be added to the root store",
                    ca_certs.len()
                );
            }
        }

        Ok(TlsMaterials {
            cert_chain,
            key,
            ca_roots,
            peer_policy: self.peer_policy.clone(),
        })
    }

    async fn run_command(&self) -> Result<std::process::Output> {
        let mut cmd = tokio::process::Command::new(&self.command);
        cmd.args(&self.args).stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn exec command: {}", self.command.display()))?;

        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow::anyhow!("failed to capture exec stdout"))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow::anyhow!("failed to capture exec stderr"))?;

        let stdout_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            stdout.read_to_end(&mut buf).await.context("failed to read exec stdout")?;
            Ok::<Vec<u8>, anyhow::Error>(buf)
        });
        let stderr_task = tokio::spawn(async move {
            let mut buf = Vec::new();
            stderr.read_to_end(&mut buf).await.context("failed to read exec stderr")?;
            Ok::<Vec<u8>, anyhow::Error>(buf)
        });

        let status = match tokio::time::timeout(self.timeout, child.wait()).await {
            Ok(status) => status.context("failed to wait for exec command")?,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                stdout_task.abort();
                stderr_task.abort();
                bail!(
                    "exec command timed out after {:?}: {}",
                    self.timeout,
                    self.command.display()
                );
            }
        };

        let stdout = stdout_task.await.context("failed to join stdout reader task")??;
        let stderr = stderr_task.await.context("failed to join stderr reader task")??;

        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }
}

#[async_trait]
impl IdentityProvider for ExecIdentityProvider {
    async fn load(&self) -> Result<TlsMaterials> {
        if !matches!(self.peer_policy, PeerPolicy::SanAllowlist { .. }) {
            bail!("exec identity provider requires PeerPolicy::SanAllowlist");
        }

        info!(
            provider = "exec",
            command = %self.command.display(),
            args = ?self.args,
            timeout = ?self.timeout,
            "executing command to load TLS materials"
        );

        let output = self.run_command().await?;
        if !output.status.success() {
            let code = output
                .status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string());
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!("exec command failed (exit={code}): {}", stderr.trim());
        }

        let materials = self.parse_pem_output(&output.stdout)?;

        info!(
            provider = "exec",
            cert_count = materials.cert_chain.len(),
            ca_count = materials.ca_roots.len(),
            "TLS materials loaded successfully"
        );

        Ok(materials)
    }

    fn name(&self) -> &str {
        "exec"
    }

    fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
        make_polling_watch_stream(self, self.refresh_interval)
    }
}
