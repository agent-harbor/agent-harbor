// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah desktop {launch,list-apps}` — convenience subcommands.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout/stderr

use anyhow::Result;
use clap::Args;

// ---------------------------------------------------------------------------
// CLI args
// ---------------------------------------------------------------------------

/// Launch an application and wait for it to appear in the accessibility tree.
#[derive(Args, Clone, Debug)]
pub struct LaunchArgs {
    /// Command to execute (e.g., "firefox", "gedit").
    pub command: String,

    /// Arguments to pass to the command.
    #[arg(trailing_var_arg = true)]
    pub args: Vec<String>,

    /// Timeout in seconds to wait for the app to appear in the tree.
    #[arg(long, default_value = "15")]
    pub timeout: u64,

    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint.
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

/// List running applications with their accessibility status.
#[derive(Args, Clone, Debug)]
pub struct ListAppsArgs {
    /// Output in JSON format.
    #[arg(long)]
    pub json: bool,

    /// Existing desktop session ID or friendly name.
    #[arg(long)]
    pub session: Option<String>,

    /// Create a fresh desktop lifecycle session before running the command.
    #[arg(long = "new")]
    pub new_session: bool,

    /// Appium server endpoint.
    #[arg(long, default_value = "http://127.0.0.1:4723")]
    pub endpoint: String,
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

impl LaunchArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop launch is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        use ah_domain_types::desktop_protocol::DesktopResult;
        use std::time::{Duration, Instant};

        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;

        if !target.is_mock() {
            let command_line = shell_words::join(
                std::iter::once(self.command.as_str()).chain(self.args.iter().map(String::as_str)),
            );
            let client = super::tree::appium_client::AppiumClient::new(target.endpoint());
            client.check_status().await?;
            let created = client.create_session_details(Some(&command_line)).await?;

            if self.json {
                let dr = DesktopResult {
                    session_id: target.entity.id.clone(),
                    command: "desktop_launch".into(),
                    success: true,
                    data: Some(serde_json::json!({
                        "launched": self.command,
                        "args": self.args,
                        "command_line": command_line,
                        "webdriver_session_id": created.session_id,
                        "app_name": created.app_name,
                    })),
                    error: None,
                };
                println!("{}", serde_json::to_string_pretty(&dr)?);
            } else {
                println!(
                    "Application '{}' appeared in the tree.",
                    created.app_name.unwrap_or(command_line)
                );
            }
            return Ok(());
        }

        // 1. Spawn the process (detached).
        let mut cmd = tokio::process::Command::new(&self.command);
        cmd.args(&self.args);
        // Don't inherit stdin so the child doesn't block waiting for input.
        cmd.stdin(std::process::Stdio::null());
        cmd.stdout(std::process::Stdio::null());
        cmd.stderr(std::process::Stdio::null());

        let child = cmd
            .spawn()
            .map_err(|e| anyhow::anyhow!("Failed to launch '{}': {}", self.command, e))?;

        let pid = child.id().unwrap_or(0);

        if !self.json {
            eprintln!(
                "Launched '{}' (pid {}), waiting up to {}s for it to appear in the tree...",
                self.command, pid, self.timeout
            );
        }

        // 2. Poll the accessibility tree until we see an application
        //    whose name matches the command (case-insensitive substring).
        let deadline = Instant::now() + Duration::from_secs(self.timeout);
        let poll_interval = Duration::from_millis(500);
        let search_name = self.command.to_lowercase();

        loop {
            if let Ok(apps) = list_apps_from_target(&target).await {
                if let Some(found) =
                    apps.iter().find(|a| a.name.to_lowercase().contains(&search_name))
                {
                    if self.json {
                        let dr = DesktopResult {
                            session_id: target.entity.id.clone(),
                            command: "desktop_launch".into(),
                            success: true,
                            data: Some(serde_json::json!({
                                "launched": self.command,
                                "pid": pid,
                                "app_name": found.name,
                                "app_role": found.role,
                            })),
                            error: None,
                        };
                        println!("{}", serde_json::to_string_pretty(&dr)?);
                    } else {
                        println!(
                            "Application '{}' appeared in the tree (role: {}).",
                            found.name, found.role
                        );
                    }
                    return Ok(());
                }
            }

            if Instant::now() >= deadline {
                if self.json {
                    let dr = DesktopResult {
                        session_id: target.entity.id.clone(),
                        command: "desktop_launch".into(),
                        success: false,
                        data: Some(serde_json::json!({
                            "launched": self.command,
                            "pid": pid,
                        })),
                        error: Some(ah_domain_types::desktop_protocol::DesktopError {
                            session_id: target.entity.id.clone(),
                            source: "launch".into(),
                            capability: "tree.read".into(),
                            code: "LAUNCH_TIMEOUT".into(),
                            message: format!(
                                "App '{}' did not appear in the tree within {}s",
                                self.command, self.timeout
                            ),
                            recovery_hint: "The app may have started but is not exposing accessibility. Check with 'ah desktop tree'.".into(),
                        }),
                    };
                    println!("{}", serde_json::to_string_pretty(&dr)?);
                    anyhow::bail!(
                        "App '{}' did not appear in the tree within {}s",
                        self.command,
                        self.timeout
                    );
                } else {
                    anyhow::bail!(
                        "Timeout after {}s: '{}' did not appear in the accessibility tree. \
                         The process was launched (pid {}) but may not expose accessibility.",
                        self.timeout,
                        self.command,
                        pid,
                    );
                }
            }

            tokio::time::sleep(poll_interval).await;
        }
    }
}

impl ListAppsArgs {
    pub async fn run(self) -> Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self;
            anyhow::bail!("desktop list-apps is only implemented for Linux in this milestone");
        }

        #[cfg(target_os = "linux")]
        {
            self.run_linux().await
        }
    }

    #[cfg(target_os = "linux")]
    async fn run_linux(&self) -> Result<()> {
        let target = super::session::resolve_or_create_target_session(
            self.session.as_deref(),
            self.new_session,
            &self.endpoint,
        )
        .await?;
        let apps = list_apps_from_target(&target).await?;

        if self.json {
            println!("{}", serde_json::to_string_pretty(&apps)?);
        } else {
            if apps.is_empty() {
                println!("No applications found in the accessibility tree.");
            } else {
                println!("{:<30} {:<20} STATES", "NAME", "ROLE");
                println!("{}", "-".repeat(70));
                for app in &apps {
                    let states = if app.states.is_empty() {
                        "-".to_string()
                    } else {
                        app.states.join(", ")
                    };
                    println!("{:<30} {:<20} {}", app.name, app.role, states);
                }
                println!("\n{} application(s) found.", apps.len());
            }
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// A summary of a running application from the tree.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: String,
    pub role: String,
    pub states: Vec<String>,
    pub child_count: usize,
}

/// Fetch the accessibility tree and extract top-level application nodes.
#[cfg(target_os = "linux")]
async fn list_apps_from_target(
    target: &super::session::DesktopTargetSession,
) -> Result<Vec<AppInfo>> {
    use super::tree::appium_client::AppiumClient;

    if target.is_mock() {
        let tree = super::session::mock_tree(target);
        return Ok(vec![AppInfo {
            name: tree.name,
            role: tree.role,
            states: tree.states,
            child_count: tree.children.len(),
        }]);
    }

    let client = AppiumClient::new(target.endpoint());
    client.check_status().await?;
    let session_id = client.create_session(None).await?;
    let source_result = client.get_source(&session_id).await;
    let _ = client.delete_session(&session_id).await;
    let source = source_result?;
    let tree = super::tree::parse_atspi_source(&source, 1)?;

    // The root is typically a "desktop frame" or similar; its children
    // are the running applications.
    let mut apps = Vec::new();

    // If root itself is an application, include it.
    if tree.role.eq_ignore_ascii_case("application") {
        apps.push(AppInfo {
            name: tree.name.clone(),
            role: tree.role.clone(),
            states: tree.states.clone(),
            child_count: tree.children.len(),
        });
    }

    // Check children for application-role nodes.
    for child in &tree.children {
        if child.role.eq_ignore_ascii_case("application")
            || child.role.eq_ignore_ascii_case("frame")
            || child.role.eq_ignore_ascii_case("window")
        {
            apps.push(AppInfo {
                name: child.name.clone(),
                role: child.role.clone(),
                states: child.states.clone(),
                child_count: child.children.len(),
            });
        }
    }

    Ok(apps)
}
