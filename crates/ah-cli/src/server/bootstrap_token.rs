// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server bootstrap-token`: the first-boot owner claim of a self-hosted
//! OSS hub (`specs/CLI/server.md` § `ah server bootstrap-token`,
//! `specs/One-Click-Cloud-Launchers.md` § "Initial Admin Bootstrap Token").
//!
//! * `--init` is the `ExecStart` of the appliance's first-boot unit: it
//!   creates the hub's durable identity (SVID CA, token-signing key) when
//!   absent and a fresh single-use token whose SHA-256 verifier goes on the
//!   data volume and whose plaintext goes to tmpfs. It never prints the token,
//!   because a unit's output lands in the journal and cloud console logs.
//! * Without `--init` the command prints the pending plaintext token, which is
//!   what the operator fetches with `ssh <host> sudo ah server
//!   bootstrap-token`.
//!
//! The logic lives in [`ah_rest_server::bootstrap_token`], shared with the
//! hub's redemption route; this file is argument handling and the identity
//! bootstrap only.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use clap::Args;

use ah_rest_server::bootstrap_token::{
    BootstrapError, BootstrapState, ClaimStatus, DEFAULT_RUNTIME_DIR, DEFAULT_STATE_DIR,
    InitOutcome, RUNTIME_DIR_ENV, STATE_DIR_ENV,
};
use ah_rest_server::enrollment::persistent::{
    GenerationPolicy, MaterialOrigin, TokenSigningKey, load_or_generate_svid_ca,
};

/// Arguments of `ah server bootstrap-token`.
#[derive(Args, Debug, Clone)]
pub struct BootstrapTokenArgs {
    /// First boot: generate the hub's durable identity (when absent) and a new
    /// single-use bootstrap token, stage its plaintext on tmpfs and persist
    /// only its SHA-256 verifier. Prints no secret. Safe to re-run: a pending
    /// token is left alone, and a claimed hub is refused.
    #[arg(long)]
    pub init: bool,

    /// The hub state directory (the persistent data volume).
    #[arg(
        long,
        value_name = "PATH",
        env = STATE_DIR_ENV,
        default_value = DEFAULT_STATE_DIR
    )]
    pub state_dir: PathBuf,

    /// The tmpfs directory holding the plaintext token.
    #[arg(
        long,
        value_name = "PATH",
        env = RUNTIME_DIR_ENV,
        default_value = DEFAULT_RUNTIME_DIR
    )]
    pub runtime_dir: PathBuf,

    /// With `--init`: SHA-256 (64 hex characters) of the hub's internal TLS
    /// root, appended to the token as `_fp_<sha256>` so `ah login` pins the
    /// certificate on first contact (`tls_mode = "internal-ca"`).
    #[arg(long, value_name = "HEX", requires = "init")]
    pub tls_ca_fingerprint: Option<String>,

    /// With `--init`: the internal TLS root CA certificate (PEM) whose SHA-256
    /// SPKI fingerprint is appended to the token, instead of passing the digest
    /// itself (`ah server tls-internal` creates `root-ca.crt`). The command
    /// fails when the file cannot be read, rather than issuing an unpinned
    /// token the operator believes is pinned.
    #[arg(
        long,
        value_name = "PATH",
        requires = "init",
        conflicts_with = "tls_ca_fingerprint"
    )]
    pub tls_ca_cert_file: Option<PathBuf>,
}

/// What a run produced, for the caller to print.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// `--init` created a token (and possibly the identity).
    Initialised { identity_generated: bool },
    /// `--init` found a token already pending and changed nothing.
    AlreadyPending,
    /// The pending token's plaintext.
    Token(String),
}

impl BootstrapTokenArgs {
    /// Run the command and print its result.
    pub async fn run(self) -> Result<()> {
        let outcome = tokio::task::spawn_blocking(move || self.execute())
            .await
            .context("join the bootstrap-token task")??;
        #[allow(clippy::disallowed_methods)]
        match outcome {
            Outcome::Token(token) => println!("{token}"),
            Outcome::Initialised { identity_generated } => {
                if identity_generated {
                    println!("Generated the hub's durable identity.");
                }
                println!(
                    "Generated a one-time bootstrap token. Show it with: \
                     sudo ah server bootstrap-token"
                );
            }
            Outcome::AlreadyPending => {
                println!(
                    "A bootstrap token is already pending. Show it with: \
                     sudo ah server bootstrap-token"
                );
            }
        }
        Ok(())
    }

    /// The command without its printing, so it is usable (and testable) as a
    /// library call.
    pub fn execute(&self) -> Result<Outcome> {
        let state =
            BootstrapState::open(&self.state_dir, &self.runtime_dir).map_err(anyhow::Error::new)?;
        if !self.init {
            return state.show().map(|token| Outcome::Token(token.to_string())).map_err(|error| {
                match error {
                    // The most common failure deserves a pointer, not a
                    // permissions mystery.
                    BootstrapError::Io { .. } => {
                        anyhow::Error::new(error).context("the bootstrap token could not be read")
                    }
                    other => anyhow::Error::new(other),
                }
            });
        }

        // A claimed hub is refused before any identity work, so a re-run of the
        // first-boot unit on a live hub touches nothing.
        if state.status() == ClaimStatus::Redeemed {
            return Err(anyhow::Error::new(BootstrapError::AlreadyClaimed(
                state.state_dir().join("bootstrap/redeemed.marker"),
            )));
        }
        let from_file = match &self.tls_ca_cert_file {
            Some(path) => Some(
                ah_rest_server::tls_internal::root_fingerprint_of_file(path)
                    .context("the TLS root CA certificate to pin")?,
            ),
            None => None,
        };
        let fingerprint = from_file.as_deref().or(self.tls_ca_fingerprint.as_deref());
        let identity_generated = ensure_identity(&self.state_dir.join("identity"))?;
        match state.init(fingerprint).map_err(anyhow::Error::new)? {
            InitOutcome::Generated => Ok(Outcome::Initialised { identity_generated }),
            InitOutcome::AlreadyPending => Ok(Outcome::AlreadyPending),
        }
    }
}

/// Create the durable SVID CA (`ca.crt`, `ca.key`) and token-signing key
/// (`token.key`) under `identity_dir` when absent, mode `0700` directory and
/// `0600` files. Returns whether anything was generated. Existing material is
/// loaded to prove it is valid, never replaced: replacing the CA would
/// invalidate every enrolled executor.
fn ensure_identity(identity_dir: &Path) -> Result<bool> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
        .create(identity_dir)
        .with_context(|| format!("create {}", identity_dir.display()))?;

    let (_, ca_origin) = load_or_generate_svid_ca(
        &identity_dir.join("ca.crt"),
        &identity_dir.join("ca.key"),
        GenerationPolicy::GenerateIfAbsent,
    )
    .context("prepare the hub's SVID CA")?;
    let (_, key_origin) = TokenSigningKey::load_or_generate(
        &identity_dir.join("token.key"),
        GenerationPolicy::GenerateIfAbsent,
    )
    .context("prepare the hub's token-signing key")?;
    Ok(ca_origin != MaterialOrigin::Loaded || key_origin != MaterialOrigin::Loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(dir: &Path, init: bool) -> BootstrapTokenArgs {
        BootstrapTokenArgs {
            init,
            state_dir: dir.join("ah"),
            runtime_dir: dir.join("run"),
            tls_ca_fingerprint: None,
            tls_ca_cert_file: None,
        }
    }

    #[test]
    fn init_creates_identity_and_token_then_show_prints_it() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(
            args(tmp.path(), true).execute().unwrap(),
            Outcome::Initialised {
                identity_generated: true
            }
        );
        for file in ["ca.crt", "ca.key", "token.key"] {
            assert!(
                tmp.path().join("ah/identity").join(file).is_file(),
                "{file}"
            );
        }
        let Outcome::Token(token) = args(tmp.path(), false).execute().unwrap() else {
            panic!("show must print the token");
        };
        assert!(token.starts_with("bootstrap_v1_"));

        // A re-run of first boot changes nothing: same identity, same token.
        assert_eq!(
            args(tmp.path(), true).execute().unwrap(),
            Outcome::AlreadyPending
        );
        assert_eq!(
            args(tmp.path(), false).execute().unwrap(),
            Outcome::Token(token)
        );
    }

    #[test]
    fn show_before_init_explains_what_to_do() {
        let tmp = tempfile::tempdir().unwrap();
        let error = args(tmp.path(), false).execute().unwrap_err();
        assert!(format!("{error:#}").contains("--init"), "{error:#}");
    }

    #[test]
    fn an_invalid_fingerprint_is_refused_before_anything_is_written() {
        let tmp = tempfile::tempdir().unwrap();
        let mut bad = args(tmp.path(), true);
        bad.tls_ca_fingerprint = Some("xyz".to_string());
        assert!(bad.execute().is_err());
        assert!(!tmp.path().join("ah/bootstrap/bootstrap-token.hash").exists());
    }

    #[test]
    fn a_root_ca_file_pins_its_fingerprint_into_the_token() {
        let tmp = tempfile::tempdir().unwrap();
        let tls = tmp.path().join("tls");
        let report =
            ah_rest_server::tls_internal::ensure_internal_tls(&tls, &["192.0.2.1".to_string()])
                .unwrap();
        let mut pinned = args(tmp.path(), true);
        pinned.tls_ca_cert_file = Some(tls.join("root-ca.crt"));
        pinned.execute().unwrap();
        let Outcome::Token(token) = args(tmp.path(), false).execute().unwrap() else {
            panic!("show must print the token");
        };
        assert!(
            token.ends_with(&format!("_fp_{}", report.root_fingerprint)),
            "the token carries the root's fingerprint: {token}"
        );
    }

    #[test]
    fn an_unreadable_root_ca_file_stops_the_init_without_an_unpinned_token() {
        let tmp = tempfile::tempdir().unwrap();
        let mut pinned = args(tmp.path(), true);
        pinned.tls_ca_cert_file = Some(tmp.path().join("missing.crt"));
        assert!(pinned.execute().is_err());
        assert!(!tmp.path().join("ah/bootstrap/bootstrap-token.hash").exists());
    }
}
