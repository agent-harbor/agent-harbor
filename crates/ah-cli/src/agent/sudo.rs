// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sudo-broker integration for the agent-launch path (M3).
//!
//! This module turns the `--allowed-sudo-commands` / `--allow-dynamic-sudo` /
//! `--sudo-run-as` / `--no-sudo-daemon` launch flags (and the `[sudo]` config
//! section + `AH_SUDO_*` env vars) into an *effective* [`SudoSettings`],
//! following the standard precedence (CLI > env > config-file). When the broker
//! is armed it:
//!
//! - starts a per-session [`Broker`] over a private Unix socket;
//! - creates the shim dir with a `sudo` stand-in and exposes the PATH prefix +
//!   `AH_SUDO_*` env vars to inject into the agent's environment;
//! - assembles the "Privileged commands" prompt preamble.
//!
//! On session end the [`ArmedBroker`] guard tears the broker down (disarm +
//! socket cleanup) on drop.
//!
//! Everything stays disabled by default: when neither flag nor config arms the
//! broker, [`SudoSettings::resolve`] returns a disarmed value and no env / PATH
//! / prompt changes are made.

use std::path::PathBuf;

use ah_config_types::sudo::SudoConfig;
use ah_sudo_broker::{Broker, BrokerConfig, Shim};

/// Raw launch-flag values for the sudo broker, taken straight from the CLI
/// args. `None` / `false` mean "not specified on the CLI" so lower-precedence
/// layers can supply the value.
#[derive(Debug, Clone, Default)]
pub struct SudoFlags {
    /// `--allowed-sudo-commands <patterns>`
    pub allowed_commands: Option<String>,
    /// `--allow-dynamic-sudo` (a bare flag; `true` means specified).
    pub allow_dynamic: bool,
    /// `--sudo-run-as <user>`
    pub run_as: Option<String>,
    /// `--no-sudo-daemon` (a bare flag; `true` means specified).
    pub no_daemon: bool,
}

/// The effective, precedence-resolved sudo settings for a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SudoSettings {
    /// Comma-separated allowlist (may be empty).
    pub allowed_commands: String,
    /// Whether dynamic `request-sudo` is permitted.
    pub allow_dynamic: bool,
    /// Elevation identity for approved commands (default "root").
    pub run_as: String,
    /// Whether the privileged-daemon backend may be used.
    pub use_daemon: bool,
    /// Keepalive interval (seconds) for the fallback backend.
    pub keepalive_secs: u64,
}

impl Default for SudoSettings {
    fn default() -> Self {
        Self {
            allowed_commands: String::new(),
            allow_dynamic: false,
            run_as: "root".to_string(),
            use_daemon: true,
            keepalive_secs: 60,
        }
    }
}

/// Read the `AH_SUDO_*` environment variables into a `SudoConfig` overlay.
/// Only the variables that are set produce `Some` fields, so this layer merges
/// cleanly between the config file and the CLI flags.
fn env_overlay() -> SudoConfig {
    fn env_bool(name: &str) -> Option<bool> {
        match std::env::var(name) {
            Ok(v) => match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" | "" => Some(false),
                _ => None,
            },
            Err(_) => None,
        }
    }
    SudoConfig {
        allow_dynamic: env_bool("AH_SUDO_ALLOW_DYNAMIC"),
        allowed_commands: std::env::var("AH_SUDO_ALLOWED_COMMANDS").ok(),
        run_as: std::env::var("AH_SUDO_RUN_AS").ok(),
        use_daemon: env_bool("AH_SUDO_USE_DAEMON"),
        keepalive_secs: std::env::var("AH_SUDO_KEEPALIVE_SECS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok()),
    }
}

impl SudoSettings {
    /// Resolve the effective settings from the layered configuration. Precedence
    /// (highest first): CLI flags > env vars > config file. The lower-precedence
    /// layers are merged first, then the env overlay, then the CLI flags.
    ///
    /// `config` is the `[sudo]` section already merged across config-file layers
    /// (system/user/repo/...) by the standard loader; `flags` are the CLI args.
    pub fn resolve(config: Option<&SudoConfig>, flags: &SudoFlags) -> Self {
        // Start from the config-file layer (lowest precedence here).
        let mut merged = config.cloned().unwrap_or_default();

        // Env overlay overrides config-file values.
        merged.merge(&env_overlay());

        // CLI flags override everything. Bare boolean flags only override when
        // they were actually passed (`true`); `--no-sudo-daemon` forces
        // `use-daemon = false`.
        let cli = SudoConfig {
            allow_dynamic: flags.allow_dynamic.then_some(true),
            allowed_commands: flags.allowed_commands.clone(),
            run_as: flags.run_as.clone(),
            use_daemon: flags.no_daemon.then_some(false),
            keepalive_secs: None,
        };
        merged.merge(&cli);

        Self {
            allowed_commands: merged.effective_allowed_commands(),
            allow_dynamic: merged.effective_allow_dynamic(),
            run_as: merged.effective_run_as(),
            use_daemon: merged.effective_use_daemon(),
            keepalive_secs: merged.effective_keepalive_secs(),
        }
    }

    /// Whether these settings arm the broker (dynamic enabled or a non-empty
    /// allowlist). The default (no flags, no config) is disarmed.
    pub fn is_armed(&self) -> bool {
        self.allow_dynamic || !self.allowed_commands.trim().is_empty()
    }

    /// The "Privileged commands" prompt preamble injected when armed. Includes
    /// the allowlist summary when an allowlist is present. Returns `None` when
    /// the broker is not armed (no preamble emitted).
    pub fn prompt_preamble(&self) -> Option<String> {
        if !self.is_armed() {
            return None;
        }
        let mut s = String::from(
            "Privileged commands:\n\
             - This environment has a sudo broker. Some privileged commands may run\n\
             \x20 directly with `sudo`; others require approval.\n\
             - If `sudo <cmd>` is refused with a policy message, you may request it:\n\
             \x20   ah agent request-sudo --command '<cmd>' --reason '<why you need it>'\n\
             \x20 This blocks until a human approves or denies. If approved, run `sudo <cmd>`.\n\
             - Only request commands you actually need, and give a specific reason.\n",
        );
        let allowlist = self.allowed_commands.trim();
        if !allowlist.is_empty() {
            s.push_str(&format!(
                "- These are pre-approved and need no request: {allowlist}\n"
            ));
        }
        Some(s)
    }
}

/// Env var that overrides the `ah-sudo-broker` binary path (test seam +
/// nonstandard installs).
pub const BROKER_BIN_ENV: &str = "AH_SUDO_BROKER_BIN";

/// Locate the `ah-sudo-broker` binary the shim forwards to. Honors
/// `AH_SUDO_BROKER_BIN` first, then a sibling of the current `ah` executable
/// (the usual install layout), then `$PATH`.
fn resolve_broker_bin() -> std::io::Result<PathBuf> {
    if let Some(p) = std::env::var_os(BROKER_BIN_ENV) {
        if !p.is_empty() {
            return Ok(PathBuf::from(p));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("ah-sudo-broker");
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    which::which("ah-sudo-broker")
        .map_err(|_| std::io::Error::other("ah-sudo-broker binary not found"))
}

/// A live, armed broker for an agent session. Holds the running [`Broker`] and
/// the [`Shim`]; dropping it disarms the broker (its own `Drop`) and removes the
/// shim runtime dir. Exposes the env vars + PATH prefix to inject into the
/// agent and the prompt preamble.
pub struct ArmedBroker {
    shim: Shim,
    settings: SudoSettings,
    // The serve loop runs on a background thread; the join handle is kept so the
    // thread is joined when the broker stops.
    serve_handle: Option<std::thread::JoinHandle<()>>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    // `Broker` is dropped last (after the serve thread is signaled) to disarm.
    _broker: std::sync::Arc<Broker>,
}

impl ArmedBroker {
    /// Arm the broker for `settings`: create the shim, bind + serve the broker,
    /// and prepare the env. Returns `Ok(None)` when the settings are not armed
    /// (no behavior change). Fails closed if the broker cannot bind/arm.
    pub fn arm(settings: SudoSettings) -> anyhow::Result<Option<Self>> {
        if !settings.is_armed() {
            return Ok(None);
        }

        let broker_bin = resolve_broker_bin()?;
        let shim = Shim::create(&broker_bin)?;

        let mut config = BrokerConfig::new(
            shim.socket_path.clone(),
            settings.allowed_commands.clone(),
            settings.allow_dynamic,
        );
        config.keepalive_secs = settings.keepalive_secs;

        let broker = std::sync::Arc::new(Broker::bind(config)?);
        let stop = broker.stop_flag();
        let serve_broker = std::sync::Arc::clone(&broker);
        let serve_handle = std::thread::spawn(move || {
            let _ = serve_broker.serve();
        });

        Ok(Some(Self {
            shim,
            settings,
            serve_handle: Some(serve_handle),
            stop,
            _broker: broker,
        }))
    }

    /// The env vars to inject into the agent's environment: `AH_SUDO_SOCKET`,
    /// `AH_SUDO_SESSION_ACTIVE`, and the resolved `AH_SUDO_*` settings (so the
    /// agent's `ah agent request-sudo` and any re-launched broker see them).
    pub fn env_vars(&self) -> Vec<(String, String)> {
        let mut env = self.shim.env_vars();
        env.push((
            "AH_SUDO_ALLOW_DYNAMIC".to_string(),
            if self.settings.allow_dynamic {
                "1"
            } else {
                "0"
            }
            .to_string(),
        ));
        if !self.settings.allowed_commands.is_empty() {
            env.push((
                "AH_SUDO_ALLOWED_COMMANDS".to_string(),
                self.settings.allowed_commands.clone(),
            ));
        }
        env.push(("AH_SUDO_RUN_AS".to_string(), self.settings.run_as.clone()));
        env.push((
            "AH_SUDO_USE_DAEMON".to_string(),
            if self.settings.use_daemon { "1" } else { "0" }.to_string(),
        ));
        env
    }

    /// Build a `PATH` value with the shim dir prepended to `base_path`.
    pub fn prepend_path(&self, base_path: &str) -> String {
        self.shim.prepend_path(base_path)
    }

    /// The shim bin dir to prepend to `PATH`.
    pub fn path_prefix(&self) -> &std::path::Path {
        self.shim.path_prefix()
    }

    /// The prompt preamble to inject (always `Some` for an armed broker).
    pub fn prompt_preamble(&self) -> Option<String> {
        self.settings.prompt_preamble()
    }
}

impl Drop for ArmedBroker {
    fn drop(&mut self) {
        // Signal the serve loop to stop, join it, then drop the broker (disarm).
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(h) = self.serve_handle.take() {
            let _ = h.join();
        }
        self.shim.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that mutate the process-global `AH_SUDO_*` env vars.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn clear_env() {
        for k in [
            "AH_SUDO_ALLOW_DYNAMIC",
            "AH_SUDO_ALLOWED_COMMANDS",
            "AH_SUDO_RUN_AS",
            "AH_SUDO_USE_DAEMON",
            "AH_SUDO_KEEPALIVE_SECS",
        ] {
            std::env::remove_var(k);
        }
    }

    #[test]
    fn default_is_disarmed_no_preamble() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = SudoSettings::resolve(None, &SudoFlags::default());
        assert!(!s.is_armed());
        assert!(s.prompt_preamble().is_none());
    }

    #[test]
    fn flag_allow_dynamic_arms() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let flags = SudoFlags {
            allow_dynamic: true,
            ..Default::default()
        };
        let s = SudoSettings::resolve(None, &flags);
        assert!(s.is_armed());
        assert!(s.allow_dynamic);
    }

    #[test]
    fn flag_allowlist_arms_and_preamble_lists_it() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let flags = SudoFlags {
            allowed_commands: Some("apt-get *, npm *".to_string()),
            ..Default::default()
        };
        let s = SudoSettings::resolve(None, &flags);
        assert!(s.is_armed());
        let preamble = s.prompt_preamble().expect("armed → preamble");
        assert!(preamble.contains("sudo broker"));
        assert!(preamble.contains("apt-get *, npm *"));
        assert!(preamble.contains("ah agent request-sudo"));
    }

    #[test]
    fn dynamic_only_preamble_has_no_allowlist_line() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let s = SudoSettings::resolve(
            None,
            &SudoFlags {
                allow_dynamic: true,
                ..Default::default()
            },
        );
        let preamble = s.prompt_preamble().unwrap();
        assert!(!preamble.contains("pre-approved"));
    }

    // CLI flag overrides env overrides config file (the M3 precedence test).
    #[test]
    fn test_config_precedence_for_sudo_keys() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();

        // Config file says allowlist="config-cmd", run-as="cfguser", dynamic off.
        let config = SudoConfig {
            allow_dynamic: Some(false),
            allowed_commands: Some("config-cmd *".to_string()),
            run_as: Some("cfguser".to_string()),
            use_daemon: Some(true),
            keepalive_secs: Some(10),
        };

        // Env overrides allowlist + run-as + keepalive.
        std::env::set_var("AH_SUDO_ALLOWED_COMMANDS", "env-cmd *");
        std::env::set_var("AH_SUDO_RUN_AS", "envuser");
        std::env::set_var("AH_SUDO_KEEPALIVE_SECS", "20");

        // Resolve with NO CLI override for allowlist → env wins over config.
        let s_env = SudoSettings::resolve(Some(&config), &SudoFlags::default());
        assert_eq!(
            s_env.allowed_commands, "env-cmd *",
            "env overrides config for the allowlist"
        );
        assert_eq!(s_env.run_as, "envuser", "env overrides config for run-as");
        assert_eq!(s_env.keepalive_secs, 20, "env overrides config keepalive");

        // Now a CLI flag overrides the env value.
        let flags = SudoFlags {
            allowed_commands: Some("cli-cmd *".to_string()),
            run_as: Some("cliuser".to_string()),
            allow_dynamic: true,
            no_daemon: true,
        };
        let s_cli = SudoSettings::resolve(Some(&config), &flags);
        assert_eq!(
            s_cli.allowed_commands, "cli-cmd *",
            "CLI flag overrides the env var for the allowlist"
        );
        assert_eq!(
            s_cli.run_as, "cliuser",
            "CLI flag overrides the env var for run-as"
        );
        assert!(
            s_cli.allow_dynamic,
            "CLI --allow-dynamic-sudo overrides config-file false"
        );
        assert!(
            !s_cli.use_daemon,
            "CLI --no-sudo-daemon overrides config-file use-daemon=true"
        );
        // keepalive had no CLI override → still the env value.
        assert_eq!(s_cli.keepalive_secs, 20);

        clear_env();
    }

    #[test]
    fn test_prompt_preamble_emitted_when_armed() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        // Armed → preamble present.
        let armed = SudoSettings::resolve(
            None,
            &SudoFlags {
                allow_dynamic: true,
                ..Default::default()
            },
        );
        assert!(armed.prompt_preamble().is_some());
        // Not armed → preamble absent.
        let disarmed = SudoSettings::resolve(None, &SudoFlags::default());
        assert!(disarmed.prompt_preamble().is_none());
    }
}
