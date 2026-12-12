// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah credentials aws add|show|rotate`: the vault account credential of kind
//! `aws-provisioner` (`specs/Cloud-VM-AWS-Account-Contract.md` AWC-AREQ2).
//!
//! The credential is a sealed named service credential of the personal vault
//! (service `aws`), so it needs no commands of its own for the rest of its
//! life: `ah credentials push` and `pull` sync it like every sealed object,
//! `ah credentials list --services` lists it and `ah credentials remove
//! --service aws --credential <name>` deletes it. This module adds what the
//! kind needs that a plain secret does not: its metadata on the way in, a
//! `show` that prints the metadata and never the secret, and `rotate`.
//!
//! The secret half is never taken from a command-line flag (it would sit in
//! the process list): it comes from the environment variable named below, from
//! standard input with `--secret-stdin`, or from a private-key file.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use std::io::Read as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_cloud_vm::aws_credentials::AwsEnvironment;
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, DEFAULT_CREDENTIAL_NAME, ProvisionerMaterial, ProvisionerMetadata,
    ProvisionerStore, Secret, VaultProvisionerStore,
};
use ah_cloud_vm::aws_roles_anywhere::X509Identity;
use ah_cloud_vm::aws_rotation::{
    RotationError, RotationOptions, RotationOutcome, rotate_static_key,
};
use ah_credentials::CredentialsConfig;
use anyhow::{Context as _, Result, anyhow, bail};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use clap::{Args, Subcommand};
use serde_json::json;

/// The environment variable that carries a static key's secret half.
pub const SECRET_ACCESS_KEY_ENV: &str = "AH_AWS_SECRET_ACCESS_KEY";

/// The credential kinds `ah credentials push --kind` can seal from stdin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum PushKind {
    /// An AWS provisioner credential.
    #[value(name = "aws-provisioner")]
    AwsProvisioner,
}

/// The stdin document of `ah credentials push --kind aws-provisioner
/// --from-stdin`: the static key, or the Roles Anywhere certificate.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct StdinDocument {
    account_id: String,
    role_arn: String,
    #[serde(default = "default_region")]
    region: String,
    access_key_id: Option<String>,
    secret_access_key: Option<String>,
    certificate_pem: Option<String>,
    private_key_pem: Option<String>,
    trust_anchor_arn: Option<String>,
    profile_arn: Option<String>,
}

fn default_region() -> String {
    "us-east-1".to_string()
}

/// Build the credential `label` from the stdin document `text`.
pub fn credential_from_stdin_document(
    label: &str,
    text: &str,
    now: DateTime<Utc>,
) -> Result<AwsProvisionerCredential> {
    let doc: StdinDocument = serde_json::from_str(text)
        .map_err(|e| anyhow!("stdin is not the aws-provisioner JSON document: {e}"))?;
    let (material, key_id) = match (
        doc.certificate_pem,
        doc.private_key_pem,
        doc.access_key_id,
        doc.secret_access_key,
    ) {
        (Some(cert), Some(key), None, None) => {
            let key = Secret::new(key);
            let serial = X509Identity::from_pem(&cert, &key)
                .map_err(|e| anyhow!("{e}"))?
                .serial()
                .to_string();
            (
                ProvisionerMaterial::Certificate {
                    certificate_pem: cert,
                    trust_anchor_arn: doc.trust_anchor_arn.unwrap_or_default(),
                    profile_arn: doc.profile_arn.unwrap_or_default(),
                    private_key_pem: key,
                },
                serial,
            )
        }
        (None, None, Some(id), Some(secret)) => (
            ProvisionerMaterial::StaticKey {
                access_key_id: id.clone(),
                secret_access_key: Secret::new(secret),
            },
            id,
        ),
        _ => bail!(
            "the document must carry either access_key_id and secret_access_key, or \
             certificate_pem and private_key_pem (with trust_anchor_arn and profile_arn), not a mix"
        ),
    };
    let credential = AwsProvisionerCredential {
        name: label.to_string(),
        metadata: ProvisionerMetadata {
            account_id: doc.account_id,
            role_arn: doc.role_arn,
            region: doc.region,
            key_id,
            created_at: now,
            rotated_at: None,
        },
        material,
    };
    credential.validate()?;
    Ok(credential)
}

/// The sealing half of `ah credentials push --kind <kind> --account <label>
/// --from-stdin`: read the document from standard input, validate it, and
/// (unless `dry_run`) seal it into the vault; the ordinary push follows.
pub fn seal_for_push(
    config: &CredentialsConfig,
    kind: PushKind,
    accounts: &[String],
    passphrase: Option<String>,
    dry_run: bool,
    json_output: bool,
) -> Result<()> {
    let PushKind::AwsProvisioner = kind;
    let [label] = accounts else {
        bail!(
            "--kind aws-provisioner needs exactly one --account <label>, the vault credential's name"
        );
    };
    let mut text = zeroize::Zeroizing::new(String::new());
    std::io::stdin()
        .read_to_string(&mut text)
        .context("reading the credential from stdin")?;
    let credential = credential_from_stdin_document(label, &text, Utc::now())?;
    if dry_run {
        return Ok(());
    }
    open_store(config, passphrase)?.put(&credential)?;
    print_added(&credential, json_output)
}

/// `ah credentials aws …`.
#[derive(Debug, Clone, Subcommand)]
pub enum AwsCommands {
    /// Seal an `aws-provisioner` credential: an IAM user's access key (the
    /// secret from `AH_AWS_SECRET_ACCESS_KEY` or `--secret-stdin`), or with
    /// `--certificate-file` a Roles Anywhere certificate and key. Replaces a
    /// credential of the same name.
    Add(AwsAddArgs),
    /// Print an `aws-provisioner` credential's metadata (account id, role ARN,
    /// region, key id, created and rotated times). Never prints the secret.
    Show(AwsShowArgs),
    /// Rotate the credential's access key: create a replacement through the
    /// user's own `iam:CreateAccessKey` permission, verify it with STS, replace
    /// the vault entry and delete the old key. A failure keeps the old key.
    Rotate(AwsRotateArgs),
}

/// Options of `ah credentials aws add`.
#[derive(Debug, Clone, Args)]
pub struct AwsAddArgs {
    /// The credential's name in the vault.
    #[arg(default_value = DEFAULT_CREDENTIAL_NAME)]
    pub name: String,
    /// The 12-digit AWS account id the provisioner role lives in.
    #[arg(long)]
    pub account_id: String,
    /// The provisioner role's ARN.
    #[arg(long)]
    pub role_arn: String,
    /// The region sessions are minted in.
    #[arg(long, default_value = "us-east-1")]
    pub region: String,
    /// The access key id (`AKIA…`) of a static key.
    #[arg(long, conflicts_with = "certificate_file")]
    pub access_key_id: Option<String>,
    /// Read the secret access key from standard input instead of
    /// `AH_AWS_SECRET_ACCESS_KEY`.
    #[arg(long, conflicts_with = "certificate_file")]
    pub secret_stdin: bool,
    /// A Roles Anywhere certificate (PEM).
    #[arg(long, requires_all = ["private_key_file", "trust_anchor_arn", "profile_arn"])]
    pub certificate_file: Option<PathBuf>,
    /// The certificate's private key (PEM).
    #[arg(long)]
    pub private_key_file: Option<PathBuf>,
    /// The Roles Anywhere trust anchor ARN.
    #[arg(long)]
    pub trust_anchor_arn: Option<String>,
    /// The Roles Anywhere profile ARN.
    #[arg(long)]
    pub profile_arn: Option<String>,
    /// Vault passphrase (flag, then `AH_VAULT_PASSPHRASE`, then a prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
}

/// Options of `ah credentials aws show`.
#[derive(Debug, Clone, Args)]
pub struct AwsShowArgs {
    /// The credential's name in the vault.
    #[arg(default_value = DEFAULT_CREDENTIAL_NAME)]
    pub name: String,
    /// Vault passphrase (flag, then `AH_VAULT_PASSPHRASE`, then a prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
}

/// Options of `ah credentials aws rotate`.
#[derive(Debug, Clone, Args)]
pub struct AwsRotateArgs {
    /// The credential's name in the vault.
    #[arg(default_value = DEFAULT_CREDENTIAL_NAME)]
    pub name: String,
    /// Rotate only when the key is older than this many days (the hook for a
    /// scheduled rotation); younger keys are left alone.
    #[arg(long, value_name = "DAYS")]
    pub max_age_days: Option<u32>,
    /// Vault passphrase (flag, then `AH_VAULT_PASSPHRASE`, then a prompt).
    #[arg(long)]
    pub vault_passphrase: Option<String>,
}

/// Run one `ah credentials aws` command.
pub async fn run(
    config: &CredentialsConfig,
    command: AwsCommands,
    json_output: bool,
) -> Result<()> {
    match command {
        AwsCommands::Add(args) => {
            let secret = read_secret_half(&args)?;
            let store = open_store(config, args.vault_passphrase.clone())?;
            let credential = build_credential(&args, secret, Utc::now())?;
            store.put(&credential)?;
            print_added(&credential, json_output)
        }
        AwsCommands::Show(args) => {
            let store = open_store(config, args.vault_passphrase.clone())?;
            let credential = store.load(&args.name)?;
            println!("{}", render_show(&credential, json_output)?);
            Ok(())
        }
        AwsCommands::Rotate(args) => {
            let store = open_store(config, args.vault_passphrase.clone())?;
            let request_time =
                Utc::now() - ChronoDuration::days(i64::from(args.max_age_days.unwrap_or(0)));
            let name = args.name.clone();
            // Rotation makes blocking HTTP calls and sleeps between verification
            // attempts, so it runs off the async runtime's threads.
            let outcome = tokio::task::spawn_blocking(move || {
                rotate_static_key(
                    &*store,
                    &name,
                    request_time,
                    &AwsEnvironment::from_process(),
                    &RotationOptions::default(),
                )
            })
            .await
            .map_err(|e| anyhow!("the rotation task failed: {e}"))?;
            print_rotation(&args.name, outcome, json_output)
        }
    }
}

fn open_store(
    config: &CredentialsConfig,
    passphrase: Option<String>,
) -> Result<Arc<VaultProvisionerStore>> {
    let vault = super::service_credentials::open_unlocked_vault(config, passphrase)?;
    Ok(Arc::new(VaultProvisionerStore::new(vault)))
}

/// The secret half of the new credential: the environment, standard input or
/// the private-key file. Never a flag.
fn read_secret_half(args: &AwsAddArgs) -> Result<Secret> {
    if let Some(path) = &args.private_key_file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading the private key {}", path.display()))?;
        return Ok(Secret::new(text));
    }
    if args.secret_stdin {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("reading the secret access key from stdin")?;
        return Ok(Secret::new(text.trim().to_string()));
    }
    match ah_proc_contain::server_secrets::var(SECRET_ACCESS_KEY_ENV) {
        Ok(v) if !v.trim().is_empty() => Ok(Secret::new(v.trim().to_string())),
        _ => bail!(
            "the secret access key is not set: export {SECRET_ACCESS_KEY_ENV} or pass --secret-stdin \
             (it is never taken from a flag)"
        ),
    }
}

/// Assemble and validate the credential `args` describe.
pub fn build_credential(
    args: &AwsAddArgs,
    secret: Secret,
    now: DateTime<Utc>,
) -> Result<AwsProvisionerCredential> {
    let (material, key_id) = match &args.certificate_file {
        Some(cert_path) => {
            let certificate_pem = std::fs::read_to_string(cert_path)
                .with_context(|| format!("reading the certificate {}", cert_path.display()))?;
            // The pair must be usable: load it once, which also yields the
            // certificate's serial, the key id of this shape.
            let identity =
                X509Identity::from_pem(&certificate_pem, &secret).map_err(|e| anyhow!("{e}"))?;
            let serial = identity.serial().to_string();
            (
                ProvisionerMaterial::Certificate {
                    certificate_pem,
                    trust_anchor_arn: args.trust_anchor_arn.clone().unwrap_or_default(),
                    profile_arn: args.profile_arn.clone().unwrap_or_default(),
                    private_key_pem: secret,
                },
                serial,
            )
        }
        None => {
            let id = args
                .access_key_id
                .clone()
                .ok_or_else(|| anyhow!("--access-key-id is required for a static key"))?;
            (
                ProvisionerMaterial::StaticKey {
                    access_key_id: id.clone(),
                    secret_access_key: secret,
                },
                id,
            )
        }
    };
    let credential = AwsProvisionerCredential {
        name: args.name.clone(),
        metadata: ProvisionerMetadata {
            account_id: args.account_id.clone(),
            role_arn: args.role_arn.clone(),
            region: args.region.clone(),
            key_id,
            created_at: now,
            rotated_at: None,
        },
        material,
    };
    credential.validate()?;
    Ok(credential)
}

fn print_added(credential: &AwsProvisionerCredential, json_output: bool) -> Result<()> {
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": "sealed",
                "credential": credential.show(),
            }))?
        );
    } else {
        println!(
            "Sealed aws-provisioner credential '{}' (account {}, role {}, key id {}) into the vault.",
            credential.name,
            credential.metadata.account_id,
            credential.metadata.role_arn,
            credential.metadata.key_id
        );
    }
    Ok(())
}

/// The text `show` prints: metadata only.
pub fn render_show(credential: &AwsProvisionerCredential, json_output: bool) -> Result<String> {
    let value = credential.show();
    if json_output {
        return Ok(serde_json::to_string_pretty(&value)?);
    }
    let field = |k: &str| value.get(k).and_then(|v| v.as_str()).unwrap_or("-").to_string();
    let mut lines = vec![
        format!("aws-provisioner credential '{}'", credential.name),
        format!("  account id: {}", field("account_id")),
        format!("  role ARN:   {}", field("role_arn")),
        format!("  region:     {}", field("region")),
        format!("  auth:       {}", field("auth")),
        format!("  key id:     {}", field("key_id")),
        format!("  created:    {}", field("created_at")),
        format!("  rotated:    {}", field("rotated_at")),
    ];
    if value.get("trust_anchor_arn").is_some() {
        lines.push(format!("  trust anchor: {}", field("trust_anchor_arn")));
        lines.push(format!("  profile:      {}", field("profile_arn")));
    }
    Ok(lines.join("\n"))
}

fn print_rotation(
    name: &str,
    outcome: Result<RotationOutcome, RotationError>,
    json_output: bool,
) -> Result<()> {
    match outcome {
        Ok(RotationOutcome::NotNeeded { last_change }) => {
            let at = last_change.to_rfc3339();
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "unchanged", "name": name, "last_change": at,
                    }))?
                );
            } else {
                println!("aws-provisioner credential '{name}' changed at {at}; nothing to rotate.");
            }
            Ok(())
        }
        Ok(RotationOutcome::Rotated {
            old_key_id,
            new_key_id,
            old_key_deleted,
            cleanup_error,
        }) => {
            if json_output {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "rotated", "name": name, "old_key_id": old_key_id,
                        "new_key_id": new_key_id, "old_key_deleted": old_key_deleted,
                        "cleanup_error": cleanup_error,
                    }))?
                );
            } else {
                println!(
                    "Rotated aws-provisioner credential '{name}': {old_key_id} -> {new_key_id}."
                );
                if let Some(err) = &cleanup_error {
                    eprintln!(
                        "warning: the old key {old_key_id} could not be deleted ({err}); it is still \
                         valid until deleted by hand"
                    );
                }
            }
            Ok(())
        }
        // The vault still holds the old key in every error case.
        Err(e) => Err(anyhow!("rotation of '{name}' failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> AwsAddArgs {
        AwsAddArgs {
            name: "prov".into(),
            account_id: "123456789012".into(),
            role_arn: "arn:aws:iam::123456789012:role/ah-provisioner".into(),
            region: "us-east-1".into(),
            access_key_id: Some("AKIAHARBORPROV2026XQ".into()),
            secret_stdin: false,
            certificate_file: None,
            private_key_file: None,
            trust_anchor_arn: None,
            profile_arn: None,
            vault_passphrase: None,
        }
    }

    #[test]
    fn show_prints_metadata_and_never_the_secret_half() {
        let secret = "abcdefghijklmnopqrstuvwxyz0123456789ABCD";
        let cred = build_credential(&args(), Secret::new(secret), Utc::now()).unwrap();
        for json_output in [false, true] {
            let text = render_show(&cred, json_output).unwrap();
            assert!(!text.contains(secret), "{text}");
            assert!(
                text.contains("123456789012") && text.contains("AKIAHARBORPROV2026XQ"),
                "{text}"
            );
        }
    }

    #[test]
    fn the_stdin_document_builds_a_static_key_and_refuses_a_mix() {
        let ok = serde_json::json!({
            "account_id": "123456789012",
            "role_arn": "arn:aws:iam::123456789012:role/ah-provisioner",
            "access_key_id": "AKIAHARBORPROV2026XQ",
            "secret_access_key": "abcdefghijklmnopqrstuvwxyz0123456789ABCD",
        })
        .to_string();
        let cred = credential_from_stdin_document("prov", &ok, Utc::now()).unwrap();
        assert_eq!(cred.metadata.key_id, "AKIAHARBORPROV2026XQ");
        assert_eq!(cred.metadata.region, "us-east-1");
        let mixed = ok.replace('}', ",\"certificate_pem\":\"x\"}");
        assert!(credential_from_stdin_document("prov", &mixed, Utc::now()).is_err());
        let err = credential_from_stdin_document("prov", "not json", Utc::now()).unwrap_err();
        assert!(!err.to_string().contains("abcdefghijkl"));
    }

    #[test]
    fn a_static_key_needs_its_key_id_and_a_valid_shape() {
        let mut a = args();
        a.access_key_id = None;
        assert!(build_credential(&a, Secret::new("x".repeat(40)), Utc::now()).is_err());
        let err = build_credential(&args(), Secret::new("short"), Utc::now()).unwrap_err();
        assert!(err.to_string().contains("40 characters"), "{err}");
    }
}
