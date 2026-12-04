// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server export-key`: write the daemon key, age-encrypted to given
//! recipients, as the escrow a workstation commits to the infra repository
//! (`specs/Encrypted-Chat-History-Database.md` § "Converting an existing
//! database is a gated step", "Workstation escrow: export, then declare";
//! SDS-AREQ15, operator decision 2026-12-01).
//!
//! A workstation's daemon key is escrowed like the fleet hub's: as an agenix
//! secret in infra, encrypted to the host's and the devops keys, never in
//! dotfiles. This command loads the key as the daemon does and writes:
//!
//! - `<out>`: an age file (<https://age-encryption.org/v1>) whose plaintext
//!   is the 32 raw key bytes, the content of a `daemon-db.key`, so the secret
//!   agenix installs is a key file. Recipients are X25519 (`age1…`) or SSH
//!   (`ssh-ed25519 …`, `ssh-rsa …`: the host and user keys agenix encrypts
//!   to).
//! - `<out>.fingerprint`: the key's escrow fingerprint
//!   ([`ah_local_db::daemon_db_conversion::escrow_fingerprint`]), which
//!   `ah server encrypt-database --key-escrow-declared <out>` compares with
//!   the key it converts under, without decrypting the secret.
//!
//! Neither file may exist; both are created owner-only. The key is never
//! printed, logged, or written in the clear.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use ah_local_db::daemon_db_conversion::{ESCROW_FINGERPRINT_SUFFIX, escrow_fingerprint};
use ah_vault_crypto::SymmetricKey;
use anyhow::{Context as _, Result, bail};
use clap::Args;

/// Arguments of `ah server export-key`.
#[derive(Args, Debug, Clone)]
pub struct ExportKeyArgs {
    /// The `daemon.sqlite` whose daemon key to export (its key is loaded as
    /// the daemon loads it, and created when there is none yet).
    #[arg(long, value_name = "PATH")]
    pub db_path: PathBuf,
    /// An age recipient to encrypt to: `age1…`, `ssh-ed25519 …` or
    /// `ssh-rsa …`. Repeat for each (the host key and the devops keys).
    #[arg(long = "age", value_name = "RECIPIENT", required = true)]
    pub recipients: Vec<String>,
    /// Where to write the age secret; `<out>.fingerprint` is written beside
    /// it. Neither may exist.
    #[arg(long, value_name = "PATH")]
    pub out: PathBuf,
}

impl ExportKeyArgs {
    /// Export the key.
    #[allow(clippy::disallowed_methods)] // user-facing result (specs/Logging-Guidelines.md)
    pub async fn run(self) -> Result<()> {
        // Refuse bad recipients and existing outputs before the key is loaded.
        let recipients = parse_recipients(&self.recipients)?;
        refuse_existing(&self.out)?;
        let database = std::path::absolute(&self.db_path).unwrap_or_else(|_| self.db_path.clone());
        let key = super::encrypt_database::load_daemon_key(&database).await?;
        let fingerprint = export_key_to(&key, &recipients, &self.out)?;
        println!(
            "wrote {} (the daemon key, age-encrypted to {} recipient(s)) and {}{ESCROW_FINGERPRINT_SUFFIX} \
             ({fingerprint}); commit both to the infra repository and push them before \
             `ah server encrypt-database --key-escrow-declared {}`",
            self.out.display(),
            recipients.len(),
            self.out.display(),
            self.out.display()
        );
        Ok(())
    }
}

/// An age recipient of either kind this command accepts.
pub enum EscrowRecipient {
    /// An X25519 recipient (`age1…`).
    X25519(age::x25519::Recipient),
    /// An SSH recipient (`ssh-ed25519 …`, `ssh-rsa …`).
    Ssh(age::ssh::Recipient),
}

impl EscrowRecipient {
    fn as_dyn(&self) -> &dyn age::Recipient {
        match self {
            Self::X25519(recipient) => recipient,
            Self::Ssh(recipient) => recipient,
        }
    }
}

/// Parse each recipient as X25519 (`age1…`) or SSH.
///
/// # Errors
///
/// When none is given, or one is neither kind.
pub fn parse_recipients(texts: &[String]) -> Result<Vec<EscrowRecipient>> {
    if texts.is_empty() {
        bail!("name at least one --age recipient");
    }
    texts
        .iter()
        .map(|text| {
            let text = text.trim();
            if text.starts_with("age1") {
                age::x25519::Recipient::from_str(text)
                    .map(EscrowRecipient::X25519)
                    .map_err(|error| anyhow::anyhow!("{text:?} is not an age recipient: {error}"))
            } else {
                age::ssh::Recipient::from_str(text).map(EscrowRecipient::Ssh).map_err(|error| {
                    anyhow::anyhow!("{text:?} is not an age or SSH recipient: {error:?}")
                })
            }
        })
        .collect()
}

/// The fingerprint file beside `out`.
fn fingerprint_path(out: &Path) -> PathBuf {
    let mut name = out.as_os_str().to_os_string();
    name.push(ESCROW_FINGERPRINT_SUFFIX);
    PathBuf::from(name)
}

fn refuse_existing(out: &Path) -> Result<()> {
    for path in [out.to_path_buf(), fingerprint_path(out)] {
        if std::fs::symlink_metadata(&path).is_ok() {
            bail!(
                "{} exists; the export writes new files only",
                path.display()
            );
        }
    }
    Ok(())
}

/// A new owner-only file at `path`.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)
}

/// Write `key` age-encrypted to `recipients` at `out`, and its escrow
/// fingerprint at `<out>.fingerprint`; returns the fingerprint. A partial
/// output is removed.
///
/// # Errors
///
/// When either file exists or cannot be written, or encryption fails.
pub fn export_key_to(
    key: &SymmetricKey,
    recipients: &[EscrowRecipient],
    out: &Path,
) -> Result<String> {
    refuse_existing(out)?;
    let encryptor = age::Encryptor::with_recipients(recipients.iter().map(EscrowRecipient::as_dyn))
        .context("preparing the age encryption")?;
    let written = (|| -> Result<()> {
        let file = create_private(out).with_context(|| format!("creating {}", out.display()))?;
        let mut writer = encryptor.wrap_output(file).context("writing the age header")?;
        writer.write_all(key.as_bytes()).context("encrypting the key")?;
        writer.finish().context("finishing the age file")?.sync_all()?;
        Ok(())
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(out);
        return Err(error);
    }
    let fingerprint = escrow_fingerprint(key);
    let sidecar = fingerprint_path(out);
    let written = create_private(&sidecar)
        .and_then(|mut file| file.write_all(format!("{fingerprint}\n").as_bytes()).map(|()| file))
        .and_then(|file| file.sync_all());
    if let Err(error) = written {
        let _ = std::fs::remove_file(out);
        let _ = std::fs::remove_file(&sidecar);
        return Err(anyhow::Error::new(error).context(format!("writing {}", sidecar.display())));
    }
    Ok(fingerprint)
}
