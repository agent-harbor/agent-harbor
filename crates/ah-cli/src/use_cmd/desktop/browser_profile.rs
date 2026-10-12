// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop profile-{create,login}` — agent-owned browser profile
//! materialization and login continuation on Linux.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use anyhow::Result;
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Create a new agent-owned browser profile directory.
#[derive(Args, Clone, Debug)]
pub struct ProfileCreateArgs {
    /// Browser engine to create the profile for.
    #[arg(long, default_value = "chromium")]
    pub browser: String,

    /// Session ID to scope the profile to.  Defaults to $AH_SESSION_ID or a
    /// random UUID.
    #[arg(long, env = "AH_SESSION_ID")]
    pub session_id: Option<String>,

    /// Override the base directory for profile storage.
    /// Default: $XDG_DATA_HOME/agent-browser-profiles
    #[arg(long)]
    pub base_dir: Option<String>,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

/// Start a login-continuation workflow: open a URL in the agent-owned
/// browser profile so a user can authenticate via RustDesk.
#[derive(Args, Clone, Debug)]
pub struct ProfileLoginArgs {
    /// URL to navigate to for login.
    #[arg(long)]
    pub url: String,

    /// Profile ID to use.  If omitted the most recent profile is used.
    #[arg(long)]
    pub profile_id: Option<String>,

    /// Session ID.
    #[arg(long, env = "AH_SESSION_ID")]
    pub session_id: Option<String>,

    /// Browser engine.
    #[arg(long, default_value = "chromium")]
    pub browser: String,

    /// Use basic password store (avoids keyring dependency on headless Linux).
    #[arg(long, default_value_t = true)]
    pub password_store_basic: bool,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,
}

// ---------------------------------------------------------------------------
// Implementation
// ---------------------------------------------------------------------------

impl ProfileCreateArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("agent-owned browser profile creation is only implemented for Linux");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use ah_domain_types::browser_profile::{AgentBrowserProfile, ProfileState};

        let session_id = self.session_id.clone().unwrap_or_else(uuid_v4_string);

        let browser = parse_browser_engine(&self.browser)?;

        let base = self.base_dir.clone().unwrap_or_else(default_profile_base_dir);

        let profile_id = format!(
            "{}-{}",
            engine_dir_name(&browser),
            crate::session_id_resolve::short_session_id(&session_id)
        );
        let profile_dir = format!("{}/{}/{}", base, session_id, engine_dir_name(&browser));

        // Create the directory tree.
        std::fs::create_dir_all(&profile_dir)?;

        let profile = AgentBrowserProfile {
            profile_id: profile_id.clone(),
            session_id: session_id.clone(),
            owner_account: whoami(),
            browser,
            profile_dir: profile_dir.clone(),
            state: ProfileState::Uninitialized,
        };

        if self.json {
            println!("{}", serde_json::to_string_pretty(&profile)?);
        } else {
            eprintln!("Created agent-owned browser profile");
            eprintln!("  profile_id : {}", profile.profile_id);
            eprintln!("  session_id : {}", profile.session_id);
            eprintln!("  browser    : {:?}", profile.browser);
            eprintln!("  profile_dir: {}", profile.profile_dir);
        }

        Ok(())
    }
}

impl ProfileLoginArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("login continuation is only implemented for Linux");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use ah_domain_types::browser_profile::{LoginContinuationResponse, LoginContinuationState};

        let session_id = self.session_id.clone().unwrap_or_else(uuid_v4_string);

        let browser = parse_browser_engine(&self.browser)?;

        let base = default_profile_base_dir();
        let profile_dir = format!("{}/{}/{}", base, session_id, engine_dir_name(&browser));

        // Ensure the profile directory exists (create if needed).
        std::fs::create_dir_all(&profile_dir)?;

        let profile_id = self.profile_id.clone().unwrap_or_else(|| {
            format!(
                "{}-{}",
                engine_dir_name(&browser),
                crate::session_id_resolve::short_session_id(&session_id)
            )
        });

        // Build the browser command.
        let browser_bin = match browser {
            ah_domain_types::browser_profile::BrowserEngine::Chromium => "chromium",
            ah_domain_types::browser_profile::BrowserEngine::Electron => "electron",
        };

        let mut cmd = tokio::process::Command::new(browser_bin);
        cmd.arg(format!("--user-data-dir={}", profile_dir));

        if self.password_store_basic {
            cmd.arg("--password-store=basic");
        }

        cmd.arg(&self.url);

        // Print the login-continuation response: WaitingForUser state.
        let response = LoginContinuationResponse {
            session_id: session_id.clone(),
            profile_id: profile_id.clone(),
            state: LoginContinuationState::WaitingForUser,
        };

        if self.json {
            println!("{}", serde_json::to_string_pretty(&response)?);
        } else {
            eprintln!("Login continuation started");
            eprintln!("  session_id : {}", response.session_id);
            eprintln!("  profile_id : {}", response.profile_id);
            eprintln!("  url        : {}", self.url);
            eprintln!("  state      : waiting_for_user");
            eprintln!();
            eprintln!(
                "Connect via RustDesk to complete authentication, then the browser will retain the session."
            );
        }

        // Launch the browser (detached — we don't wait for exit here).
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());
        let _child = cmd.spawn().map_err(|e| {
            anyhow::anyhow!("failed to launch {}: {} (is it installed?)", browser_bin, e)
        })?;

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn parse_browser_engine(s: &str) -> Result<ah_domain_types::browser_profile::BrowserEngine> {
    match s.to_lowercase().as_str() {
        "chromium" | "chrome" => Ok(ah_domain_types::browser_profile::BrowserEngine::Chromium),
        "electron" => Ok(ah_domain_types::browser_profile::BrowserEngine::Electron),
        other => anyhow::bail!("unsupported browser engine: {other}"),
    }
}

#[cfg(target_os = "linux")]
fn engine_dir_name(engine: &ah_domain_types::browser_profile::BrowserEngine) -> &'static str {
    match engine {
        ah_domain_types::browser_profile::BrowserEngine::Chromium => "chromium",
        ah_domain_types::browser_profile::BrowserEngine::Electron => "electron",
    }
}

#[cfg(target_os = "linux")]
fn default_profile_base_dir() -> String {
    if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
        format!("{}/agent-browser-profiles", xdg)
    } else if let Ok(home) = std::env::var("HOME") {
        format!("{}/.local/share/agent-browser-profiles", home)
    } else {
        "/tmp/agent-browser-profiles".to_string()
    }
}

#[cfg(target_os = "linux")]
fn whoami() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

#[cfg(target_os = "linux")]
fn uuid_v4_string() -> String {
    // Minimal UUID v4 without pulling in the uuid crate.
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{:032x}", t)
}
