// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Follower enrollment command for the unified CLI.
//!
//! Implements `ah agent enroll` which enrolls a follower with an access point
//! and maintains a persistent QUIC connection to receive RPC commands.
//!
//! # Identity Providers
//!
//! The command supports multiple identity providers for authentication:
//!
//! - **SPIFFE** (default): Uses SPIFFE Workload API for identity via a Unix domain socket.
//!   Provides zero-touch credential rotation through SPIRE.
//!
//! - **Files**: Uses PEM-encoded certificate and private key files.
//!   Suitable for static environments or testing.
//!
//! - **Vault**: Fetches certificates from HashiCorp Vault PKI engine.
//!   Provides dynamic credential issuance with automatic rotation.
//!
//! - **Exec**: Executes an external command to obtain credentials.
//!   Enables integration with custom identity providers.
//!
//! # Example
//!
//! ```bash
//! # Enroll with SPIFFE identity (default)
//! ah agent enroll \
//!     --remote-server https://ap.example.com \
//!     --identity spiffe \
//!     --spiffe-socket /run/spire/sockets/agent.sock \
//!     --expected-server-id spiffe://example.org/ah/serve
//!
//! # Enroll with file-based identity
//! ah agent enroll \
//!     --remote-server https://ap.example.com \
//!     --identity files \
//!     --cert-file /path/to/cert.pem \
//!     --key-file /path/to/key.pem
//! ```
//!
//! See the Multi-OS-Testing spec for full details:
//! `specs/Multi-OS-Testing.md`

use ah_config_types::fleetctl::{FleetCtlConfig, FleetFollowers, FollowerConfig};
use ah_connectivity::control_messages::{
    AuthzContext, ControlMessage, Goodbye, Hello, TunnelError, TunnelReady,
};
use ah_connectivity::{ClientIdentity, QuicClientParams, RealQuicBridge};
use ah_domain_types::{OperatingSystem, Tag, TransportMethod};
use ah_followerd::{FollowerRuntime, enroll, host_from_config, parse_tag};
use ah_identity_provider::PeerPolicy;
use ah_ssh_bridge::SshBridge;
use anyhow::{Context, Result, bail};
use clap::{Args, ValueEnum};
use config_core::merge;
use rustls::RootCertStore;
use rustls::pki_types::CertificateDer;
use serde::Deserialize;
use shell_words::split as shell_split;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::signal;
use tracing::{debug, error, info, warn};

/// Identity provider types for follower authentication.
///
/// Determines how the follower obtains its TLS client certificate
/// for mutual TLS authentication with the access point.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
#[value(rename_all = "lowercase")]
pub enum IdentityProvider {
    /// SPIFFE Workload API identity (default).
    ///
    /// Connects to a SPIRE agent via Unix domain socket to obtain
    /// X.509 SVIDs (SPIFFE Verifiable Identity Documents).
    #[default]
    Spiffe,

    /// File-based identity using PEM-encoded certificates.
    ///
    /// Reads certificate chain and private key from local files.
    /// Suitable for static environments or testing.
    Files,

    /// HashiCorp Vault PKI engine identity.
    ///
    /// Fetches certificates from Vault's PKI secrets engine.
    /// Supports automatic credential rotation.
    Vault,

    /// External command identity provider.
    ///
    /// Executes a command that outputs credentials in a defined format.
    /// Enables integration with custom identity systems.
    Exec,
}

impl std::fmt::Display for IdentityProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityProvider::Spiffe => write!(f, "spiffe"),
            IdentityProvider::Files => write!(f, "files"),
            IdentityProvider::Vault => write!(f, "vault"),
            IdentityProvider::Exec => write!(f, "exec"),
        }
    }
}

/// Arguments for `ah agent enroll`.
///
/// Enrolls this host as a follower with a remote access point and maintains
/// a persistent QUIC connection to receive and execute commands.
#[derive(Args, Clone, Debug)]
pub struct EnrollArgs {
    // =========================================================================
    // Connection Settings
    // =========================================================================
    /// Remote access point server URL (e.g., https://ap.example.com:4433).
    ///
    /// The follower will establish a persistent QUIC connection to this server.
    #[arg(long)]
    pub remote_server: String,

    /// Expected SPIFFE ID of the access point server for verification.
    ///
    /// If specified, the follower will verify that the server's certificate
    /// contains this SPIFFE ID in the SAN URI extension.
    #[arg(long)]
    pub expected_server_id: Option<String>,

    /// Connection timeout in seconds (default: 30).
    #[arg(long, default_value = "30")]
    pub connect_timeout: u64,

    /// Heartbeat interval in seconds (default: 30).
    ///
    /// How often to send heartbeat messages to maintain the connection.
    #[arg(long, default_value = "30")]
    pub heartbeat_interval: u64,

    // =========================================================================
    // Identity Provider Settings
    // =========================================================================
    /// Identity provider to use for authentication.
    ///
    /// Determines how the follower obtains its TLS client certificate.
    #[arg(long, value_enum, default_value = "spiffe")]
    pub identity: IdentityProvider,

    /// Path to SPIFFE Workload API socket (for --identity spiffe).
    ///
    /// The Unix domain socket path where the SPIRE agent is listening.
    #[arg(long)]
    pub spiffe_socket: Option<PathBuf>,

    /// Path to PEM-encoded certificate file (for --identity files).
    #[arg(long)]
    pub cert_file: Option<PathBuf>,

    /// Path to PEM-encoded private key file (for --identity files).
    #[arg(long)]
    pub key_file: Option<PathBuf>,

    /// Path to PEM-encoded CA certificate file for verifying the server.
    #[arg(long)]
    pub ca_file: Option<PathBuf>,

    /// Vault address for PKI engine (for --identity vault).
    #[arg(long)]
    pub vault_addr: Option<String>,

    /// Vault PKI role name (for --identity vault).
    #[arg(long)]
    pub vault_pki_role: Option<String>,

    /// Command to execute for credentials (for --identity exec).
    ///
    /// The command should output PEM blocks in order: cert chain, private key, CA roots.
    #[arg(long)]
    pub exec_command: Option<String>,

    // =========================================================================
    // Follower Identity Settings
    // =========================================================================
    /// Override follower name (defaults to hostname).
    #[arg(long)]
    pub name: Option<String>,

    /// Override follower OS (linux|macos|windows).
    #[arg(long, value_parser = parse_os)]
    pub os: Option<OperatingSystem>,

    /// Tags to attach to the follower (key=value).
    #[arg(long = "tag", value_parser = parse_tag)]
    pub tags: Vec<Tag>,

    /// Transport preference order.
    #[arg(long = "transport", value_parser = parse_transport)]
    pub transports: Vec<TransportMethod>,

    // =========================================================================
    // Fleet and Execution Settings
    // =========================================================================
    /// Fleet to enroll into (overrides config default).
    #[arg(long)]
    pub fleet: Option<String>,

    /// Enable real command execution instead of mock responses.
    ///
    /// When enabled, commands are executed directly on the local host using
    /// the appropriate shell (bash on Linux/macOS, PowerShell on Windows).
    /// By default, mock execution is used for testing.
    #[arg(long)]
    pub real_exec: bool,

    /// Toggle mock execution responses (deprecated, use --real-exec instead).
    #[arg(long)]
    pub mock_exec: Option<bool>,

    /// Force non-interactive mode.
    #[arg(long)]
    pub non_interactive: bool,

    // =========================================================================
    // Configuration Settings
    // =========================================================================
    /// Additional configuration file to load.
    #[arg(long)]
    pub config: Option<PathBuf>,

    /// Optional repo root to resolve repo-scoped configs.
    #[arg(long)]
    pub repo: Option<PathBuf>,
}

/// Parse operating system string into OperatingSystem enum.
fn parse_os(raw: &str) -> Result<OperatingSystem> {
    match raw.to_ascii_lowercase().as_str() {
        "linux" => Ok(OperatingSystem::Linux),
        "macos" | "darwin" | "osx" => Ok(OperatingSystem::Macos),
        "windows" | "win" => Ok(OperatingSystem::Windows),
        other => anyhow::bail!("unsupported os: {other}"),
    }
}

/// Parse transport method string into TransportMethod enum.
fn parse_transport(raw: &str) -> Result<TransportMethod> {
    match raw.to_ascii_lowercase().as_str() {
        "direct" => Ok(TransportMethod::Direct),
        "connect" => Ok(TransportMethod::Connect),
        "relay" => Ok(TransportMethod::Relay),
        other => anyhow::bail!("unsupported transport: {other}"),
    }
}

/// Root structure for loading fleet configuration.
#[derive(Debug, Deserialize)]
struct ConfigRoot {
    #[serde(default)]
    fleetctl: Option<FleetCtlConfig>,
    #[serde(default, rename = "fleet-followers")]
    fleet_followers: Vec<FleetFollowers>,
}

#[derive(Debug)]
struct LoadedIdentity {
    client_identity: Option<ClientIdentity>,
    ca_roots: Option<RootCertStore>,
    peer_policy: Option<PeerPolicy>,
}

impl EnrollArgs {
    /// Execute the enroll command.
    ///
    /// This establishes a persistent QUIC connection to the access point,
    /// sends enrollment information, and maintains the connection to receive
    /// and execute RPC commands.
    pub async fn run(&self) -> Result<()> {
        info!(
            component = "ah-cli",
            remote_server = %self.remote_server,
            identity = %self.identity,
            name = ?self.name,
            "starting follower enrollment"
        );

        // Validate identity provider configuration
        self.validate_identity_config()?;

        // Load configuration
        let cfg = self.load_config()?;
        let fleetctl = cfg.fleetctl.unwrap_or_default();

        // Determine execution mode
        let mock_exec = if self.real_exec {
            false
        } else if let Some(mock) = self.mock_exec {
            mock
        } else {
            fleetctl.mock_exec.unwrap_or(true)
        };

        let runtime = FollowerRuntime {
            mock_exec,
            non_interactive: self.non_interactive || fleetctl.non_interactive.unwrap_or(false),
        };

        // Resolve fleet name
        let fleet = self
            .fleet
            .clone()
            .or(fleetctl.default_fleet)
            .unwrap_or_else(|| "default".to_string());

        // Resolve follower configuration
        let follower_cfg =
            self.resolve_follower(&cfg.fleet_followers, &fleet)?.unwrap_or_else(|| {
                FollowerConfig {
                    name: self.name.clone().unwrap_or_else(|| format!("{fleet}-follower")),
                    os: self.os,
                    tags: self.tags.clone(),
                    transports: if self.transports.is_empty() {
                        TransportMethod::preference_order()
                    } else {
                        self.transports.clone()
                    },
                    workspace_dir: None,
                }
            });

        // Build host descriptor
        let host = host_from_config(&follower_cfg);

        // Create enrollment record
        // TODO(M5): In multi-tenant mode, extract org_id from enrollment token (JWT)
        // For now, use the default tenant for single-user mode compatibility.
        let org_id = ah_followerd::DEFAULT_TENANT_ID.to_string();
        let record = enroll(host.clone(), org_id.clone());

        info!(
            component = "ah-cli",
            fleet = %fleet,
            host = %host.name,
            org_id = %org_id,
            mock_exec = runtime.mock_exec,
            non_interactive = runtime.non_interactive,
            "enrollment record generated"
        );

        // Parse the remote server URL
        let server_url =
            url::Url::parse(&self.remote_server).context("failed to parse remote server URL")?;

        let server_host = server_url.host_str().context("remote server URL must have a host")?;

        let server_port = server_url.port().unwrap_or(4433);
        let server_addr = self
            .resolve_server_addr(server_host, server_port)
            .await
            .context("failed to resolve server address")?;

        // Load identity and establish QUIC connection
        let identity = self.load_identity(server_host).await?;
        let (mut ca_roots, has_identity_roots) = match identity.ca_roots {
            Some(roots) => (roots, true),
            None => (self.load_ca_roots()?, false),
        };
        if has_identity_roots {
            if let Some(ca_path) = &self.ca_file {
                self.merge_ca_roots(&mut ca_roots, ca_path)?;
            }
        }

        let mut params = QuicClientParams::new(server_host, ca_roots);
        if let Some(ref spiffe_id) = self.expected_server_id {
            params = params.with_expected_spiffe_id(spiffe_id);
        }
        if let Some(identity) = identity.client_identity {
            params = params.with_client_identity(identity);
        }
        if let Some(peer_policy) = identity.peer_policy {
            params = params.with_peer_policy(peer_policy);
        }

        // Create QUIC bridge with transport endpoints
        let endpoints = vec![(TransportMethod::Connect, server_addr)];
        let connect_timeout = Duration::from_secs(self.connect_timeout);

        let bridge = RealQuicBridge::new(endpoints, params, connect_timeout)
            .context("failed to create QUIC bridge")?;

        info!(
            component = "ah-cli",
            server = %server_addr,
            "QUIC bridge created, connecting to access point"
        );

        // Create SSH target for connection testing
        let target = ah_ssh_bridge::SshTarget {
            host: server_host.to_string(),
            port: server_port,
        };

        // Open session to test connectivity
        let session = bridge
            .open(&target, TransportMethod::Connect)
            .map_err(|e| anyhow::anyhow!("failed to connect to access point: {}", e.message))?;

        info!(
            component = "ah-cli",
            server = %server_addr,
            rtt_ms = ?session.rtt_estimate().map(|d| d.as_millis()),
            "connected to access point"
        );

        // Create authorization context for control messages
        let authz = AuthzContext::new(&org_id);

        // Build Hello message with executor capabilities
        let mut hello = Hello::new(&host.name, authz.clone())
            .with_label("os", format!("{:?}", host.os).to_lowercase())
            .with_label("fleet", &fleet);

        // Add host tags as labels
        for tag in &host.tags {
            hello = hello.with_label(&tag.key, &tag.value);
        }

        // Add transport methods as resource
        let transport_str: Vec<&str> = host
            .transports
            .iter()
            .map(|t| match t {
                TransportMethod::Direct => "direct",
                TransportMethod::Connect => "connect",
                TransportMethod::Relay => "relay",
            })
            .collect();
        hello = hello.with_resource("transports", transport_str.join(","));

        // The host's identity and size (family, architecture, logical CPUs,
        // total memory), as the enrollment pool's probes report them: a
        // compute order's line is matched against them when this machine
        // enrolls (FBAL-AREQ9). A probe that reports nothing leaves the Hello
        // as it was.
        if let Ok(Some(os)) =
            ah_executor_features::Probe::run(&ah_executor_features::probes::os::OsProbe).await
        {
            hello = hello.with_features(vec![os]);
        }

        info!(
            component = "ah-cli",
            executor_id = %hello.executor_id,
            org_id = %hello.authz_context.org_id,
            labels = ?hello.labels,
            "sending Hello to access point"
        );

        // Output enrollment record to stdout (for compatibility with ah-followerd)
        // CLI primary output: allowed to use println for user-facing JSON line.
        #[allow(clippy::disallowed_methods)]
        {
            serde_json::to_writer(std::io::stdout(), &record)?;
            println!();
        }

        // Get the underlying QUIC connection for accepting incoming streams
        let quic_connection = bridge
            .get_connection(TransportMethod::Connect)
            .map_err(|e| anyhow::anyhow!("failed to get QUIC connection: {}", e.message))?;

        // Send Hello and await HelloAck before entering the main loop.
        let (mut send, mut recv) =
            quic_connection.open_bi().await.context("open control stream for Hello")?;
        send_control_message(&mut send, ControlMessage::Hello(hello)).await?;
        let ack_msg = read_control_message(&mut recv, Duration::from_secs(10))
            .await
            .context("read HelloAck")?;
        match ack_msg {
            ControlMessage::HelloAck(ack) => {
                if !ack.authorized {
                    anyhow::bail!(
                        "enrollment rejected by access point: {}",
                        ack.message.unwrap_or_else(|| "no reason provided".to_string())
                    );
                }
            }
            other => {
                anyhow::bail!(
                    "expected HelloAck, got {:?}",
                    std::mem::discriminant(&other)
                );
            }
        }

        // Main connection loop - maintain connection and handle commands
        info!(
            component = "ah-cli",
            heartbeat_interval_secs = self.heartbeat_interval,
            "entering main connection loop"
        );

        // Set up shutdown signal handling
        let shutdown = async {
            #[cfg(unix)]
            {
                let ctrl_c = signal::ctrl_c();
                let mut sigterm = signal::unix::signal(signal::unix::SignalKind::terminate())
                    .expect("failed to install SIGTERM handler");

                tokio::select! {
                    _ = ctrl_c => {
                        info!(component = "ah-cli", "received SIGINT, shutting down");
                    }
                    _ = sigterm.recv() => {
                        info!(component = "ah-cli", "received SIGTERM, shutting down");
                    }
                }
            }
            #[cfg(not(unix))]
            {
                // Windows does not have SIGTERM; ctrl_c covers Ctrl+C and
                // console close events.
                signal::ctrl_c().await.expect("failed to install Ctrl+C handler");
                info!(component = "ah-cli", "received Ctrl+C, shutting down");
            }
        };

        let heartbeat_interval = Duration::from_secs(self.heartbeat_interval);
        let quic_connection = Arc::new(quic_connection);

        // Run the main loop until shutdown signal
        tokio::select! {
            _ = shutdown => {
                // Send goodbye message
                let goodbye = Goodbye::new(authz, "shutdown requested");
                info!(
                    component = "ah-cli",
                    reason = %goodbye.reason,
                    "sending Goodbye to access point"
                );
            }
            _ = self.run_connection_loop(heartbeat_interval, runtime, quic_connection) => {
                warn!(component = "ah-cli", "connection loop terminated unexpectedly");
            }
        }

        info!(component = "ah-cli", "follower enrollment terminated");
        Ok(())
    }

    /// Validate that required identity provider configuration is present.
    ///
    /// This is called before attempting to establish a connection to ensure
    /// all required parameters for the chosen identity provider are present.
    pub fn validate_identity_config(&self) -> Result<()> {
        match self.identity {
            IdentityProvider::Spiffe => {
                // SPIFFE socket is optional - will use default if not provided
            }
            IdentityProvider::Files => {
                if self.cert_file.is_none() {
                    bail!("--cert-file is required when using --identity files");
                }
                if self.key_file.is_none() {
                    bail!("--key-file is required when using --identity files");
                }
            }
            IdentityProvider::Vault => {
                if self.vault_addr.is_none() {
                    bail!("--vault-addr is required when using --identity vault");
                }
                if self.vault_pki_role.is_none() {
                    bail!("--vault-pki-role is required when using --identity vault");
                }
            }
            IdentityProvider::Exec => {
                if self.exec_command.is_none() {
                    bail!("--exec-command is required when using --identity exec");
                }
            }
        }
        Ok(())
    }

    /// Load client identity based on the configured identity provider.
    async fn load_identity(&self, server_host: &str) -> Result<LoadedIdentity> {
        match self.identity {
            IdentityProvider::Spiffe => {
                use ah_identity_provider::IdentityProvider as IdentityProviderTrait;
                use ah_identity_provider::spiffe_provider::SpiffeIdentityProvider;

                // Resolve the socket path: CLI flag > default SPIRE socket location.
                let socket_path = self.spiffe_socket.clone().unwrap_or_else(|| {
                    PathBuf::from(ah_identity_provider::spiffe_provider::DEFAULT_SPIFFE_SOCKET_PATH)
                });

                info!(
                    component = "ah-cli",
                    socket = %socket_path.display(),
                    expected_server_id = ?self.expected_server_id,
                    "loading identity from SPIFFE Workload API"
                );

                let provider =
                    SpiffeIdentityProvider::new(socket_path, self.expected_server_id.clone());

                let materials = provider.load().await.context(
                    "failed to load SPIFFE identity. Ensure the SPIRE agent is running \
                     and this workload is registered",
                )?;

                debug!(
                    component = "ah-cli",
                    cert_count = materials.cert_chain.len(),
                    ca_count = materials.ca_roots.len(),
                    "loaded SPIFFE identity"
                );

                Ok(LoadedIdentity {
                    client_identity: Some(ClientIdentity {
                        cert_chain: materials.cert_chain,
                        key: materials.key,
                    }),
                    ca_roots: Some(materials.ca_roots),
                    peer_policy: Some(materials.peer_policy),
                })
            }
            IdentityProvider::Files => {
                let cert_path = self.cert_file.as_ref().unwrap();
                let key_path = self.key_file.as_ref().unwrap();

                let cert_pem = std::fs::read(cert_path).with_context(|| {
                    format!("failed to read certificate file: {}", cert_path.display())
                })?;
                let key_pem = std::fs::read(key_path)
                    .with_context(|| format!("failed to read key file: {}", key_path.display()))?;

                let certs = rustls_pemfile::certs(&mut cert_pem.as_slice())
                    .collect::<Result<Vec<_>, _>>()
                    .context("failed to parse certificate PEM")?;

                let key = rustls_pemfile::private_key(&mut key_pem.as_slice())
                    .context("failed to parse private key PEM")?
                    .context("no private key found in PEM file")?;

                debug!(
                    component = "ah-cli",
                    cert_count = certs.len(),
                    "loaded file-based identity"
                );

                Ok(LoadedIdentity {
                    client_identity: Some(ClientIdentity {
                        cert_chain: certs,
                        key,
                    }),
                    ca_roots: None,
                    peer_policy: None,
                })
            }
            IdentityProvider::Vault => {
                // TODO: Implement Vault PKI integration
                debug!(
                    component = "ah-cli",
                    vault_addr = ?self.vault_addr,
                    vault_pki_role = ?self.vault_pki_role,
                    "Vault identity provider not yet implemented, proceeding without client auth"
                );
                Ok(LoadedIdentity {
                    client_identity: None,
                    ca_roots: None,
                    peer_policy: None,
                })
            }
            IdentityProvider::Exec => {
                use ah_identity_provider::IdentityProvider as IdentityProviderTrait;
                use ah_identity_provider::exec_provider::{
                    DEFAULT_EXEC_REFRESH_INTERVAL, DEFAULT_EXEC_TIMEOUT, ExecIdentityProvider,
                };

                let exec_command = self
                    .exec_command
                    .as_ref()
                    .context("--exec-command must be provided for exec identity")?;
                let parts = shell_split(exec_command)
                    .context("failed to parse --exec-command using shell-style splitting")?;
                let (command, args) =
                    parts.split_first().context("--exec-command must include an executable")?;

                let peer_policy = PeerPolicy::SanAllowlist {
                    allowed_dns: vec![server_host.to_string()],
                    allowed_uris: Vec::new(),
                };

                let provider = ExecIdentityProvider::new(
                    command,
                    args.to_vec(),
                    DEFAULT_EXEC_REFRESH_INTERVAL,
                    DEFAULT_EXEC_TIMEOUT,
                    peer_policy.clone(),
                );

                let materials =
                    provider.load().await.context("failed to load exec identity materials")?;

                debug!(
                    component = "ah-cli",
                    cert_count = materials.cert_chain.len(),
                    ca_count = materials.ca_roots.len(),
                    "loaded exec-based identity"
                );

                Ok(LoadedIdentity {
                    client_identity: Some(ClientIdentity {
                        cert_chain: materials.cert_chain,
                        key: materials.key,
                    }),
                    ca_roots: Some(materials.ca_roots),
                    peer_policy: Some(materials.peer_policy),
                })
            }
        }
    }

    /// Load CA roots for server verification.
    fn load_ca_roots(&self) -> Result<RootCertStore> {
        let mut roots = RootCertStore::empty();

        if let Some(ca_path) = &self.ca_file {
            self.merge_ca_roots(&mut roots, ca_path)?;

            debug!(
                component = "ah-cli",
                ca_count = roots.len(),
                "loaded custom CA roots"
            );
        } else {
            // Use system roots if no custom CA file specified
            let native_roots = rustls_native_certs::load_native_certs();
            for cert in native_roots.certs {
                // Ignore individual cert errors, log a warning
                if let Err(e) = roots.add(cert) {
                    debug!(component = "ah-cli", error = %e, "failed to add native cert");
                }
            }
            debug!(
                component = "ah-cli",
                ca_count = roots.len(),
                "loaded native CA roots"
            );
        }

        Ok(roots)
    }

    async fn resolve_server_addr(&self, host: &str, port: u16) -> Result<SocketAddr> {
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
            .await
            .with_context(|| format!("lookup host {}:{}", host, port))?
            .collect();
        if let Some(addr) = addrs.iter().find(|addr| addr.is_ipv4()) {
            return Ok(*addr);
        }
        addrs
            .into_iter()
            .next()
            .with_context(|| format!("no addresses found for {}:{}", host, port))
    }

    fn merge_ca_roots(&self, roots: &mut RootCertStore, ca_path: &PathBuf) -> Result<()> {
        let ca_pem = std::fs::read(ca_path)
            .with_context(|| format!("failed to read CA file: {}", ca_path.display()))?;

        let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut ca_pem.as_slice())
            .collect::<Result<Vec<_>, _>>()
            .context("failed to parse CA certificate PEM")?;

        for cert in certs {
            roots.add(cert).context("failed to add CA certificate to root store")?;
        }

        Ok(())
    }

    /// Load configuration from all sources.
    fn load_config(&self) -> Result<ConfigRoot> {
        let repo = self.repo.as_deref();
        let mut paths = config_core::paths::discover_paths(repo);
        paths.cli_config = self.config.clone();

        // Build CLI override layer
        let mut cli_layer = serde_json::json!({});
        if let Some(mock) = self.mock_exec {
            merge::insert_dotted(
                &mut cli_layer,
                "fleetctl.mock-exec",
                serde_json::json!(mock),
            );
        }
        if self.non_interactive {
            merge::insert_dotted(
                &mut cli_layer,
                "fleetctl.non-interactive",
                serde_json::json!(true),
            );
        }
        if let Some(fleet) = &self.fleet {
            merge::insert_dotted(
                &mut cli_layer,
                "fleetctl.default-fleet",
                serde_json::json!(fleet),
            );
        }

        let resolved = config_core::load_all(&paths, Some(&cli_layer))?;
        let root: ConfigRoot = serde_json::from_value(resolved.json)?;
        Ok(root)
    }

    /// Resolve follower configuration from fleet configuration.
    fn resolve_follower(
        &self,
        fleets: &[FleetFollowers],
        fleet: &str,
    ) -> Result<Option<FollowerConfig>> {
        let match_fleet = fleets.iter().find(|f| f.fleet == fleet);
        let mut follower = match_fleet.and_then(|f| f.followers.first()).cloned();

        if let Some(name) = &self.name {
            follower
                .get_or_insert_with(|| FollowerConfig {
                    name: name.clone(),
                    os: None,
                    tags: Vec::new(),
                    transports: TransportMethod::preference_order(),
                    workspace_dir: None,
                })
                .name = name.clone();
        }
        if let Some(os) = self.os {
            if let Some(f) = follower.as_mut() {
                f.os = Some(os);
            }
        }
        if !self.tags.is_empty() {
            if let Some(f) = follower.as_mut() {
                f.tags = self.tags.clone();
            }
        }
        if !self.transports.is_empty() {
            if let Some(f) = follower.as_mut() {
                f.transports = self.transports.clone();
            }
        }

        Ok(follower)
    }

    /// Main connection loop - sends heartbeats and handles incoming tunnel requests.
    ///
    /// This loop performs two concurrent tasks:
    /// 1. Sends periodic heartbeats to maintain the connection
    /// 2. Accepts incoming bidirectional streams for tunnel requests (SSH tunneling)
    ///
    /// # Tunnel Handling
    ///
    /// When the access point receives an HTTP CONNECT request for this executor,
    /// it opens a new bidirectional QUIC stream and sends an `OpenTunnel` message.
    /// This loop accepts those streams and handles the tunnel establishment:
    ///
    /// 1. Parse the `OpenTunnel` message from the stream
    /// 2. Validate the target (only localhost connections allowed by default)
    /// 3. Connect to the local target (e.g., localhost:22 for SSH)
    /// 4. Send `TunnelReady` or `TunnelError` response
    /// 5. Bridge the QUIC stream and local TCP socket bidirectionally
    async fn run_connection_loop(
        &self,
        heartbeat_interval: Duration,
        _runtime: FollowerRuntime,
        quic_connection: Arc<quinn::Connection>,
    ) -> Result<()> {
        let mut heartbeat_interval = tokio::time::interval(heartbeat_interval);

        loop {
            tokio::select! {
                // Heartbeat tick
                _ = heartbeat_interval.tick() => {
                    debug!(
                        component = "ah-cli",
                        "heartbeat tick"
                    );
                    // TODO: Send actual heartbeat message over control stream
                }

                // Accept incoming bidirectional streams for tunnel requests
                result = quic_connection.accept_bi() => {
                    match result {
                        Ok((send, recv)) => {
                            tokio::spawn(async move {
                                // One accept loop, two stream kinds, told apart
                                // by their first message rather than by a
                                // separate port or a stream id convention —
                                // the same way `OpenTunnel` already works.
                                if let Err(err) = handle_incoming_stream(send, recv).await {
                                    warn!(
                                        component = "ah-cli",
                                        error = %err,
                                        "stream handling failed"
                                    );
                                }
                            });
                        }
                        Err(err) => {
                            // Connection closed or error
                            error!(
                                component = "ah-cli",
                                error = %err,
                                "failed to accept bidirectional stream"
                            );
                            // Check if connection is still alive
                            if quic_connection.close_reason().is_some() {
                                return Err(anyhow::anyhow!("QUIC connection closed"));
                            }
                        }
                    }
                }
            }
        }
    }
}

// =============================================================================
// Tunnel Handler for Executor Side
// =============================================================================

/// Route an incoming stream by the request that opens it.
///
/// Fleet-Connect M9 adds `AttachSessionTerminal` alongside `OpenTunnel`. Both
/// arrive on ordinary bidirectional streams and are distinguished by their
/// first message, so neither needs a port, a sub-protocol negotiation, or a
/// convention about stream ids.
pub async fn handle_incoming_stream(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
) -> Result<()> {
    serve_control_stream(send, recv, Vec::new(), TunnelRequests::Served).await
}

/// Serve an `AttachSessionTerminal` stream that arrived on an enrollment
/// daemon's fleet connection (`ah server enrollment-agent`,
/// Self-Hosted-Fleet M14), whose first `prefix` bytes the pull-RPC dispatcher
/// already read to tell it from a pull-RPC frame
/// (`crate::server::pull_rpc_dispatcher`).
///
/// The same code as [`handle_incoming_stream`] serves it — the attach
/// handshake, the session's recorder socket, the read-only gate — so a
/// session placed on a daemon-enrolled executor attaches exactly as one on
/// an `ah agent enroll` executor. `OpenTunnel` is refused here: the
/// enrollment daemon has never offered the hub tunnels to its local ports,
/// and serving attach does not widen that.
pub async fn serve_fleet_attach_stream(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    prefix: Vec<u8>,
) -> Result<()> {
    serve_control_stream(send, recv, prefix, TunnelRequests::Refused).await
}

/// Whether a control stream may open an `OpenTunnel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TunnelRequests {
    Served,
    Refused,
}

/// Read the message that opens a control stream (after the `prefix` bytes a
/// caller already read off it) and serve the stream it opens.
async fn serve_control_stream(
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    prefix: Vec<u8>,
    tunnels: TunnelRequests,
) -> Result<()> {
    let first = read_control_message_after(&mut recv, prefix, Duration::from_secs(30))
        .await
        .context("tunnel message timeout")?;
    match first {
        ControlMessage::OpenTunnel(open_tunnel) if tunnels == TunnelRequests::Served => {
            handle_tunnel_request(send, recv, open_tunnel).await
        }
        ControlMessage::AttachSessionTerminal(attach) => {
            handle_attach_stream(send, recv, attach).await
        }
        other => {
            let err_msg = format!(
                "unexpected opening message {:?}",
                std::mem::discriminant(&other)
            );
            warn!(component = "ah-cli", error = %err_msg, "unexpected stream opening");
            let error = TunnelError::new(err_msg.clone());
            send_tunnel_response(&mut send, ControlMessage::TunnelError(error)).await?;
            bail!("{err_msg}")
        }
    }
}

/// Serve one `AttachSessionTerminal` stream (Fleet-Connect M9).
///
/// Answers `AttachOk`/`AttachErr`, then becomes a byte pipe between the QUIC
/// stream and the session's recorder socket. The executor does NOT parse the
/// follower frames it forwards downstream — that is what keeps the protocol
/// single-sourced — but it DOES parse the upstream ones, because read-only has
/// to be enforced here rather than trusted from the edge.
async fn handle_attach_stream(
    mut send: quinn::SendStream,
    recv: quinn::RecvStream,
    attach: ah_connectivity::control_messages::AttachSessionTerminal,
) -> Result<()> {
    use ah_connectivity::control_messages::{AttachErr, AttachOk};
    use ah_passthrough_protocol::attach::AttachMode;

    let mode = match attach.mode.as_str() {
        "rw" | "readwrite" => AttachMode::ReadWrite,
        // Anything unrecognised is treated as read-only. A mode string this
        // build does not know must not be taken as permission to type.
        _ => AttachMode::ReadOnly,
    };

    info!(
        component = "ah-cli",
        session_id = %attach.session_id,
        mode = ?mode,
        "attach requested"
    );

    let Some(socket_path) = resolve_session_socket(&attach.session_id) else {
        let err = AttachErr {
            code: ah_passthrough_protocol::attach::AttachErrCode::SessionNotFound
                .as_str()
                .to_string(),
            message: Some(format!("no session {} on this executor", attach.session_id)),
        };
        send_tunnel_response(&mut send, ControlMessage::AttachErr(err)).await?;
        return Ok(());
    };

    // Through `ah_ipc`, the same abstraction the recorder binds with: a Unix
    // socket on Unix (so behaviour there is unchanged) and a named pipe on
    // Windows. `tokio::net::UnixStream` does not exist on Windows at all.
    let socket = match ah_ipc::connect(&socket_path).await {
        Ok(socket) => socket,
        Err(error) => {
            // The session is known but its recorder is not listening: the
            // execution has ended. Distinct from "no such session", because
            // the caller can act differently on each.
            let err = AttachErr {
                code: ah_passthrough_protocol::attach::AttachErrCode::NoLiveExecution
                    .as_str()
                    .to_string(),
                message: Some(format!("{}: {error}", socket_path.display())),
            };
            send_tunnel_response(&mut send, ControlMessage::AttachErr(err)).await?;
            return Ok(());
        }
    };

    send_tunnel_response(
        &mut send,
        ControlMessage::AttachOk(AttachOk {
            execution_id: attach.execution_id.clone().unwrap_or_else(|| attach.session_id.clone()),
            cols: attach.cols,
            rows: attach.rows,
            connection_epoch: attach.connection_epoch,
        }),
    )
    .await?;

    pump_attach(send, recv, socket, mode).await
}

/// Pipe an attached stream to the recorder socket until either side ends.
///
/// Downstream is a straight copy: the executor forwards whatever the recorder
/// produced, so a frame type it has never heard of still reaches a client that
/// understands it. Upstream is gated by mode, which is the one thing the
/// executor must decide for itself rather than trust from the edge.
///
/// Generic over the stream types rather than written against `quinn` so the
/// behaviour above can be tested against an in-memory pipe. A bridge that
/// could only be exercised through a real QUIC handshake would be a bridge
/// nobody tested.
pub async fn pump_attach_generic<SendT, RecvT, SockT>(
    mut send: SendT,
    mut recv: RecvT,
    socket: SockT,
    mode: ah_passthrough_protocol::attach::AttachMode,
) -> Result<()>
where
    SendT: tokio::io::AsyncWrite + Unpin + Send + 'static,
    RecvT: tokio::io::AsyncRead + Unpin + Send + 'static,
    SockT: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use ah_passthrough_protocol::attach::AttachMode;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (mut socket_read, mut socket_write) = tokio::io::split(socket);

    let downstream = async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match socket_read.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if send.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                    let _ = send.flush().await;
                }
            }
        }
    };

    let upstream = async move {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match recv.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    // A read-only attachment's bytes never reach the PTY. The
                    // stream is dropped wholesale rather than parsed and
                    // filtered: nothing a viewer sends upstream is actionable,
                    // so there is nothing to let through.
                    if mode == AttachMode::ReadOnly {
                        continue;
                    }
                    if socket_write.write_all(&buf[..n]).await.is_err() {
                        return;
                    }
                    let _ = socket_write.flush().await;
                }
            }
        }
    };

    tokio::select! {
        _ = downstream => {}
        _ = upstream => {}
    }
    Ok(())
}

/// The `quinn` binding of [`pump_attach_generic`].
async fn pump_attach(
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    socket: ah_ipc::BoxedIpcStream,
    mode: ah_passthrough_protocol::attach::AttachMode,
) -> Result<()> {
    pump_attach_generic(send, recv, socket, mode).await
}

/// Where a session's recorder listens, or `None` when this executor has no
/// such session.
fn resolve_session_socket(session_id: &str) -> Option<std::path::PathBuf> {
    executor_session_socket_path(session_id).filter(|path| path.exists())
}

/// The recorder socket an executor's session `session_id` listens on, which
/// the attach stream ([`handle_attach_stream`]) connects to: `<dir>/<id>.sock`
/// in `AH_SOCKET_DIR`, else in `$XDG_RUNTIME_DIR/agent-harbor`.
///
/// The one definition both sides use: the enrollment daemon binds its placed
/// sessions' recorder sockets here
/// (`crate::server::in_vm_local_services`, Self-Hosted-Fleet M14), and the
/// attach stream looks them up here. `None` when no directory is known, or
/// when `session_id` (named by the hub) is not a single plain path component
/// — an id such as `../x` must never name a socket outside the directory.
pub fn executor_session_socket_path(session_id: &str) -> Option<std::path::PathBuf> {
    let mut components = std::path::Path::new(session_id).components();
    let single_component = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if !single_component || session_id.contains(['/', '\\', '\0']) {
        return None;
    }
    let dir = std::env::var_os("AH_SOCKET_DIR")
        .map(std::path::PathBuf::from)
        .or_else(|| dirs::runtime_dir().map(|d| d.join("agent-harbor")))?;
    Some(dir.join(format!("{session_id}.sock")))
}

/// Handle an incoming tunnel stream from the access point.
///
/// This function:
/// 1. Reads the OpenTunnel message from the stream
/// 2. Validates the target (only localhost by default)
/// 3. Connects to the local target
/// 4. Sends TunnelReady or TunnelError response
/// 5. Bridges the stream bidirectionally
async fn handle_tunnel_request(
    mut send: quinn::SendStream,
    recv: quinn::RecvStream,
    open_tunnel: ah_connectivity::control_messages::OpenTunnel,
) -> Result<()> {
    info!(
        component = "ah-cli",
        target_host = %open_tunnel.target_host,
        target_port = open_tunnel.target_port,
        reason = ?open_tunnel.reason,
        "received tunnel request"
    );

    // Security: Only allow localhost connections by default
    if !open_tunnel.is_localhost() {
        warn!(
            component = "ah-cli",
            target = %format!("{}:{}", open_tunnel.target_host, open_tunnel.target_port),
            "rejecting non-localhost tunnel target"
        );
        let error = TunnelError::target_not_allowed(&format!(
            "{}:{}",
            open_tunnel.target_host, open_tunnel.target_port
        ));
        send_tunnel_response(&mut send, ControlMessage::TunnelError(error)).await?;
        bail!("non-localhost target not allowed");
    }

    // Connect to the local target
    let target_addr = format!("{}:{}", open_tunnel.target_host, open_tunnel.target_port);
    let tcp_stream = match TcpStream::connect(&target_addr).await {
        Ok(stream) => stream,
        Err(err) => {
            warn!(
                component = "ah-cli",
                target = %target_addr,
                error = %err,
                "failed to connect to local target"
            );
            let error = TunnelError::connection_refused(&target_addr);
            send_tunnel_response(&mut send, ControlMessage::TunnelError(error)).await?;
            bail!("failed to connect to {}: {}", target_addr, err);
        }
    };

    info!(
        component = "ah-cli",
        target = %target_addr,
        "connected to local target"
    );

    // Send TunnelReady response
    let ready = TunnelReady::new(&target_addr);
    send_tunnel_response(&mut send, ControlMessage::TunnelReady(ready)).await?;

    // Bridge the QUIC stream and TCP socket bidirectionally
    bridge_tunnel_streams(send, recv, tcp_stream).await?;

    info!(
        component = "ah-cli",
        target = %target_addr,
        "tunnel closed"
    );

    Ok(())
}

/// Read a control message from a QUIC stream with size and timeout limits.
async fn read_control_message(
    recv: &mut quinn::RecvStream,
    timeout: Duration,
) -> Result<ControlMessage> {
    read_control_message_after(recv, Vec::new(), timeout).await
}

/// [`read_control_message`] for a stream whose first `prefix` bytes were
/// already read off it.
async fn read_control_message_after(
    recv: &mut quinn::RecvStream,
    prefix: Vec<u8>,
    timeout: Duration,
) -> Result<ControlMessage> {
    let mut buf = prefix;
    let mut chunk = [0u8; 4096];

    let read_fut = async {
        if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&buf) {
            return Ok(msg);
        }
        loop {
            match recv.read(&mut chunk).await {
                Ok(Some(0)) => break,
                Ok(Some(n)) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if let Ok(msg) = serde_json::from_slice::<ControlMessage>(&buf) {
                        return Ok(msg);
                    }
                    if buf.len() > 64 * 1024 {
                        bail!("control message too large");
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    bail!("read error: {}", err);
                }
            }
        }

        if buf.is_empty() {
            bail!("empty control message");
        }

        serde_json::from_slice(&buf).context("parse control message")
    };

    tokio::time::timeout(timeout, read_fut)
        .await
        .context("control message timeout")?
}

/// Send a control message over a QUIC send stream.
async fn send_control_message(send: &mut quinn::SendStream, message: ControlMessage) -> Result<()> {
    let json = serde_json::to_vec(&message).context("serialize control message")?;
    send.write_all(&json).await.context("write control message")?;
    send.flush().await.context("flush control message")?;
    let _ = send.finish();
    Ok(())
}

/// Send a tunnel control message response to a QUIC send stream.
async fn send_tunnel_response(send: &mut quinn::SendStream, message: ControlMessage) -> Result<()> {
    let json = serde_json::to_vec(&message).context("serialize tunnel response")?;
    send.write_all(&json).await.context("write tunnel response")?;
    send.flush().await.context("flush tunnel response")?;
    Ok(())
}

/// Bridge a QUIC tunnel stream and a local TCP socket bidirectionally.
///
/// This function copies data in both directions until either side closes.
async fn bridge_tunnel_streams(
    mut quic_send: quinn::SendStream,
    mut quic_recv: quinn::RecvStream,
    tcp_stream: TcpStream,
) -> Result<()> {
    let (mut tcp_read, mut tcp_write) = tcp_stream.into_split();

    // Copy QUIC -> TCP (from access point/client to local service)
    let quic_to_tcp = async {
        let mut buf = [0u8; 8192];
        loop {
            match quic_recv.read(&mut buf).await {
                Ok(Some(n)) => {
                    if n == 0 {
                        // QUIC stream closed
                        debug!(component = "ah-cli", "QUIC receive stream closed");
                        let _ = tcp_write.shutdown().await;
                        break;
                    }
                    if let Err(err) = tcp_write.write_all(&buf[..n]).await {
                        debug!(component = "ah-cli", error = %err, "TCP write error");
                        break;
                    }
                    if let Err(err) = tcp_write.flush().await {
                        debug!(component = "ah-cli", error = %err, "TCP flush error");
                        break;
                    }
                }
                Ok(None) => {
                    // QUIC stream closed
                    debug!(component = "ah-cli", "QUIC receive stream closed");
                    let _ = tcp_write.shutdown().await;
                    break;
                }
                Err(err) => {
                    debug!(component = "ah-cli", error = %err, "QUIC read error");
                    let _ = tcp_write.shutdown().await;
                    break;
                }
            }
        }
    };

    // Copy TCP -> QUIC (from local service to access point/client)
    let tcp_to_quic = async {
        let mut buf = [0u8; 8192];
        loop {
            match tcp_read.read(&mut buf).await {
                Ok(n) => {
                    if n == 0 {
                        // TCP closed
                        debug!(component = "ah-cli", "TCP read stream closed");
                        let _ = quic_send.finish();
                        break;
                    }
                    if let Err(err) = quic_send.write_all(&buf[..n]).await {
                        debug!(component = "ah-cli", error = %err, "QUIC write error");
                        break;
                    }
                    if let Err(err) = quic_send.flush().await {
                        debug!(component = "ah-cli", error = %err, "QUIC flush error");
                        break;
                    }
                }
                Err(err) => {
                    debug!(component = "ah-cli", error = %err, "TCP read error");
                    let _ = quic_send.finish();
                    break;
                }
            }
        }
    };

    // Run both directions concurrently
    let _ = tokio::join!(quic_to_tcp, tcp_to_quic);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Test container for parsing EnrollArgs via clap
    #[derive(Parser, Debug)]
    struct TestCli {
        #[command(flatten)]
        args: EnrollArgs,
    }

    // =========================================================================
    // CLI Parsing Tests - Identity Provider Modes
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_spiffe_identity_mode() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com:4433",
            "--identity",
            "spiffe",
            "--spiffe-socket",
            "/run/spire/sockets/agent.sock",
            "--expected-server-id",
            "spiffe://example.org/ah/serve",
        ]);

        assert_eq!(cli.args.identity, IdentityProvider::Spiffe);
        assert_eq!(
            cli.args.spiffe_socket,
            Some(PathBuf::from("/run/spire/sockets/agent.sock"))
        );
        assert_eq!(
            cli.args.expected_server_id,
            Some("spiffe://example.org/ah/serve".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_files_identity_mode() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "files",
            "--cert-file",
            "/path/to/cert.pem",
            "--key-file",
            "/path/to/key.pem",
            "--ca-file",
            "/path/to/ca.pem",
        ]);

        assert_eq!(cli.args.identity, IdentityProvider::Files);
        assert_eq!(cli.args.cert_file, Some(PathBuf::from("/path/to/cert.pem")));
        assert_eq!(cli.args.key_file, Some(PathBuf::from("/path/to/key.pem")));
        assert_eq!(cli.args.ca_file, Some(PathBuf::from("/path/to/ca.pem")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_vault_identity_mode() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "vault",
            "--vault-addr",
            "https://vault.example.com:8200",
            "--vault-pki-role",
            "executor",
        ]);

        assert_eq!(cli.args.identity, IdentityProvider::Vault);
        assert_eq!(
            cli.args.vault_addr,
            Some("https://vault.example.com:8200".to_string())
        );
        assert_eq!(cli.args.vault_pki_role, Some("executor".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_exec_identity_mode() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "exec",
            "--exec-command",
            "/usr/local/bin/get-creds.sh",
        ]);

        assert_eq!(cli.args.identity, IdentityProvider::Exec);
        assert_eq!(
            cli.args.exec_command,
            Some("/usr/local/bin/get-creds.sh".to_string())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_default_identity_is_spiffe() {
        let cli = TestCli::parse_from(["test", "--remote-server", "https://ap.example.com"]);

        assert_eq!(cli.args.identity, IdentityProvider::Spiffe);
    }

    // =========================================================================
    // CLI Parsing Tests - Required Flags Validation
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_remote_server_is_required() {
        let result = TestCli::try_parse_from(["test"]);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("--remote-server"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_files_identity_requires_cert_file() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "files",
            "--key-file",
            "/path/to/key.pem",
        ]);

        let result = cli.args.validate_identity_config();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("--cert-file"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_files_identity_requires_key_file() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "files",
            "--cert-file",
            "/path/to/cert.pem",
        ]);

        let result = cli.args.validate_identity_config();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("--key-file"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_vault_identity_requires_vault_addr() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "vault",
            "--vault-pki-role",
            "executor",
        ]);

        let result = cli.args.validate_identity_config();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("--vault-addr"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_vault_identity_requires_pki_role() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "vault",
            "--vault-addr",
            "https://vault.example.com:8200",
        ]);

        let result = cli.args.validate_identity_config();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("--vault-pki-role"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_validate_exec_identity_requires_command() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--identity",
            "exec",
        ]);

        let result = cli.args.validate_identity_config();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("--exec-command"));
    }

    // =========================================================================
    // CLI Parsing Tests - Follower Settings
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_follower_settings() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--name",
            "my-follower",
            "--os",
            "linux",
            "--tag",
            "env=production",
            "--tag",
            "region=us-west-2",
            "--fleet",
            "my-fleet",
        ]);

        assert_eq!(cli.args.name, Some("my-follower".to_string()));
        assert_eq!(cli.args.os, Some(OperatingSystem::Linux));
        assert_eq!(cli.args.tags.len(), 2);
        assert_eq!(cli.args.tags[0].key, "env");
        assert_eq!(cli.args.tags[0].value, "production");
        assert_eq!(cli.args.fleet, Some("my-fleet".to_string()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_settings() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--transport",
            "connect",
            "--transport",
            "relay",
        ]);

        assert_eq!(cli.args.transports.len(), 2);
        assert_eq!(cli.args.transports[0], TransportMethod::Connect);
        assert_eq!(cli.args.transports[1], TransportMethod::Relay);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_execution_settings() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--real-exec",
            "--non-interactive",
        ]);

        assert!(cli.args.real_exec);
        assert!(cli.args.non_interactive);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_connection_settings() {
        let cli = TestCli::parse_from([
            "test",
            "--remote-server",
            "https://ap.example.com",
            "--connect-timeout",
            "60",
            "--heartbeat-interval",
            "15",
        ]);

        assert_eq!(cli.args.connect_timeout, 60);
        assert_eq!(cli.args.heartbeat_interval, 15);
    }

    // =========================================================================
    // OS Parsing Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_linux() {
        assert_eq!(parse_os("linux").unwrap(), OperatingSystem::Linux);
        assert_eq!(parse_os("LINUX").unwrap(), OperatingSystem::Linux);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_macos() {
        assert_eq!(parse_os("macos").unwrap(), OperatingSystem::Macos);
        assert_eq!(parse_os("darwin").unwrap(), OperatingSystem::Macos);
        assert_eq!(parse_os("osx").unwrap(), OperatingSystem::Macos);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_windows() {
        assert_eq!(parse_os("windows").unwrap(), OperatingSystem::Windows);
        assert_eq!(parse_os("win").unwrap(), OperatingSystem::Windows);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_os_invalid() {
        assert!(parse_os("unsupported").is_err());
    }

    // =========================================================================
    // Transport Parsing Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_direct() {
        assert_eq!(parse_transport("direct").unwrap(), TransportMethod::Direct);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_connect() {
        assert_eq!(
            parse_transport("connect").unwrap(),
            TransportMethod::Connect
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_relay() {
        assert_eq!(parse_transport("relay").unwrap(), TransportMethod::Relay);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parse_transport_invalid() {
        assert!(parse_transport("invalid").is_err());
    }

    // =========================================================================
    // Identity Provider Display Tests
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_identity_provider_display() {
        assert_eq!(format!("{}", IdentityProvider::Spiffe), "spiffe");
        assert_eq!(format!("{}", IdentityProvider::Files), "files");
        assert_eq!(format!("{}", IdentityProvider::Vault), "vault");
        assert_eq!(format!("{}", IdentityProvider::Exec), "exec");
    }
}
