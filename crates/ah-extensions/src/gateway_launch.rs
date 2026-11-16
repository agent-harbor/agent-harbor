// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launching a connector's MCP server behind the Connector Tool Gateway
//! (`specs/Department-SaaS-Connectors.md` §"`--with` Selection", item 4;
//! milestone M3).
//!
//! The Connector Tool Gateway is the `ah extensions connector-gateway` command:
//! a stdio MCP proxy that enforces a connector's `[connector_policy]` on every
//! `tools/call`. For that to be a boundary, the agent must have **no** route to
//! the connector's MCP server that does not go through it. Both launch paths
//! (the CLI's and the server's task materialization) therefore rewrite each
//! connector's declared MCP server with [`wrap_connector_servers`] before it is
//! handed to the agent.
//!
//! What this binds is the agent's **MCP** route to the connector. Until the
//! credential broker placeholders exist (`specs/Department-SaaS-Connectors.md`
//! §"The interceptor", "What the gateway binds today"; M7), a launch resolves
//! an Extension's credentials to their cleartext secrets in the sandbox, so a
//! process that reads one could reach the SaaS API without this gateway. A
//! connector with write-gated tools that declares a credential is therefore
//! refused outright ([`refuse_cleartext_write_gated_credentials`]), and so is
//! one launched without a session ([`require_session_for_write_gated`]).
//!
//! The wrapper fails closed: a connector server the proxy cannot sit in front of
//! (an `http`/`sse` endpoint, or a stdio entry with no command) refuses the
//! launch, and so does a launch from a process that cannot name an `ah`
//! executable to run the gateway ([`gateway_executable`]).

use std::path::{Path, PathBuf};

use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use ah_domain_types::{McpServerConfig, McpTransportType};

use crate::schema::ExtraManifest;

/// The environment variable that names the `ah` executable to run the gateway
/// ([`gateway_executable`]).
pub const GATEWAY_EXECUTABLE_ENV: &str = "AH_CONNECTOR_GATEWAY_EXE";

/// The subcommand words that reach the gateway: `ah extensions
/// connector-gateway`.
pub const GATEWAY_SUBCOMMAND: [&str; 2] = ["extensions", "connector-gateway"];

/// A launch cannot put a connector behind the gateway.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GatewayLaunchError {
    /// A connector's MCP server is not a stdio server, or has no command.
    #[error(
        "refusing to launch: connector '{extension}' declares the MCP server '{server}' over a \
         transport the Connector Tool Gateway cannot sit in front of (only a stdio server with \
         a command can be proxied); launching it directly would give the agent a route to the \
         connector's write tools that bypasses its policy"
    )]
    UnproxiableServer {
        /// The connector Extension.
        extension: String,
        /// The MCP server's name.
        server: String,
    },
    /// No `ah` executable could be found to run the gateway.
    #[error(
        "refusing to launch connector Extensions: no `ah` executable could be found to run the \
         Connector Tool Gateway ({0})"
    )]
    NoExecutable(String),
    /// A connector with write-gated tools declares a credential that this
    /// launch would put into the sandbox in cleartext
    /// ([`refuse_cleartext_write_gated_credentials`]).
    #[error(
        "refusing to launch: connector '{extension}' has write-gated tools and declares the \
         credential '{credential}', which a launch today injects into the agent's sandbox in \
         cleartext. A process in the sandbox holding it could call the SaaS API directly and \
         perform a write-gated effect without an approval. Write-gated connectors with \
         credentials are refused until credential brokering (Department SaaS Connectors M7) \
         keeps the secret out of the sandbox; launch the connector without its write-gated \
         tools, or without the credential"
    )]
    CleartextWriteGatedCredential {
        /// The connector Extension.
        extension: String,
        /// The first credential it declares.
        credential: String,
    },
    /// A connector with write-gated tools is launched without a session the
    /// daemon knows ([`require_session_for_write_gated`]).
    #[error(
        "refusing to launch: connector '{extension}' has write-gated tools, and this launch has \
         no Agent Harbor session id. A write-gated call is held as an approval proposal for the \
         session that made it, and the daemon refuses a proposal without a session it knows. \
         Launch through `ah <agent>` (which registers the session with the local daemon) or \
         pass `--session-id` / AH_SESSION_ID naming a session the daemon knows"
    )]
    NoSession {
        /// The connector Extension.
        extension: String,
    },
}

/// Whether `manifest` is a connector with at least one write-gated tool.
fn has_write_gated_tools(manifest: &ExtraManifest) -> bool {
    manifest
        .connector_policy
        .as_ref()
        .is_some_and(|policy| !policy.write_gated_tools.is_empty())
}

/// Refuse a launch of a connector with write-gated tools that has no session
/// id (`specs/Department-SaaS-Connectors.md` §"Approval Proposals", "Which
/// workspace").
///
/// The server holds a write-gated call only for a session it knows, and takes
/// the proposal's workspace from its own record of that session (operator
/// decision B). A launch without a session could never hold a call, so it is
/// refused up front with a clear reason instead of failing every write-gated
/// call later. A blank id counts as none. Whether the id names a session the
/// daemon knows is the server's check, at `POST /api/v1/proposals`.
pub fn require_session_for_write_gated<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtraManifest)>,
    session: Option<&str>,
) -> Result<(), GatewayLaunchError> {
    if session.is_some_and(|id| !id.trim().is_empty()) {
        return Ok(());
    }
    match manifests.into_iter().find(|(_, manifest)| has_write_gated_tools(manifest)) {
        Some((name, _)) => Err(GatewayLaunchError::NoSession {
            extension: name.to_string(),
        }),
        None => Ok(()),
    }
}

/// Refuse a launch that would put a write-gated connector's credential into
/// the sandbox in cleartext (`specs/Department-SaaS-Connectors.md` §"The
/// interceptor", "Write-gated connectors with credentials are refused").
///
/// Until credential brokering exists (the milestone plan's M7), every
/// `[[credentials]]` entry a launched Extension declares is resolved to its
/// secret and handed to the sandbox (an environment variable, a file or a
/// keychain entry). For a connector with `write_gated_tools` that would make
/// the write gate decorative: the agent's MCP route goes through the gateway,
/// but any process in the sandbox could read the secret and call the SaaS API
/// itself. So such a connector is refused outright, on both launch paths,
/// before anything is translated or materialized. A connector with only
/// read-only and forbidden tools, or with write-gated tools and no declared
/// credential, launches as before.
pub fn refuse_cleartext_write_gated_credentials<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtraManifest)>,
) -> Result<(), GatewayLaunchError> {
    for (name, manifest) in manifests {
        if !has_write_gated_tools(manifest) {
            continue;
        }
        if let Some(credential) = manifest.credentials.first() {
            return Err(GatewayLaunchError::CleartextWriteGatedCredential {
                extension: name.to_string(),
                credential: credential.name.clone(),
            });
        }
    }
    Ok(())
}

/// The `ah` executable that runs the gateway: the current executable when it is
/// `ah`, else an `ah` next to it (the server binary and `ah` ship together).
///
/// `AH_CONNECTOR_GATEWAY_EXE` (an absolute path) overrides both, for a
/// deployment whose server binary is not shipped beside `ah`, and for tests that
/// launch from a process that is not `ah`.
pub fn gateway_executable() -> Result<PathBuf, GatewayLaunchError> {
    if let Some(overridden) = std::env::var_os(GATEWAY_EXECUTABLE_ENV).map(PathBuf::from) {
        if overridden.is_absolute() {
            return Ok(overridden);
        }
        return Err(GatewayLaunchError::NoExecutable(format!(
            "{GATEWAY_EXECUTABLE_ENV} must be an absolute path, got {}",
            overridden.display()
        )));
    }
    let current =
        std::env::current_exe().map_err(|err| GatewayLaunchError::NoExecutable(err.to_string()))?;
    let is_ah = |path: &Path| path.file_stem().is_some_and(|stem| stem == "ah");
    if is_ah(&current) {
        return Ok(current);
    }
    let sibling = current.with_file_name(if cfg!(windows) { "ah.exe" } else { "ah" });
    if sibling.is_file() {
        return Ok(sibling);
    }
    // A test binary or an embedding process: still the best statement of what
    // ran this, and the caller can see which executable it was.
    Err(GatewayLaunchError::NoExecutable(format!(
        "{} is not `ah` and has no `ah` beside it",
        current.display()
    )))
}

/// The connector Extensions among `manifests` (those declaring a
/// `[connector_policy]`), each with the names of the MCP servers it declares.
pub fn connector_servers<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtraManifest)>,
) -> Vec<(String, Vec<String>)> {
    manifests
        .into_iter()
        .filter(|(_, manifest)| manifest.connector_policy.is_some())
        .map(|(name, manifest)| {
            (
                name.to_string(),
                manifest.mcp_servers.iter().map(|server| server.name.clone()).collect(),
            )
        })
        .collect()
}

/// Put every connector's stdio MCP server behind the gateway, in the MCP
/// configuration a launch hands to the agent.
///
/// `connectors` maps each connector Extension to the names of its declared MCP
/// servers ([`connector_servers`]). A listed server in `servers` is rewritten to
/// run `<ah> extensions connector-gateway --extension <ext> [--session <id>]
/// [--session-trust-class third-party-no-store] -- <its command> <its args>`,
/// keeping its environment. The session id, when the launch has one, is what
/// every proposal the gateway holds is bound to: the server takes the
/// proposal's workspace from its record of that session, so no workspace is
/// passed. A server that is not a connector's is left alone.
///
/// `grant` is the launch's third-party grant marker. Under a grant the gateway
/// is told the session is `third-party-no-store`, where it refuses a tool call
/// whose arguments carry an `[AH_TKN_…]` token (nothing can restore it there;
/// Department SaaS Connectors M7f). Only the strict spelling is ever emitted,
/// so the flag can make the gateway's class stricter and never weaker; the
/// gateway also reads the marker from its own environment as a floor.
pub fn wrap_connector_servers(
    servers: &mut [McpServerConfig],
    connectors: &[(String, Vec<String>)],
    ah_executable: &Path,
    session: Option<&str>,
    grant: ThirdPartyGrantPresence,
) -> Result<(), GatewayLaunchError> {
    for server in servers.iter_mut() {
        let Some((extension, _)) = connectors
            .iter()
            .find(|(_, names)| names.iter().any(|name| name == &server.name))
        else {
            continue;
        };
        match (&server.transport_type, &server.command) {
            (McpTransportType::Stdio | McpTransportType::Local, Some(command)) => {
                let mut args: Vec<String> =
                    GATEWAY_SUBCOMMAND.iter().map(ToString::to_string).collect();
                args.extend(["--extension".to_string(), extension.clone()]);
                if let Some(session) = session {
                    args.extend(["--session".to_string(), session.to_string()]);
                }
                if grant == ThirdPartyGrantPresence::Present {
                    args.extend([
                        "--session-trust-class".to_string(),
                        SessionTrustClass::THIRD_PARTY_NO_STORE_ID.to_string(),
                    ]);
                }
                args.extend(["--".to_string(), command.clone()]);
                args.extend(server.args.take().unwrap_or_default());
                server.command = Some(ah_executable.to_string_lossy().into_owned());
                server.args = Some(args);
            }
            _ => {
                return Err(GatewayLaunchError::UnproxiableServer {
                    extension: extension.clone(),
                    server: server.name.clone(),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::STRIPE_FINANCE_TOML;

    fn server(name: &str, transport: McpTransportType, command: Option<&str>) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            transport_type: transport,
            command: command.map(str::to_string),
            args: command.map(|_| {
                vec![
                    "stripe".to_string(),
                    "--mode".to_string(),
                    "write-gated".to_string(),
                ]
            }),
            url: None,
            env: Some([("STRIPE_API_KEY".to_string(), "placeholder".to_string())].into()),
            headers: None,
            timeout: None,
            tools: None,
        }
    }

    #[test]
    fn a_connectors_stdio_server_is_rewritten_to_run_behind_the_gateway() {
        let manifest: ExtraManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let connectors = connector_servers([("stripe-finance", &manifest)]);
        assert_eq!(
            connectors,
            [("stripe-finance".to_string(), vec!["stripe".to_string()])]
        );

        let mut servers = vec![
            server("stripe", McpTransportType::Stdio, Some("ah-mcp-connector")),
            server("unrelated", McpTransportType::Http, None),
        ];
        wrap_connector_servers(
            &mut servers,
            &connectors,
            Path::new("/opt/ah"),
            Some("session-7"),
            ThirdPartyGrantPresence::Absent,
        )
        .unwrap();
        assert_eq!(servers[0].command.as_deref(), Some("/opt/ah"));
        assert_eq!(
            servers[0].args.as_deref().unwrap(),
            [
                "extensions",
                "connector-gateway",
                "--extension",
                "stripe-finance",
                "--session",
                "session-7",
                "--",
                "ah-mcp-connector",
                "stripe",
                "--mode",
                "write-gated"
            ]
        );
        assert_eq!(
            servers[0].env.as_ref().unwrap().get("STRIPE_API_KEY").map(String::as_str),
            Some("placeholder"),
            "the server's environment is kept"
        );
        assert_eq!(
            servers[1].url, None,
            "a server that is not a connector's is untouched"
        );
        assert!(servers[1].command.is_none());

        // Under a third-party grant the gateway is told the strict class (and
        // never the trusted spelling without one, above).
        let mut servers = vec![server(
            "stripe",
            McpTransportType::Stdio,
            Some("ah-mcp-connector"),
        )];
        wrap_connector_servers(
            &mut servers,
            &connectors,
            Path::new("/opt/ah"),
            Some("session-7"),
            ThirdPartyGrantPresence::Present,
        )
        .unwrap();
        let args = servers[0].args.as_deref().unwrap();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--session-trust-class", "third-party-no-store"]),
            "{args:?}"
        );
        let separator = args.iter().position(|arg| arg == "--").unwrap();
        assert!(
            args.iter().position(|arg| arg == "--session-trust-class").unwrap() < separator,
            "the class is the gateway's option, not the server's argument: {args:?}"
        );
    }

    #[test]
    fn a_connector_server_the_gateway_cannot_proxy_refuses_the_launch() {
        let connectors = vec![("stripe-finance".to_string(), vec!["stripe".to_string()])];
        for bad in [
            server("stripe", McpTransportType::Http, None),
            server("stripe", McpTransportType::Sse, None),
            server("stripe", McpTransportType::Stdio, None),
        ] {
            let mut servers = vec![bad];
            let err = wrap_connector_servers(
                &mut servers,
                &connectors,
                Path::new("/opt/ah"),
                None,
                ThirdPartyGrantPresence::Absent,
            )
            .expect_err("not proxyable");
            assert_eq!(
                err,
                GatewayLaunchError::UnproxiableServer {
                    extension: "stripe-finance".to_string(),
                    server: "stripe".to_string()
                }
            );
        }
    }

    /// `STRIPE_FINANCE_TOML` with a declared credential.
    fn with_credential(manifest: &str) -> String {
        format!(
            "{manifest}\n[[credentials]]\nname = \"stripe-api-key\"\nkind = \"api_key\"\ninject_as = {{ env = \"STRIPE_API_KEY\" }}\n"
        )
    }

    #[test]
    fn a_write_gated_connector_with_a_credential_is_refused_until_brokering_exists() {
        use crate::test_support::MERCURY_TREASURY_TOML;
        let gated: ExtraManifest = toml::from_str(&with_credential(STRIPE_FINANCE_TOML)).unwrap();
        let err = refuse_cleartext_write_gated_credentials([("stripe-finance", &gated)])
            .expect_err("a write-gated connector with a cleartext credential");
        assert_eq!(
            err,
            GatewayLaunchError::CleartextWriteGatedCredential {
                extension: "stripe-finance".to_string(),
                credential: "stripe-api-key".to_string(),
            }
        );
        let message = err.to_string();
        assert!(message.contains("stripe-finance"), "{message}");
        assert!(message.contains("cleartext"), "{message}");
        assert!(message.contains("M7"), "{message}");

        // Without a credential, or without write-gated tools, it launches.
        let no_credential: ExtraManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let read_only: ExtraManifest =
            toml::from_str(&with_credential(MERCURY_TREASURY_TOML)).unwrap();
        refuse_cleartext_write_gated_credentials([
            ("stripe-finance", &no_credential),
            ("mercury-brex-treasury", &read_only),
        ])
        .expect("nothing to refuse");

        // One refused connector refuses the whole launch, wherever it sits.
        assert!(
            refuse_cleartext_write_gated_credentials([
                ("mercury-brex-treasury", &read_only),
                ("stripe-finance", &gated),
            ])
            .is_err()
        );
    }

    #[test]
    fn a_write_gated_connector_without_a_session_is_refused() {
        use crate::test_support::MERCURY_TREASURY_TOML;
        let gated: ExtraManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let read_only: ExtraManifest = toml::from_str(MERCURY_TREASURY_TOML).unwrap();
        for session in [None, Some(""), Some("  ")] {
            let err = require_session_for_write_gated(
                [
                    ("mercury-brex-treasury", &read_only),
                    ("stripe-finance", &gated),
                ],
                session,
            )
            .expect_err("no session");
            assert_eq!(
                err,
                GatewayLaunchError::NoSession {
                    extension: "stripe-finance".to_string()
                },
                "{session:?}"
            );
        }
        require_session_for_write_gated([("stripe-finance", &gated)], Some("s-1"))
            .expect("a session id");
        require_session_for_write_gated([("mercury-brex-treasury", &read_only)], None)
            .expect("a read-only connector needs no session");
    }

    #[test]
    fn a_non_connector_manifest_contributes_nothing() {
        let plain: ExtraManifest = toml::from_str(
            "name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"c\"\n",
        )
        .unwrap();
        assert!(connector_servers([("plain", &plain)]).is_empty());
    }
}
