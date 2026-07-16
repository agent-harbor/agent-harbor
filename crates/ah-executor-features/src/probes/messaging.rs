// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Messaging-app detection (iMessage, Signal Desktop, KakaoTalk, WeChat).
//!
//! These probes are best-effort presence detection; the real
//! verification (TCC permissions, account linking) happens at runtime
//! when the agent attempts to use the messaging primitive.

use super::Probe;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
};
use async_trait::async_trait;
use std::collections::BTreeMap;
use std::time::Duration;

/// Version discovery is optional probe metadata, so an installed desktop app
/// must not be able to stall executor feature discovery indefinitely.
const SIGNAL_VERSION_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------
// iMessage (macOS only)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct MessagingImessageProbe;

#[async_trait]
impl Probe for MessagingImessageProbe {
    fn id(&self) -> &str {
        "messaging-imessage"
    }

    fn applies_on_current_os(&self) -> bool {
        cfg!(target_os = "macos")
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        if !cfg!(target_os = "macos") {
            return Ok(None);
        }
        if tokio::fs::metadata("/Applications/Messages.app").await.is_err() {
            return Ok(None);
        }
        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(account) = read_apple_id_account().await {
            attributes.insert(
                "apple_id_account".to_string(),
                serde_json::Value::String(account),
            );
        }
        // No TCC scriptable check; document the degradation reason.
        Ok(Some(FeatureDescriptor {
            name: (*canonical::MESSAGING_IMESSAGE).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::Singleton,
            health: FeatureHealth::Degraded {
                reason: "TCC permission for Messages.app cannot be verified non-interactively"
                    .to_string(),
            },
        }))
    }
}

#[cfg(target_os = "macos")]
async fn read_apple_id_account() -> Option<String> {
    use tokio::process::Command;
    let out = Command::new("defaults")
        .args(["read", "MobileMeAccounts", "Accounts"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    // The output is a plist-flavoured list; look for "AccountID = ..." lines.
    for line in s.lines() {
        if let Some(rest) = line.trim().strip_prefix("AccountID = ") {
            let trimmed = rest.trim().trim_end_matches(';').trim_matches('"');
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

#[cfg(not(target_os = "macos"))]
async fn read_apple_id_account() -> Option<String> {
    None
}

// ---------------------------------------------------------------------
// Signal Desktop (cross-platform)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct MessagingSignalDesktopProbe;

#[async_trait]
impl Probe for MessagingSignalDesktopProbe {
    fn id(&self) -> &str {
        "messaging-signal-desktop"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let mut found = false;
        let mut version: Option<String> = None;

        // Linux / generic Unix: signal-desktop binary on PATH.
        if which::which("signal-desktop").is_ok() {
            found = true;
            if let Some(v) = read_signal_version().await {
                version = Some(v);
            }
        }

        // macOS: /Applications/Signal.app
        if cfg!(target_os = "macos")
            && tokio::fs::metadata("/Applications/Signal.app").await.is_ok()
        {
            found = true;
        }

        // Windows: %APPDATA%\Signal
        if cfg!(target_os = "windows") {
            if let Some(appdata) = std::env::var_os("APPDATA") {
                let mut path = std::path::PathBuf::from(appdata);
                path.push("Signal");
                if tokio::fs::metadata(&path).await.is_ok() {
                    found = true;
                }
            }
        }

        if !found {
            return Ok(None);
        }

        let mut attributes: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if let Some(v) = version {
            attributes.insert("version".to_string(), serde_json::Value::String(v));
        }
        Ok(Some(FeatureDescriptor {
            name: (*canonical::MESSAGING_SIGNAL_DESKTOP).clone(),
            version: "1.0.0".to_string(),
            attributes,
            scope: FeatureScope::Singleton,
            health: FeatureHealth::Available,
        }))
    }
}

async fn read_signal_version() -> Option<String> {
    use tokio::process::Command;
    let mut command = Command::new("signal-desktop");
    command.arg("--version");
    read_signal_version_output(&mut command, SIGNAL_VERSION_TIMEOUT).await
}

async fn read_signal_version_output(
    command: &mut tokio::process::Command,
    deadline: Duration,
) -> Option<String> {
    // `signal-desktop --version` can enter Electron startup and hang on a busy
    // or display-less host. Ensure cancellation also terminates the child
    // instead of leaving an orphan behind after the timeout future is dropped.
    command.kill_on_drop(true);
    let out = tokio::time::timeout(deadline, command.output()).await.ok()?.ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

// ---------------------------------------------------------------------
// KakaoTalk Desktop (cross-platform)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct MessagingKakaoTalkDesktopProbe;

#[async_trait]
impl Probe for MessagingKakaoTalkDesktopProbe {
    fn id(&self) -> &str {
        "messaging-kakaotalk-desktop"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let mut found = false;
        if cfg!(target_os = "macos")
            && tokio::fs::metadata("/Applications/KakaoTalk.app").await.is_ok()
        {
            found = true;
        }
        if cfg!(target_os = "windows") {
            if let Some(pf) = std::env::var_os("ProgramFiles") {
                let mut path = std::path::PathBuf::from(pf);
                path.push("Kakao");
                path.push("KakaoTalk");
                if tokio::fs::metadata(&path).await.is_ok() {
                    found = true;
                }
            }
        }
        if which::which("kakaotalk").is_ok() {
            found = true;
        }

        if !found {
            return Ok(None);
        }

        Ok(Some(FeatureDescriptor {
            name: (*canonical::MESSAGING_KAKAOTALK_DESKTOP).clone(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::Singleton,
            health: FeatureHealth::Available,
        }))
    }
}

// ---------------------------------------------------------------------
// WeChat Desktop (cross-platform)
// ---------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct MessagingWeChatDesktopProbe;

#[async_trait]
impl Probe for MessagingWeChatDesktopProbe {
    fn id(&self) -> &str {
        "messaging-wechat-desktop"
    }

    async fn run(&self) -> anyhow::Result<Option<FeatureDescriptor>> {
        let mut found = false;
        if cfg!(target_os = "macos")
            && tokio::fs::metadata("/Applications/WeChat.app").await.is_ok()
        {
            found = true;
        }
        if cfg!(target_os = "windows") {
            if let Some(pf) = std::env::var_os("ProgramFiles") {
                let mut path = std::path::PathBuf::from(pf);
                path.push("Tencent");
                path.push("WeChat");
                if tokio::fs::metadata(&path).await.is_ok() {
                    found = true;
                }
            }
        }
        if which::which("wechat").is_ok() {
            found = true;
        }

        if !found {
            return Ok(None);
        }

        Ok(Some(FeatureDescriptor {
            name: (*canonical::MESSAGING_WECHAT_DESKTOP).clone(),
            version: "1.0.0".to_string(),
            attributes: BTreeMap::new(),
            scope: FeatureScope::Singleton,
            health: FeatureHealth::Available,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_non_empty() {
        assert!(!MessagingImessageProbe::default().id().is_empty());
        assert!(!MessagingSignalDesktopProbe::default().id().is_empty());
        assert!(!MessagingKakaoTalkDesktopProbe::default().id().is_empty());
        assert!(!MessagingWeChatDesktopProbe::default().id().is_empty());
    }

    #[test]
    fn imessage_gated_to_macos() {
        assert_eq!(
            MessagingImessageProbe::default().applies_on_current_os(),
            cfg!(target_os = "macos")
        );
    }

    #[tokio::test]
    async fn probes_do_not_panic_when_missing() {
        let _ = MessagingImessageProbe::default().run().await.expect("imessage");
        let _ = MessagingSignalDesktopProbe::default().run().await.expect("signal-desktop");
        let _ = MessagingKakaoTalkDesktopProbe::default().run().await.expect("kakaotalk");
        let _ = MessagingWeChatDesktopProbe::default().run().await.expect("wechat");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn signal_version_probe_terminates_a_hung_process() {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("30");
        let started = tokio::time::Instant::now();

        assert_eq!(
            read_signal_version_output(&mut command, Duration::from_millis(50)).await,
            None
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "hung version process must be cancelled at the probe deadline"
        );
    }
}
