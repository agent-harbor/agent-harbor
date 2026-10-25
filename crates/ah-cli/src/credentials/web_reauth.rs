// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Browser-profile backed credential re-authentication.
//!
//! This module prepares a process-local browser opener for third-party agent
//! login commands. The opener launches Agent Harbor's Playwright browser helper
//! with a selected Agent Browser Profile, so OAuth and subscription login flows
//! use the same persistent profile state as browser automation.

use agent_browser_profiles::{
    LoginExpectation, ProfileMetadata, resolve_profile_dir, validate_profile_name,
};
use ah_agents::AcquisitionOptions;
use ah_credentials::{AgentSoftware, CredentialsConfig};
use anyhow::{Context, Result, anyhow};
use chrono::Utc;
use std::io::Write;
use std::path::{Path, PathBuf};

/// A subscription provider login flow that can be driven through a browser profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderLogin {
    pub service: &'static str,
    pub display_name: &'static str,
    pub login_url: &'static str,
    pub login_origins: &'static [&'static str],
}

/// Return the web login provider for an agent's subscription credentials.
pub fn provider_login_for_agent(agent: AgentSoftware) -> Option<ProviderLogin> {
    match agent {
        AgentSoftware::Codex => Some(ProviderLogin {
            service: "chatgpt",
            display_name: "ChatGPT",
            login_url: "https://chatgpt.com",
            login_origins: &["https://chatgpt.com", "https://auth.openai.com"],
        }),
        AgentSoftware::Claude => Some(ProviderLogin {
            service: "claude",
            display_name: "Claude",
            login_url: "https://claude.ai",
            login_origins: &["https://claude.ai"],
        }),
        AgentSoftware::CursorCli => Some(ProviderLogin {
            service: "cursor",
            display_name: "Cursor",
            login_url: "https://cursor.com",
            login_origins: &["https://cursor.com"],
        }),
        AgentSoftware::Gemini => Some(ProviderLogin {
            service: "gemini",
            display_name: "Gemini",
            login_url: "https://gemini.google.com",
            login_origins: &["https://gemini.google.com", "https://accounts.google.com"],
        }),
        AgentSoftware::Grok => Some(ProviderLogin {
            service: "grok",
            display_name: "Grok",
            login_url: "https://grok.com",
            login_origins: &["https://grok.com", "https://auth.x.ai", "https://x.ai"],
        }),
        _ => None,
    }
}

/// Return the web login provider for a **named service credential**, keyed by
/// service name rather than agent. This generalizes [`provider_login_for_agent`]
/// to service secrets beyond the agent logins (Extras §"Credential
/// Integration") — the Figma PAT/OAuth is the first entry. The refresh-adapter
/// scaffold ([`crate::credentials::refresh_adapter::service_adapter`]) selects a
/// provider by service so `ah credentials reauth --method web` generalizes to
/// per-service mint/rotate.
pub fn provider_login_for_service(service: &str) -> Option<ProviderLogin> {
    match service {
        "figma" => Some(ProviderLogin {
            service: "figma",
            display_name: "Figma",
            login_url: "https://www.figma.com/login",
            login_origins: &["https://www.figma.com", "https://figma.com"],
        }),
        _ => None,
    }
}

/// Build acquisition options that route browser launches through an AH profile.
pub fn build_web_acquisition_options(
    config: &CredentialsConfig,
    account_name: &str,
    agent: AgentSoftware,
    browser_profile: &str,
    timeout_seconds: u64,
) -> Result<AcquisitionOptions> {
    let provider = provider_login_for_agent(agent).ok_or_else(|| {
        anyhow!(
            "Agent '{}' does not have a subscription-provider web reauth flow",
            agent.cli_arg()
        )
    })?;

    ensure_browser_profile(browser_profile, &provider)?;

    let temp_root = config.temp_dir()?;
    let wrapper_dir = temp_root.join("web-reauth").join(format!(
        "{}-{}",
        account_name,
        Utc::now().timestamp_millis()
    ));
    std::fs::create_dir_all(&wrapper_dir).with_context(|| {
        format!(
            "Failed to create web reauth wrapper directory {}",
            wrapper_dir.display()
        )
    })?;

    let script_path = resolve_provider_browser_script()?;
    let log_path = wrapper_dir.join("browser.log");
    let wrapper_path = wrapper_dir.join(browser_wrapper_name());
    write_browser_wrapper(
        &wrapper_path,
        &script_path,
        browser_profile,
        &provider,
        timeout_seconds,
        &log_path,
    )?;

    let mut options = AcquisitionOptions::with_temp_root(temp_root);
    options.timeout = std::time::Duration::from_secs(timeout_seconds.max(60));
    options.env_overrides = vec![
        ("BROWSER".to_string(), wrapper_path.display().to_string()),
        (
            "AH_PROVIDER_REAUTH_BROWSER_LOG".to_string(),
            log_path.display().to_string(),
        ),
    ];
    if agent == AgentSoftware::Claude {
        options.env_overrides.push((
            "AH_CREDENTIALS_FORCE_CLAUDE_LOGIN_METHOD".to_string(),
            "claudeai".to_string(),
        ));
    }

    Ok(options)
}

fn ensure_browser_profile(profile: &str, provider: &ProviderLogin) -> Result<PathBuf> {
    validate_profile_name(profile)?;
    let profile_dir = resolve_profile_dir(Some(profile))?;
    let chromium_dir = profile_dir.join("browsers").join("chromium").join("Default");
    std::fs::create_dir_all(&chromium_dir).with_context(|| {
        format!(
            "Failed to create browser profile directory {}",
            chromium_dir.display()
        )
    })?;

    let metadata_path = profile_dir.join("metadata.json");
    if !metadata_path.exists() {
        let now = Utc::now();
        let metadata = ProfileMetadata {
            schema_version: 1,
            profile_name: profile.to_string(),
            description: Some(format!(
                "Created for {} subscription re-authentication",
                provider.display_name
            )),
            created_at: now,
            updated_at: now,
            created_by: vec!["ah-cli".to_string(), env!("CARGO_PKG_VERSION").to_string()],
            login_expectations: vec![LoginExpectation {
                origins: provider.login_origins.iter().map(|origin| origin.to_string()).collect(),
                username: None,
            }],
            ..ProfileMetadata::default()
        };
        std::fs::write(&metadata_path, serde_json::to_string_pretty(&metadata)?)
            .with_context(|| format!("Failed to write {}", metadata_path.display()))?;
    }

    Ok(profile_dir)
}

fn resolve_provider_browser_script() -> Result<PathBuf> {
    if let Ok(path) = std::env::var("AH_PROVIDER_REAUTH_BROWSER_SCRIPT") {
        let path = PathBuf::from(path);
        if path.exists() {
            return Ok(path);
        }
        return Err(anyhow!(
            "AH_PROVIDER_REAUTH_BROWSER_SCRIPT points to a missing file: {}",
            path.display()
        ));
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(workspace) = manifest_dir.parent().and_then(Path::parent) {
        let candidate = workspace.join("scripts/provider-reauth-browser.ts");
        if candidate.exists() {
            return Ok(candidate);
        }
    }

    let mut current = std::env::current_dir()?;
    loop {
        let candidate = current.join("scripts/provider-reauth-browser.ts");
        if candidate.exists() {
            return Ok(candidate);
        }
        if !current.pop() {
            break;
        }
    }

    Err(anyhow!(
        "Could not find scripts/provider-reauth-browser.ts. Run from the Agent Harbor workspace or set AH_PROVIDER_REAUTH_BROWSER_SCRIPT."
    ))
}

fn browser_wrapper_name() -> &'static str {
    if cfg!(windows) {
        "ah-provider-browser.cmd"
    } else {
        "ah-provider-browser"
    }
}

fn write_browser_wrapper(
    wrapper_path: &Path,
    script_path: &Path,
    browser_profile: &str,
    provider: &ProviderLogin,
    timeout_seconds: u64,
    log_path: &Path,
) -> Result<()> {
    let mut file = std::fs::File::create(wrapper_path)
        .with_context(|| format!("Failed to create {}", wrapper_path.display()))?;

    if cfg!(windows) {
        writeln!(file, "@echo off")?;
        writeln!(
            file,
            "start \"\" /b npx tsx \"{}\" --profile \"{}\" --service \"{}\" --timeout-seconds \"{}\" %* >> \"{}\" 2>&1",
            script_path.display(),
            browser_profile,
            provider.service,
            timeout_seconds,
            log_path.display()
        )?;
    } else {
        writeln!(file, "#!/usr/bin/env sh")?;
        writeln!(
            file,
            "nohup npx tsx {} --profile {} --service {} --timeout-seconds {} \"$@\" >> {} 2>&1 &",
            shell_quote(&script_path.display().to_string()),
            shell_quote(browser_profile),
            shell_quote(provider.service),
            timeout_seconds,
            shell_quote(&log_path.display().to_string())
        )?;
        writeln!(file, "exit 0")?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = file.metadata()?.permissions();
            perms.set_mode(0o700);
            std::fs::set_permissions(wrapper_path, perms)?;
        }
    }

    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    #[serial_test::parallel(env)]
    fn maps_supported_agents_to_subscription_providers() {
        let codex = provider_login_for_agent(AgentSoftware::Codex).unwrap();
        assert_eq!(codex.service, "chatgpt");
        assert!(codex.login_origins.contains(&"https://auth.openai.com"));

        let gemini = provider_login_for_agent(AgentSoftware::Gemini).unwrap();
        assert_eq!(gemini.service, "gemini");
        assert!(gemini.login_origins.contains(&"https://accounts.google.com"));

        let grok = provider_login_for_agent(AgentSoftware::Grok).unwrap();
        assert_eq!(grok.service, "grok");
        assert!(grok.login_origins.contains(&"https://auth.x.ai"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn maps_named_services_to_providers() {
        let figma = provider_login_for_service("figma").expect("figma provider");
        assert_eq!(figma.service, "figma");
        assert_eq!(figma.display_name, "Figma");
        assert!(figma.login_origins.contains(&"https://www.figma.com"));
        // Services with no provider-login flow are absent (not fabricated).
        assert!(provider_login_for_service("no-such-service").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn shell_quote_handles_single_quotes() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn writes_executable_browser_wrapper_without_embedding_tokens() {
        let tmp = TempDir::new().unwrap();
        let wrapper = tmp.path().join("browser");
        let script = tmp.path().join("provider-reauth-browser.ts");
        std::fs::write(&script, "").unwrap();
        let log = tmp.path().join("browser.log");
        let provider = provider_login_for_agent(AgentSoftware::Codex).unwrap();

        write_browser_wrapper(&wrapper, &script, "default", &provider, 300, &log).unwrap();

        let content = std::fs::read_to_string(&wrapper).unwrap();
        assert!(content.contains("provider-reauth-browser.ts"));
        // write_browser_wrapper quotes args per platform: a `cmd` wrapper on
        // Windows (double quotes), a POSIX `sh` wrapper elsewhere (shell_quote,
        // single quotes). Assert whichever form this platform emits.
        let expected_service = if cfg!(windows) {
            "--service \"chatgpt\""
        } else {
            "--service 'chatgpt'"
        };
        assert!(content.contains(expected_service));
        assert!(!content.contains("Authorization"));
        assert!(!content.contains("Bearer"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(wrapper).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }
}
