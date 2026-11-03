// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Binding configuration and the `AH_GUIASSERT_*` environment variables.
//!
//! The variables are specified in `specs/Computer-Use/GuiAssert-Substrate.md`
//! § "Configuration and selection". Selecting the substrate itself
//! (`--substrate`, `AH_DESKTOP_SUBSTRATE`) is Agent Harbor policy and lives in
//! `ah-cli`; this module only says *how* to reach GuiAssert once it is
//! selected.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::GuiAssertError;

/// The `guiassert` binary to run. Default: [`DEFAULT_BINARY`] on `PATH`,
/// which the Nix-built `ah` wrapper provides.
pub const BIN_ENV: &str = "AH_GUIASSERT_BIN";

/// `cli` or `serve`. Default: chosen by the caller (`cli` for one-shot
/// commands, `serve` for the MCP server, scripts and capture passes).
pub const TRANSPORT_ENV: &str = "AH_GUIASSERT_TRANSPORT";

/// serve transport: connect to an existing `guiassert serve --listen
/// unix:<path>` instead of spawning a `--stdio` child.
pub const SOCKET_ENV: &str = "AH_GUIASSERT_SOCKET";

/// Forwarded as `--state-dir`. Default: chosen by the caller (Agent Harbor
/// puts it under its desktop session metadata directory).
pub const STATE_DIR_ENV: &str = "AH_GUIASSERT_STATE_DIR";

/// Default `--timeout-ms` for verbs that have no Agent Harbor timeout of
/// their own. A positive integer.
pub const TIMEOUT_MS_ENV: &str = "AH_GUIASSERT_TIMEOUT_MS";

/// The binary name resolved on `PATH` when [`BIN_ENV`] is unset.
pub const DEFAULT_BINARY: &str = "guiassert";

/// What to do about a `guiassert` binary that is missing or not executable,
/// for both transports' errors. GuiAssert is Agent Harbor's default desktop
/// substrate on Linux, so a missing binary there is the default failing and
/// must name every way out: the environments that ship it, an explicit
/// binary, or the native substrate. Never a silent fallback.
pub fn missing_binary_remedy() -> String {
    format!(
        "enter the Agent Harbor Nix dev shell or install the `ah` package (both provide \
         `guiassert`), point {BIN_ENV} at a guiassert binary, or select the native desktop \
         substrate (`ah desktop --substrate native`, or AH_DESKTOP_SUBSTRATE=native)"
    )
}

/// How verbs reach GuiAssert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    /// One `guiassert <verb>` child process per verb.
    Cli,
    /// One long-lived `guiassert serve` (a `--stdio` child, or a Unix socket
    /// when [`GuiAssertConfig::socket`] is set).
    Serve,
}

impl TransportKind {
    /// Parse the [`TRANSPORT_ENV`] spelling.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cli" => Some(Self::Cli),
            "serve" => Some(Self::Serve),
            _ => None,
        }
    }
}

/// Everything the binding needs to reach GuiAssert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiAssertConfig {
    /// The `guiassert` program (a bare name is resolved on `PATH` at spawn).
    pub binary: PathBuf,
    pub transport: TransportKind,
    /// serve only: an existing daemon's Unix socket.
    pub socket: Option<PathBuf>,
    /// `--state-dir`; `None` leaves GuiAssert's own default (§7.6).
    pub state_dir: Option<PathBuf>,
    /// `--timeout-ms` for verbs whose caller gives none.
    pub timeout_ms: Option<u64>,
    /// Extra environment for every GuiAssert child process.
    ///
    /// Agent Harbor itself never sets GuiAssert's backend-selection variables
    /// (so GuiAssert's own platform defaults apply); the contract tests use
    /// this to select the fixture backend and its failure injection
    /// (GuiAssert spec §9.2) without mutating their own process environment.
    pub child_env: Vec<(OsString, OsString)>,
}

impl GuiAssertConfig {
    /// A configuration that runs `binary` over `transport` with GuiAssert's
    /// defaults for everything else.
    pub fn new(binary: impl Into<PathBuf>, transport: TransportKind) -> Self {
        Self {
            binary: binary.into(),
            transport,
            socket: None,
            state_dir: None,
            timeout_ms: None,
            child_env: Vec::new(),
        }
    }

    /// Read the `AH_GUIASSERT_*` variables from the process environment.
    ///
    /// `default_transport` applies when [`TRANSPORT_ENV`] is unset;
    /// `default_state_dir` when [`STATE_DIR_ENV`] is. A set but unusable
    /// value is an error rather than a silent default.
    pub fn from_env(
        default_transport: TransportKind,
        default_state_dir: Option<PathBuf>,
    ) -> Result<Self, GuiAssertError> {
        Self::from_lookup(
            |name| std::env::var_os(name),
            default_transport,
            default_state_dir,
        )
    }

    /// [`Self::from_env`] over an arbitrary variable lookup (for tests and for
    /// callers that resolve configuration from somewhere other than the
    /// process environment).
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<OsString>,
        default_transport: TransportKind,
        default_state_dir: Option<PathBuf>,
    ) -> Result<Self, GuiAssertError> {
        let nonempty = |name: &str| lookup(name).filter(|v| !v.is_empty());

        let binary = nonempty(BIN_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_BINARY));

        let transport = match nonempty(TRANSPORT_ENV) {
            None => default_transport,
            Some(raw) => {
                let text = raw.to_string_lossy();
                TransportKind::parse(&text).ok_or_else(|| GuiAssertError::Configuration {
                    variable: TRANSPORT_ENV.to_string(),
                    message: format!("`{text}` is neither `cli` nor `serve`"),
                })?
            }
        };

        let socket = nonempty(SOCKET_ENV).map(PathBuf::from);
        if socket.is_some() && transport != TransportKind::Serve {
            return Err(GuiAssertError::Configuration {
                variable: SOCKET_ENV.to_string(),
                message: format!(
                    "a socket is only used by the serve transport; set {TRANSPORT_ENV}=serve"
                ),
            });
        }

        let state_dir = nonempty(STATE_DIR_ENV).map(PathBuf::from).or(default_state_dir);

        let timeout_ms = match nonempty(TIMEOUT_MS_ENV) {
            None => None,
            Some(raw) => {
                let text = raw.to_string_lossy();
                match text.parse::<u64>() {
                    Ok(ms) if ms > 0 => Some(ms),
                    _ => {
                        return Err(GuiAssertError::Configuration {
                            variable: TIMEOUT_MS_ENV.to_string(),
                            message: format!("`{text}` is not a positive number of milliseconds"),
                        });
                    }
                }
            }
        };

        Ok(Self {
            binary,
            transport,
            socket,
            state_dir,
            timeout_ms,
            child_env: Vec::new(),
        })
    }

    /// Add one variable to every GuiAssert child's environment.
    pub fn with_child_env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.child_env.push((key.into(), value.into()));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> =
            vars.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn defaults_apply_when_nothing_is_set() {
        let cfg = GuiAssertConfig::from_lookup(lookup(&[]), TransportKind::Cli, None).unwrap();
        assert_eq!(
            cfg,
            GuiAssertConfig::new(DEFAULT_BINARY, TransportKind::Cli)
        );

        let cfg = GuiAssertConfig::from_lookup(
            lookup(&[]),
            TransportKind::Serve,
            Some(PathBuf::from("/state")),
        )
        .unwrap();
        assert_eq!(cfg.transport, TransportKind::Serve);
        assert_eq!(cfg.state_dir, Some(PathBuf::from("/state")));
    }

    #[test]
    fn every_variable_is_read() {
        let cfg = GuiAssertConfig::from_lookup(
            lookup(&[
                (BIN_ENV, "/opt/guiassert"),
                (TRANSPORT_ENV, "serve"),
                (SOCKET_ENV, "/run/g.sock"),
                (STATE_DIR_ENV, "/explicit"),
                (TIMEOUT_MS_ENV, "2500"),
            ]),
            TransportKind::Cli,
            Some(PathBuf::from("/default")),
        )
        .unwrap();
        assert_eq!(cfg.binary, PathBuf::from("/opt/guiassert"));
        assert_eq!(cfg.transport, TransportKind::Serve);
        assert_eq!(cfg.socket, Some(PathBuf::from("/run/g.sock")));
        assert_eq!(cfg.state_dir, Some(PathBuf::from("/explicit")));
        assert_eq!(cfg.timeout_ms, Some(2500));
    }

    #[test]
    fn unusable_values_are_errors_not_defaults() {
        for vars in [
            vec![(TRANSPORT_ENV, "http")],
            vec![(TIMEOUT_MS_ENV, "soon")],
            vec![(TIMEOUT_MS_ENV, "0")],
            vec![(SOCKET_ENV, "/run/g.sock")],
        ] {
            let err =
                GuiAssertConfig::from_lookup(lookup(&vars), TransportKind::Cli, None).unwrap_err();
            assert_eq!(err.code(), "invalid-configuration", "{vars:?}");
        }
    }
}
