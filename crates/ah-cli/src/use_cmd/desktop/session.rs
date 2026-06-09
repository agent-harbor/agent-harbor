// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop session {bind,show}` — manage Computer-Use M10
//! per-session metadata: optional `platform_account`,
//! `platform_bindings`, and `fingerprint` fields on
//! [`DesktopSession`].
//!
//! ## Backing store
//!
//! The Computer-Use desktop runtime does not yet have a long-lived
//! session daemon that owns the [`SessionSupervisor`] in-memory map —
//! lifecycles today are bound to the lifetime of an `ah desktop` CLI
//! invocation (see `lifecycle.rs`). That means `bind` and `show`, which
//! the spec frames as durable per-session operations, need somewhere
//! to persist across invocations.
//!
//! M10 takes the same approach as `remote_view_cmd.rs`: a JSON file on
//! disk per session, keyed by `session_id`, under
//! `${AH_DESKTOP_SESSION_METADATA_DIR:-${TMPDIR}/ah-desktop-session-metadata}`.
//! Each session's metadata file contains the canonical
//! camelCase-serialized [`DesktopSession`] (with the M10 additions).
//! When the session-daemon work lands the bind/show subcommands will
//! switch to its API; the file-store path is forward compatible
//! because the JSON shape is exactly the wire format.
//!
//! ## Subcommands
//!
//! ```text
//! ah desktop session bind \
//!   --session <id> \
//!   --platform <name> \
//!   --account <id> \
//!   [--display-name <text>] \
//!   [--platform-account <os-account>] \
//!   [--locale <bcp47>] \
//!   [--timezone <iana>] \
//!   [--hostname-suffix <text>]
//!
//! ah desktop session show --session <id> [--json]
//! ```

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use ah_domain_types::desktop_session::*;
use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand};
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

#[derive(Args, Clone, Debug)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub subcommand: SessionCommands,
}

#[derive(Subcommand, Clone, Debug)]
pub enum SessionCommands {
    /// Bind the session to a third-party platform account (and
    /// optionally pin `platform_account` / `fingerprint`).
    Bind(SessionBindArgs),
    /// Show the session's stored metadata (M10 fields included).
    Show(SessionShowArgs),
}

/// `ah desktop session bind` — attach M10 metadata to a session.
#[derive(Args, Clone, Debug)]
pub struct SessionBindArgs {
    /// Session id to bind metadata to.
    #[arg(long)]
    pub session: String,

    /// Third-party platform key, e.g. `imessage`, `signal`,
    /// `kakaotalk`, `whatsapp`.
    #[arg(long)]
    pub platform: String,

    /// Stable account identifier within the platform (handle, phone
    /// number, DID, ...).
    #[arg(long)]
    pub account: String,

    /// Optional human-readable display name for inbox / UI surfaces.
    #[arg(long)]
    pub display_name: Option<String>,

    /// Opaque identifier of the local OS account hosting the session
    /// (e.g. `agent-harbor-3` on macOS, `AHAgent$` on Windows). Sets
    /// the session's `platform_account` field.
    #[arg(long)]
    pub platform_account: Option<String>,

    /// Locale (BCP-47), e.g. `en-US`. Required when populating the
    /// `fingerprint` field; ignored otherwise.
    #[arg(long)]
    pub locale: Option<String>,

    /// IANA timezone identifier, e.g. `America/Los_Angeles`. Required
    /// when populating the `fingerprint` field; ignored otherwise.
    #[arg(long)]
    pub timezone: Option<String>,

    /// Stable hostname suffix used by the desktop session — optional
    /// extra fingerprint detail.
    #[arg(long)]
    pub hostname_suffix: Option<String>,

    /// Emit JSON output instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

/// `ah desktop session show` — print stored session metadata.
#[derive(Args, Clone, Debug)]
pub struct SessionShowArgs {
    /// Session id to show metadata for.
    #[arg(long)]
    pub session: String,

    /// Emit raw JSON instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// On-disk store
// ---------------------------------------------------------------------------

/// Per-session metadata directory. Honors
/// `AH_DESKTOP_SESSION_METADATA_DIR` so nextest can isolate
/// concurrent CLI processes.
fn metadata_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_DESKTOP_SESSION_METADATA_DIR") {
        return PathBuf::from(path);
    }
    std::env::temp_dir().join("ah-desktop-session-metadata")
}

fn metadata_path(session_id: &str) -> PathBuf {
    metadata_dir().join(format!("{session_id}.json"))
}

/// Load a session's metadata file. Returns `Ok(None)` if no file
/// exists yet (for an `ah desktop session show` against a session
/// that has never been bound).
pub fn load_metadata(session_id: &str) -> Result<Option<DesktopSession>> {
    let path = metadata_path(session_id);
    if !path.exists() {
        return Ok(None);
    }
    let bytes = std::fs::read(&path)
        .with_context(|| format!("read desktop session metadata at {}", path.display()))?;
    let session: DesktopSession = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse desktop session metadata at {}", path.display()))?;
    Ok(Some(session))
}

/// Persist a session's metadata. Creates the metadata dir on demand.
pub fn save_metadata(session: &DesktopSession) -> Result<()> {
    let dir = metadata_dir();
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("create desktop session metadata dir {}", dir.display()))?;
    let path = metadata_path(&session.session_id);
    let bytes =
        serde_json::to_vec_pretty(session).context("serialize desktop session metadata to JSON")?;
    std::fs::write(&path, bytes)
        .with_context(|| format!("write desktop session metadata to {}", path.display()))?;
    Ok(())
}

/// Bind metadata to an existing session, or — if no file exists —
/// synthesize a placeholder session record so the bind is durable
/// even before the long-lived session daemon is wired in. The
/// placeholder preserves the session id, marks the state as
/// `Starting`, and leaves the substrate-specific handles empty for
/// the daemon to populate.
fn apply_bind(args: &SessionBindArgs) -> Result<DesktopSession> {
    let mut session = match load_metadata(&args.session)? {
        Some(s) => s,
        None => DesktopSession {
            session_id: args.session.clone(),
            host_id: String::new(),
            execution_mode: ExecutionMode::CurrentUser,
            owner_account: String::new(),
            display_handle: String::new(),
            accessibility_handle: String::new(),
            appium_endpoint: String::new(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: String::new(),
            state: DesktopSessionState::Starting,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        },
    };

    // Apply binding.
    session.platform_bindings.push(DesktopPlatformBinding {
        platform: args.platform.clone(),
        account_identifier: args.account.clone(),
        display_name: args.display_name.clone(),
    });

    if let Some(pa) = &args.platform_account {
        session.platform_account = Some(pa.clone());
    }

    if args.locale.is_some() || args.timezone.is_some() || args.hostname_suffix.is_some() {
        let locale = args
            .locale
            .clone()
            .ok_or_else(|| anyhow!("--locale is required when populating fingerprint"))?;
        let timezone = args
            .timezone
            .clone()
            .ok_or_else(|| anyhow!("--timezone is required when populating fingerprint"))?;
        session.fingerprint = Some(DesktopFingerprint {
            locale,
            timezone,
            hostname_suffix: args.hostname_suffix.clone(),
        });
    }

    save_metadata(&session)?;
    Ok(session)
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl SessionArgs {
    pub async fn run(self) -> Result<()> {
        match self.subcommand {
            SessionCommands::Bind(args) => args.run().await,
            SessionCommands::Show(args) => args.run().await,
        }
    }
}

impl SessionBindArgs {
    pub async fn run(self) -> Result<()> {
        let session = apply_bind(&self)?;
        if self.json {
            let s = serde_json::to_string_pretty(&session)?;
            println!("{s}");
        } else {
            println!(
                "Bound platform {} (account: {}) to session {}",
                self.platform, self.account, self.session
            );
            if let Some(pa) = &session.platform_account {
                println!("  platform_account: {pa}");
            }
            println!("  bindings: {}", session.platform_bindings.len());
            if let Some(fp) = &session.fingerprint {
                println!(
                    "  fingerprint: locale={}, timezone={}{}",
                    fp.locale,
                    fp.timezone,
                    fp.hostname_suffix
                        .as_deref()
                        .map(|s| format!(", hostname_suffix={s}"))
                        .unwrap_or_default()
                );
            }
        }
        Ok(())
    }
}

impl SessionShowArgs {
    pub async fn run(self) -> Result<()> {
        match load_metadata(&self.session)? {
            Some(session) => {
                if self.json {
                    let s = serde_json::to_string_pretty(&session)?;
                    println!("{s}");
                } else {
                    println!("Session: {}", session.session_id);
                    println!("State:   {:?}", session.state);
                    if let Some(pa) = &session.platform_account {
                        println!("Platform account: {pa}");
                    }
                    if !session.platform_bindings.is_empty() {
                        println!("Platform bindings:");
                        for (i, b) in session.platform_bindings.iter().enumerate() {
                            print!("  [{i}] {} -> {}", b.platform, b.account_identifier);
                            if let Some(dn) = &b.display_name {
                                print!(" ({dn})");
                            }
                            println!();
                        }
                    } else {
                        println!("Platform bindings: (none)");
                    }
                    if let Some(fp) = &session.fingerprint {
                        println!(
                            "Fingerprint: locale={}, timezone={}{}",
                            fp.locale,
                            fp.timezone,
                            fp.hostname_suffix
                                .as_deref()
                                .map(|s| format!(", hostname_suffix={s}"))
                                .unwrap_or_default()
                        );
                    } else {
                        println!("Fingerprint: (none)");
                    }
                }
                Ok(())
            }
            None => {
                if self.json {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "error": "no metadata stored for session",
                            "session_id": self.session,
                        }))?
                    );
                    Ok(())
                } else {
                    anyhow::bail!("No metadata stored for session {}", self.session)
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Use a per-test temp dir so concurrent nextest processes don't
    /// clobber each other's metadata files.
    fn isolated_metadata_dir() -> (tempfile::TempDir, std::ffi::OsString) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().to_path_buf();
        let prev = std::env::var_os("AH_DESKTOP_SESSION_METADATA_DIR");
        // SAFETY: tests run with single-threaded env-var access (no other
        // concurrent reader / writer touches AH_DESKTOP_SESSION_METADATA_DIR).
        unsafe { std::env::set_var("AH_DESKTOP_SESSION_METADATA_DIR", path) };
        let prev = prev.unwrap_or_default();
        (dir, prev)
    }

    #[tokio::test]
    async fn bind_creates_metadata_file_and_show_reads_it() {
        let (_dir, _prev) = isolated_metadata_dir();
        let sid = "sess-m10-bind-show";

        // Pre-bind: show errors out (no file).
        let res = SessionShowArgs {
            session: sid.to_string(),
            json: true,
        }
        .run()
        .await;
        // JSON mode reports an error in JSON and returns Ok(()).
        assert!(res.is_ok());

        // Bind: persists metadata to disk.
        SessionBindArgs {
            session: sid.to_string(),
            platform: "imessage".to_string(),
            account: "+15551234567".to_string(),
            display_name: Some("Primary".to_string()),
            platform_account: Some("agent-harbor-3".to_string()),
            locale: Some("en-US".to_string()),
            timezone: Some("America/Los_Angeles".to_string()),
            hostname_suffix: Some("ah-mac-3".to_string()),
            json: true,
        }
        .run()
        .await
        .expect("bind");

        // Show: now succeeds and the file exists.
        let stored = load_metadata(sid).expect("load").expect("metadata file exists");
        assert_eq!(stored.session_id, sid);
        assert_eq!(stored.platform_account.as_deref(), Some("agent-harbor-3"));
        assert_eq!(stored.platform_bindings.len(), 1);
        assert_eq!(stored.platform_bindings[0].platform, "imessage");
        assert_eq!(
            stored.platform_bindings[0].account_identifier,
            "+15551234567"
        );
        let fp = stored.fingerprint.expect("fingerprint set");
        assert_eq!(fp.locale, "en-US");
        assert_eq!(fp.timezone, "America/Los_Angeles");
        assert_eq!(fp.hostname_suffix.as_deref(), Some("ah-mac-3"));
    }

    #[tokio::test]
    async fn bind_appends_to_existing_session() {
        let (_dir, _prev) = isolated_metadata_dir();
        let sid = "sess-m10-multi-bind";

        // First bind.
        SessionBindArgs {
            session: sid.to_string(),
            platform: "imessage".to_string(),
            account: "+15551111111".to_string(),
            display_name: None,
            platform_account: None,
            locale: None,
            timezone: None,
            hostname_suffix: None,
            json: true,
        }
        .run()
        .await
        .expect("bind 1");

        // Second bind: appends to platform_bindings.
        SessionBindArgs {
            session: sid.to_string(),
            platform: "signal".to_string(),
            account: "+15552222222".to_string(),
            display_name: None,
            platform_account: None,
            locale: None,
            timezone: None,
            hostname_suffix: None,
            json: true,
        }
        .run()
        .await
        .expect("bind 2");

        let stored = load_metadata(sid).expect("load").expect("metadata file exists");
        assert_eq!(stored.platform_bindings.len(), 2);
        assert_eq!(stored.platform_bindings[0].platform, "imessage");
        assert_eq!(stored.platform_bindings[1].platform, "signal");
    }

    #[tokio::test]
    async fn bind_requires_locale_and_timezone_for_fingerprint() {
        let (_dir, _prev) = isolated_metadata_dir();
        let sid = "sess-m10-fp-validation";

        // Only --locale supplied — error.
        let err = SessionBindArgs {
            session: sid.to_string(),
            platform: "imessage".to_string(),
            account: "+15551234567".to_string(),
            display_name: None,
            platform_account: None,
            locale: Some("en-US".to_string()),
            timezone: None,
            hostname_suffix: None,
            json: true,
        }
        .run()
        .await
        .expect_err("expected error when fingerprint partial");
        let msg = format!("{err:#}");
        assert!(msg.contains("--timezone"), "got: {msg}");
    }
}
