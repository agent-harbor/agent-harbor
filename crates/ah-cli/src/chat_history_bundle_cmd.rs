// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah chat-history export` / `ah chat-history import`: move chat history
//! between devices of one vault as a sealed `AHH1` bundle.
//!
//! The bundle format, its verification and the import precedence rules live in
//! `ah_local_db::chat_history::bundle`; this module only connects them to the
//! vault (the identity keys in `umk.json`, opened through the normal vault
//! unlock), the history store and the files. Specified in
//! `specs/Encrypted-Chat-History-Database.md` § "Moving history between
//! devices" and `specs/CLI/chat-history.md`.

#![allow(clippy::disallowed_methods)] // The commands print their reports.

use std::path::{Path, PathBuf};

use ah_local_db::chat_history::{
    BundleError, BundleExportFilter, BundleHeader, BundleTrust, ImportAction, ImportReport,
    MAX_BUNDLE_BYTES, ParsedBundle, export_bundle_from, import_bundle_into, parse_chat_timestamp,
};
use ah_local_db::history::ChatSessionStore;
use ah_vault::Vault;
use chrono::{DateTime, Utc};
use clap::Args;
use serde_json::{Value, json};

use crate::chat_history_cmd::resolve_services;
use crate::credentials::vault_unlock;

/// Arguments for `ah chat-history export`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryExportArgs {
    /// Label of the device the bundle is meant for, recorded in the bundle
    /// for information. Any device unlocked into this vault can import it.
    #[arg(long, value_name = "LABEL")]
    pub to_device: Option<String>,

    /// File to write the bundle to (conventionally `*.ahh`).
    #[arg(long, value_name = "FILE")]
    pub output: PathBuf,

    /// Chat service to export (`chatgpt`, `claude`, `gemini`, `grok`, a
    /// comma-separated list, or `all`).
    #[arg(long, default_value = "all", value_name = "SERVICE")]
    pub service: String,

    /// Browser profile to export (profile name, account email, or `all`).
    #[arg(long, default_value = "all", value_name = "NAME")]
    pub browser_profile: String,

    /// Export only sessions updated at or after this RFC 3339 time.
    #[arg(long, value_name = "TIME")]
    pub since: Option<String>,

    /// Replace `--output` if it exists.
    #[arg(long)]
    pub force: bool,

    /// Output a JSON report.
    #[arg(long)]
    pub json: bool,
}

/// Arguments for `ah chat-history import`.
#[derive(Args, Clone, Debug)]
pub struct ChatHistoryImportArgs {
    /// The bundle to import.
    #[arg(value_name = "FILE")]
    pub file: PathBuf,

    /// Verify the bundle and report what importing it would do, without
    /// writing anything.
    #[arg(long)]
    pub dry_run: bool,

    /// Output a JSON report.
    #[arg(long)]
    pub json: bool,
}

/// A command failure with its stable code (`specs/CLI/chat-history.md`).
#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
    extra: Option<Value>,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            extra: None,
        }
    }
}

impl From<BundleError> for Failure {
    fn from(err: BundleError) -> Self {
        let extra = match &err {
            BundleError::WriteFailed {
                session_id,
                written,
                ..
            } => Some(json!({ "sessionId": session_id, "writtenBeforeFailure": written })),
            _ => None,
        };
        Self {
            code: err.code(),
            message: err.to_string(),
            extra,
        }
    }
}

/// Print `failure` (as `{"error": …}` on stdout under `--json`) and turn it
/// into the command's error, so the process exits non-zero.
fn report_failure(failure: Failure, json_output: bool) -> anyhow::Error {
    if json_output {
        let mut error = json!({ "code": failure.code, "message": failure.message });
        if let Some(Value::Object(extra)) = failure.extra {
            for (k, v) in extra {
                error[k] = v;
            }
        }
        println!("{}", json!({ "error": error }));
    }
    anyhow::anyhow!("{} ({})", failure.message, failure.code)
}

/// The vault of this device, which must exist.
fn open_vault(config: &crate::config::ConfigResult) -> Result<Vault, Failure> {
    let base = crate::config::base_config_dir(&config.paths);
    let mut credentials = ah_credentials::CredentialsConfig::from_resolved_config(
        &config.resolved_json,
        &config.provenance,
        base.clone(),
    )
    .map_err(|e| Failure::new("no-vault", format!("credentials configuration: {e:#}")))?;
    if credentials.base_config_dir.is_none() {
        credentials.base_config_dir = Some(base);
    }
    let dir = credentials
        .storage_dir()
        .map_err(|e| Failure::new("no-vault", format!("credentials storage directory: {e}")))?;
    let vault = Vault::open(&dir);
    if !vault.is_initialized() {
        return Err(Failure::new(
            "no-vault",
            "no vault on this device: chat history bundles are sealed to the vault's identity keys (run `ah login` or `ah credentials init`)",
        ));
    }
    Ok(vault)
}

/// This vault's identity public keys, read from `umk.json` (no unlock).
fn vault_trust(vault: &Vault) -> Result<BundleTrust, Failure> {
    let wrapped = vault
        .read_wrapped()
        .map_err(|e| Failure::new("no-vault", format!("read the vault identity keys: {e}")))?;
    Ok(BundleTrust {
        x25519_public: wrapped.x25519_public,
        ed25519_public: wrapped.ed25519_public,
    })
}

/// The chat-session store export and import go through (the seam both the
/// SDS8 `daemon.sqlite` and the SDS3 `history.sqlite` implement; until the
/// cutover, `daemon.sqlite`'s store, opened as before).
async fn open_store() -> Result<Box<dyn ChatSessionStore>, Failure> {
    let store = crate::chat_history_cmd::open_session_store_raw().await.map_err(|e| {
        Failure::new(
            "store-error",
            format!("open the encrypted chat history store: {e}"),
        )
    })?;
    // The open may have merged duplicate sessions (HBR6); say so on stderr.
    crate::chat_history_cmd::report_open_maintenance(store.as_ref());
    Ok(store)
}

fn format_ms(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_else(|| ms.to_string())
}

fn label_or_unnamed(label: &str) -> &str {
    if label.is_empty() { "(unnamed)" } else { label }
}

/// Write `bytes` to `path` through a private (`0600`) temporary file in the
/// same directory and a rename, so a reader never sees a partial bundle.
fn write_private_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let dir = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let name = path.file_name().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the output has no file name",
        )
    })?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Run `ah chat-history export`.
pub async fn execute_export(
    args: ChatHistoryExportArgs,
    config: &crate::config::ConfigResult,
) -> anyhow::Result<()> {
    let json_output = args.json;
    match export(args, config).await {
        Ok(()) => Ok(()),
        Err(failure) => Err(report_failure(failure, json_output)),
    }
}

async fn export(
    args: ChatHistoryExportArgs,
    config: &crate::config::ConfigResult,
) -> Result<(), Failure> {
    // Cheap checks first, so a bad argument never asks for the passphrase.
    if args.output.exists() && !args.force {
        return Err(Failure::new(
            "output-exists",
            format!(
                "{} exists (pass --force to replace it)",
                args.output.display()
            ),
        ));
    }
    let since = match args.since.as_deref() {
        Some(raw) => Some(parse_chat_timestamp(raw).ok_or_else(|| {
            Failure::new(
                "invalid-argument",
                format!("--since '{raw}' is not an RFC 3339 time"),
            )
        })?),
        None => None,
    };
    let service = args.service.trim();
    let providers = if service.eq_ignore_ascii_case("all") || service == "*" {
        None
    } else {
        Some(
            resolve_services(service)
                .map_err(|e| Failure::new("invalid-argument", format!("{e:#}")))?
                .into_iter()
                .map(|s| s.to_string())
                .collect(),
        )
    };
    let profile = args.browser_profile.trim();
    let filter = BundleExportFilter {
        providers,
        profile: (!profile.is_empty() && !profile.eq_ignore_ascii_case("all"))
            .then(|| profile.to_string()),
        since,
    };

    let mut vault = open_vault(config)?;
    let trust = vault_trust(&vault)?;
    // This device's id is a label only; a device that joined the vault
    // without a device record has none.
    let source_device = vault.read_this_device().map(|d| d.id).unwrap_or_default();
    let header = BundleHeader {
        source_device,
        recipient_device: args.to_device.clone().unwrap_or_default(),
        recipient_x25519_public: trust.x25519_public,
        signer_ed25519_public: trust.ed25519_public,
        created_at_ms: Utc::now().timestamp_millis(),
        session_count: 0,
    };
    let store = open_store().await?;
    // Unlock through the vault's configured unlock path (the passphrase from
    // `AH_VAULT_PASSPHRASE`, the OS keystore, or a prompt).
    vault_unlock::unlock_vault(&mut vault, None)
        .map_err(|e| Failure::new("vault-locked", format!("unlock the vault: {e:#}")))?;
    let exported = export_bundle_from(store.as_ref(), &filter, header.clone(), |digest| {
        vault.sign_chat_history_bundle(digest).map_err(|e| e.to_string())
    })
    .await?;
    // The builder already refused a bundle over `MAX_BUNDLE_BYTES`, so every
    // file export writes can be imported.
    write_private_atomically(&args.output, &exported.bytes)
        .map_err(|e| Failure::new("io-error", format!("write {}: {e}", args.output.display())))?;

    if args.json {
        println!(
            "{}",
            json!({
                "file": args.output.display().to_string(),
                "bytes": exported.bytes.len(),
                "sessionCount": exported.session_count,
                "withSourceCount": exported.with_source_count,
                "sourceDevice": header.source_device,
                "recipientDevice": header.recipient_device,
                "createdAt": format_ms(header.created_at_ms),
            })
        );
    } else {
        println!(
            "Exported {} sessions ({} with source captures) to {} ({} bytes), for any device of this vault{}.",
            exported.session_count,
            exported.with_source_count,
            args.output.display(),
            exported.bytes.len(),
            args.to_device
                .as_deref()
                .map(|d| format!(" (intended for {d})"))
                .unwrap_or_default(),
        );
    }
    Ok(())
}

/// Run `ah chat-history import`.
pub async fn execute_import(
    args: ChatHistoryImportArgs,
    config: &crate::config::ConfigResult,
) -> anyhow::Result<()> {
    let json_output = args.json;
    match import(args, config).await {
        Ok(()) => Ok(()),
        Err(failure) => Err(report_failure(failure, json_output)),
    }
}

async fn import(
    args: ChatHistoryImportArgs,
    config: &crate::config::ConfigResult,
) -> Result<(), Failure> {
    let io_error =
        |e: std::io::Error| Failure::new("io-error", format!("read {}: {e}", args.file.display()));
    // Refuse an oversized file before reading any of it.
    let size = std::fs::metadata(&args.file).map_err(io_error)?.len();
    if size > MAX_BUNDLE_BYTES {
        return Err(BundleError::TooLarge {
            size,
            limit: MAX_BUNDLE_BYTES,
        }
        .into());
    }
    // Read at most one byte past the cap, so a file that grows after the
    // size check still cannot make import allocate more than the cap; the
    // parser then rejects it as too large.
    let mut bytes = Vec::new();
    {
        use std::io::Read as _;
        std::fs::File::open(&args.file)
            .map_err(io_error)?
            .take(MAX_BUNDLE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(io_error)?;
    }
    let parsed = ParsedBundle::parse(&bytes)?;

    let mut vault = open_vault(config)?;
    let trust = vault_trust(&vault)?;
    // The vault is unlocked only once the recipient key, the signer key and
    // the signature have been checked, so a bundle of another vault is
    // rejected without asking for a passphrase.
    let mut unlock_failure: Option<String> = None;
    let verified = parsed.verify(&trust, |wrapped| {
        if let Err(e) = vault_unlock::unlock_vault(&mut vault, None) {
            unlock_failure = Some(format!("unlock the vault: {e:#}"));
            return Err("the vault is locked".to_string());
        }
        vault.unwrap_with_identity(wrapped).map_err(|e| e.to_string())
    });
    let verified = match verified {
        Ok(verified) => verified,
        Err(BundleError::KeyUnwrap(_)) if unlock_failure.is_some() => {
            return Err(Failure::new(
                "vault-locked",
                unlock_failure.unwrap_or_default(),
            ));
        }
        Err(err) => return Err(err.into()),
    };

    // Every check passed; only now is the store opened for writing.
    let store = open_store().await?;
    let report = import_bundle_into(store.as_ref(), &verified, args.dry_run).await?;
    print_import_report(&args, verified.header(), &report);
    Ok(())
}

fn print_import_report(args: &ChatHistoryImportArgs, header: &BundleHeader, report: &ImportReport) {
    let skipped = report.unchanged + report.older + report.kept_captured + report.account_conflict;
    if args.json {
        let sessions: Vec<Value> = report
            .sessions
            .iter()
            .map(|s| match s.action {
                ImportAction::Inserted => {
                    json!({ "sessionId": s.session_id, "action": "inserted" })
                }
                ImportAction::Updated => json!({ "sessionId": s.session_id, "action": "updated" }),
                ImportAction::Skipped(reason) => json!({
                    "sessionId": s.session_id,
                    "action": "skipped",
                    "reason": reason.as_str(),
                }),
            })
            .collect();
        println!(
            "{}",
            json!({
                "file": args.file.display().to_string(),
                "dryRun": report.dry_run,
                "sourceDevice": header.source_device,
                "recipientDevice": header.recipient_device,
                "createdAt": format_ms(header.created_at_ms),
                "sessionCount": header.session_count,
                "inserted": report.inserted,
                "updated": report.updated,
                "skipped": {
                    "total": skipped,
                    "unchanged": report.unchanged,
                    "older": report.older,
                    "keptCaptured": report.kept_captured,
                    "accountConflict": report.account_conflict,
                },
                "sessions": sessions,
            })
        );
    } else {
        println!(
            "{} {} from device {} (created {}): inserted={} updated={} skipped={} (unchanged={} older={} kept-captured={} account-conflict={})",
            if report.dry_run {
                "Would import"
            } else {
                "Imported"
            },
            args.file.display(),
            label_or_unnamed(&header.source_device),
            format_ms(header.created_at_ms),
            report.inserted,
            report.updated,
            skipped,
            report.unchanged,
            report.older,
            report.kept_captured,
            report.account_conflict,
        );
    }
}
