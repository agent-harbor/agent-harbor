// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `ah-mcp-connector` command line, as a library.
//!
//! ```text
//! ah-mcp-connector <connector> --mode <read-only|write-gated>
//! ```
//!
//! This is the whole grammar, the one the connector manifests use
//! (`args = ["stripe", "--mode", "${options.access_mode}"]`,
//! `specs/Department-SaaS-Connectors.md` § Extension Manifest Schema). Any
//! other argument is refused, so no flag can redirect a connector or change
//! its network path; that comes only from the environment
//! ([`crate::HttpClientConfig::from_env`]). Whether the process may execute an
//! approved write also comes from the environment, which the approved-call
//! executor sets and a manifest cannot ([`crate::approved`]).

use std::ffi::OsString;

use tokio::io::{AsyncBufRead, AsyncWrite};

use crate::approved::ApprovedCall;
use crate::handler::AccessMode;
use crate::http::{HttpClientConfig, HttpConfigError};
use crate::registry::{self, ConnectorContext};
use crate::server::{McpServer, ServeError};

/// The usage line.
pub const USAGE: &str = "usage: ah-mcp-connector <connector> --mode <read-only|write-gated>";

/// A parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    /// The connector to serve.
    pub connector: String,
    /// `--mode`.
    pub mode: AccessMode,
}

/// Why the binary did not serve.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The command line does not fit the grammar.
    #[error("{0}\n{USAGE}")]
    Usage(String),
    /// This build serves no connector of that name.
    #[error("unknown connector `{name}`; this build serves: {}", known_list(.known))]
    UnknownConnector {
        /// The name given.
        name: String,
        /// The names this build serves.
        known: Vec<&'static str>,
    },
    /// The environment's network configuration is unusable.
    #[error(transparent)]
    Config(#[from] HttpConfigError),
    /// The approved call the environment names is malformed
    /// ([`crate::APPROVED_CALL_ENV`]).
    #[error("{}: {reason}", crate::APPROVED_CALL_ENV)]
    ApprovedCall {
        /// What is wrong with it.
        reason: String,
    },
    /// Serving failed.
    #[error(transparent)]
    Serve(#[from] ServeError),
}

impl CliError {
    /// The process exit status the binary reports: 2 for a command line or
    /// connector name problem, 1 for anything else.
    pub fn exit_code(&self) -> u8 {
        match self {
            CliError::Usage(_) | CliError::UnknownConnector { .. } => 2,
            CliError::Config(_) | CliError::ApprovedCall { .. } | CliError::Serve(_) => 1,
        }
    }
}

fn known_list(known: &[&'static str]) -> String {
    if known.is_empty() {
        "(none)".to_string()
    } else {
        known.join(", ")
    }
}

/// Parse the arguments after the program name.
pub fn parse_args<I>(args: I) -> Result<Invocation, CliError>
where
    I: IntoIterator<Item = OsString>,
{
    let mut connector = None;
    let mut mode = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let arg = arg
            .into_string()
            .map_err(|_| CliError::Usage("arguments must be UTF-8".to_string()))?;
        let mode_value = if arg == "--mode" {
            Some(
                args.next()
                    .ok_or_else(|| CliError::Usage("`--mode` needs a value".to_string()))?
                    .into_string()
                    .map_err(|_| CliError::Usage("arguments must be UTF-8".to_string()))?,
            )
        } else {
            arg.strip_prefix("--mode=").map(str::to_string)
        };
        if let Some(value) = mode_value {
            if mode.is_some() {
                return Err(CliError::Usage("`--mode` is given twice".to_string()));
            }
            mode = Some(
                value
                    .parse::<AccessMode>()
                    .map_err(|error| CliError::Usage(error.to_string()))?,
            );
        } else if arg.starts_with('-') {
            return Err(CliError::Usage(format!("unknown option `{arg}`")));
        } else if connector.is_some() {
            return Err(CliError::Usage(format!("unexpected argument `{arg}`")));
        } else {
            connector = Some(arg);
        }
    }
    let connector = connector.ok_or_else(|| CliError::Usage("no connector named".to_string()))?;
    let mode = mode.ok_or_else(|| CliError::Usage("`--mode` is required".to_string()))?;
    Ok(Invocation { connector, mode })
}

/// The approved call [`crate::APPROVED_CALL_ENV`] names in the process
/// environment, for [`run`].
pub fn approved_call_from_env() -> Result<Option<ApprovedCall>, CliError> {
    ApprovedCall::from_env().map_err(|error| CliError::ApprovedCall {
        reason: error.to_string(),
    })
}

/// Parse `args`, build the connector with the network configuration
/// `http`, and serve MCP on `input`/`output` until end of input. `approved`
/// is the approved call the process may execute, when the approved-call
/// executor started it ([`approved_call_from_env`]).
///
/// Nothing is written to `output` unless the server starts, so an MCP client
/// never reads a non-protocol line.
pub async fn run<I, R, W>(
    args: I,
    http: HttpClientConfig,
    approved: Option<ApprovedCall>,
    input: R,
    output: W,
) -> Result<(), CliError>
where
    I: IntoIterator<Item = OsString>,
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let invocation = parse_args(args)?;
    let context = ConnectorContext {
        mode: invocation.mode,
        http,
    };
    let handler = registry::build_connector(&invocation.connector, &context)?.ok_or_else(|| {
        CliError::UnknownConnector {
            name: invocation.connector.clone(),
            known: registry::connector_names(),
        }
    })?;
    McpServer::new(handler)?
        .with_approved_call(approved)
        .serve(input, output)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Invocation, CliError> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn the_manifest_form_parses() {
        let expected = Invocation {
            connector: "stripe".into(),
            mode: AccessMode::WriteGated,
        };
        assert_eq!(
            parse(&["stripe", "--mode", "write-gated"]).unwrap(),
            expected
        );
        assert_eq!(parse(&["stripe", "--mode=write-gated"]).unwrap(), expected);
        assert_eq!(
            parse(&["--mode", "read-only", "x"]).unwrap().mode,
            AccessMode::ReadOnly
        );
    }

    #[test]
    fn anything_else_is_a_usage_error() {
        for args in [
            &[][..],
            &["stripe"],
            &["stripe", "--mode"],
            &["stripe", "--mode", "admin"],
            &["stripe", "--mode", "READ-ONLY"],
            &["stripe", "--mode", "read-only", "--mode", "read-only"],
            &["stripe", "extra", "--mode", "read-only"],
            &[
                "stripe",
                "--mode",
                "read-only",
                "--api-base",
                "http://127.0.0.1:1",
            ],
            &[
                "stripe",
                "--mode",
                "read-only",
                "--base-url=http://127.0.0.1:1",
            ],
        ] {
            let error = parse(args).expect_err("must be refused");
            assert!(matches!(error, CliError::Usage(_)), "{args:?}: {error}");
            assert_eq!(error.exit_code(), 2);
        }
    }

    /// Each mode displays as the manifest spells it, and that text parses
    /// back to the same mode.
    #[test]
    fn each_mode_displays_as_the_manifest_spells_it() {
        for (mode, text) in [
            (AccessMode::ReadOnly, "read-only"),
            (AccessMode::WriteGated, "write-gated"),
        ] {
            assert_eq!(mode.to_string(), text);
            assert_eq!(text.parse::<AccessMode>(), Ok(mode));
        }
    }
}
