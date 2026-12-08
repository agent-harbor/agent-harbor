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
//! What this binds is the agent's **MCP** route to the connector. Its other
//! route, the network, is closed by the credential: every connector credential
//! is brokered (operator decision G; Department SaaS Connectors M7d), so the
//! sandbox holds only `ah_broker_ref:<svc>:<cred>`
//! ([`connector_credential_placeholder`]) and the session's egress broker,
//! outside the sandbox, substitutes the secret towards the connector's allowed
//! hosts alone. A launch path that cannot broker would put the secret into the
//! sandbox in cleartext, and there a connector with write-gated tools that
//! declares a credential is refused outright
//! ([`refuse_cleartext_write_gated_credentials`] with
//! [`ConnectorCredentialDelivery::Cleartext`]); a connector launched without
//! a session is refused on every path ([`require_session_for_connectors`]),
//! and no gateway is ever started without `--session`
//! ([`wrap_connector_servers`]).
//!
//! The wrapper fails closed: a connector server the proxy cannot sit in front of
//! (an `http`/`sse` endpoint, or a stdio entry with no command) refuses the
//! launch, and so does a launch from a process that cannot name an `ah`
//! executable to run the gateway ([`gateway_executable`]).

use std::path::{Path, PathBuf};

use ah_config_types::session_trust::{SessionTrustClass, ThirdPartyGrantPresence};
use ah_domain_types::{McpServerConfig, McpTransportType};

use crate::schema::ExtensionManifest;

/// The environment variable that names the `ah` executable to run the gateway
/// ([`gateway_executable`]).
pub const GATEWAY_EXECUTABLE_ENV: &str = "AH_CONNECTOR_GATEWAY_EXE";

/// The program every built-in connector manifest declares
/// (`command = "ah-mcp-connector"`): the connector server that ships beside
/// `ah` in every distribution (`specs/Department-SaaS-Connectors.md` § The
/// connector server, operator decision S).
pub const BUILTIN_CONNECTOR_SERVER: &str = "ah-mcp-connector";

/// Where the connector Extension a gateway enforces was resolved from, which
/// decides how its server's program is found ([`resolve_connector_server`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorOrigin {
    /// A built-in Extension of the `ah-lib` that shipped with `ah`, not
    /// shadowed by an installed one.
    BuiltIn,
    /// An installed Extension (a third-party one, or an installed copy that
    /// shadows a built-in of the same name).
    Installed,
}

/// The variable through which the REST server's task launch hands connectors
/// of the task's own set to the launcher it spawns (`ah <agent>`, `ah agent
/// start` or `ah acp client`): their Extension directories, as a platform path
/// list (`std::env::join_paths`). Which connectors are handed over is
/// [`is_handed_off_connector`].
///
/// The server resolves and materializes a task's Extensions itself, holds no
/// vault and runs no LLM proxy; the launcher does both. For a connector that
/// declares credentials it starts the session's egress broker, materializes
/// the credentials as broker placeholders and gives the connector's servers
/// (which reach it in its `--mcp-config`) the broker's proxy and CA
/// (Department SaaS Connectors M7d). For a connector that declares
/// `shield_patterns` it resolves them ([`connector_shield_patterns`]) and
/// hands their union to the session's LLM proxy, refusing the launch when the
/// agent's LLM traffic would not pass through that proxy (M7f, operator
/// decision E). The name predates M7f, when only credentialed connectors were
/// handed over; it is kept because it is the contract between the two
/// processes.
pub const HANDED_OFF_CONNECTORS_ENV: &str = "AH_BROKERED_CONNECTOR_EXTENSIONS";

/// Whether a REST server's task launch hands the Extension `manifest` to the
/// launcher it spawns ([`HANDED_OFF_CONNECTORS_ENV`]): a connector
/// (`[connector_policy]`) that declares a session credential (`[[credentials]]`,
/// which only the launcher's broker may hold) or at least one
/// `shield_patterns` entry (which only the session's LLM proxy, started by the
/// launcher, can apply). Executor credentials are not counted: they are never
/// bound into the session.
pub fn is_handed_off_connector(manifest: &ExtensionManifest) -> bool {
    manifest.connector_policy.as_ref().is_some_and(|policy| {
        !manifest.credentials.is_empty() || !policy.shield_patterns.is_empty()
    })
}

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
    /// A built-in connector's server is not installed beside `ah`
    /// ([`resolve_connector_server`]).
    #[error(
        "refusing to start the built-in connector '{extension}': its server `{BUILTIN_CONNECTOR_SERVER}` \
         is not installed beside the `ah` executable (looked for {}). A built-in connector runs \
         only the server that shipped with `ah`, never one found on PATH; reinstall Agent Harbor, \
         or install a package that ships `{BUILTIN_CONNECTOR_SERVER}` beside `ah`",
        .looked_for.iter().map(|path| path.display().to_string()).collect::<Vec<_>>().join(", ")
    )]
    BuiltinServerNotBesideAh {
        /// The built-in connector Extension.
        extension: String,
        /// The paths that were checked, in order.
        looked_for: Vec<PathBuf>,
    },
    /// A connector with write-gated tools declares a credential that this
    /// launch would put into the sandbox in cleartext
    /// ([`refuse_cleartext_write_gated_credentials`]).
    #[error(
        "refusing to launch: connector '{extension}' has write-gated tools and declares the \
         credential '{credential}', which this launch path cannot broker and would inject into \
         the agent's sandbox in cleartext. A process in the sandbox holding it could call the \
         SaaS API directly and perform a write-gated effect without an approval. A write-gated \
         connector's credential reaches a session only through the session's egress broker \
         (Department SaaS Connectors M7d); launch it where the broker runs (`ah <agent>` on the \
         local executor), or without its write-gated tools or its credential"
    )]
    CleartextWriteGatedCredential {
        /// The connector Extension.
        extension: String,
        /// The first credential it declares.
        credential: String,
    },
    /// A connector is launched without a session
    /// ([`require_session_for_connectors`], [`wrap_connector_servers`]).
    #[error(
        "refusing to launch: connector '{extension}' needs an Agent Harbor session, and this \
         launch has no Agent Harbor session id. Every connector call belongs to a session: the \
         session's capability policy decides its reads, and a write-gated call is held as an \
         approval proposal for it. Launch through `ah <agent>` (which registers the session with \
         the local daemon) or pass `--session-id` / AH_SESSION_ID naming a session the daemon \
         knows"
    )]
    NoSession {
        /// The connector Extension.
        extension: String,
    },
    /// Connectors declare `shield_patterns`, and this launch's LLM traffic
    /// does not pass through a proxy that applies them
    /// ([`refuse_shield_patterns_without_a_shielding_proxy`]).
    #[error(
        "refusing to launch: connector(s) {connectors:?} declare shield_patterns {patterns:?}, \
         which run in the session's LLM proxy, but this launch's LLM traffic does not pass \
         through a shielding proxy ({why}). The connectors' data would reach the provider \
         untokenized; launch them where the session's LLM traffic passes the shielding proxy \
         (`ah <agent>` on the local executor with request capture on: no --no-monitoring, no \
         provider endpoint override, no --llm-api-proxy-url), or launch without these connectors"
    )]
    UnshieldedShieldPatterns {
        /// The connector Extensions that declare at least one pattern, in
        /// launch order.
        connectors: Vec<String>,
        /// The union of their pattern names, first-seen order, no duplicates.
        patterns: Vec<String>,
        /// What routes the launch's LLM traffic around the shielding proxy.
        why: String,
    },
    /// A connector declares a `shield_patterns` name that is not in the
    /// department registry ([`connector_shield_patterns`]).
    #[error("refusing to launch: connector '{connector}' declares {unknown}")]
    UnknownShieldPattern {
        /// The connector Extension.
        connector: String,
        /// The registry's refusal, naming the pattern and the known names.
        unknown: ah_active_proxy::shield::UnknownShieldPattern,
    },
    /// A `third_party_no_store` session enables connectors that declare
    /// credentials, session or executor
    /// ([`refuse_credentialed_connectors_in_third_party_session`]).
    #[error(
        "refusing to launch: this is a third_party_no_store session (a third-party grant is in \
         force), and connector(s) {connectors:?} declare credentials (session [[credentials]] \
         or executor credentials, [[executor_credentials]]). A session credential reaches the \
         session only through the egress broker the launcher runs, under the launcher's uid, \
         and an executor credential reaches the session's approved calls only through the \
         broker the approved-call executor runs, under the server's uid; a third-party session \
         must trust neither with the secret. Connector credentials in such sessions wait for \
         the out-of-uid credential broker to serve connector hosts (Department SaaS \
         Connectors M8). Launch without these connectors, or in a trusted-local session"
    )]
    CredentialedConnectorInThirdPartySession {
        /// The connector Extensions that declare at least one credential of
        /// either kind, in launch order.
        connectors: Vec<String>,
    },
}

/// Refuse a `third_party_no_store` session that enables a connector declaring
/// credentials, whatever its tool tiers (`specs/Department-SaaS-Connectors.md`
/// § "Vault Sealing & OAuth2 Flows", item 3; operator decision F3).
///
/// Every connector credential is brokered (decision G), and the broker
/// decision F chose runs beside the launcher under the launcher's uid. A
/// session under a third-party grant must not have its credentials held at
/// that uid, so until the out-of-uid broker serves connector hosts (M8) such
/// a session cannot be given a connector credential at all: today's launch
/// would put the secret into the sandbox in cleartext, and a brokered launch
/// would trust the wrong process with it. Every launch path calls this
/// before anything is translated, materialized or injected. Connectors
/// without credentials, non-connector Extensions, and every connector in a
/// trusted-local session are allowed.
///
/// "Credentialed" here counts `[[executor_credentials]]` as well as
/// `[[credentials]]` (the platform's Third-Party-Web-Integration.md
/// § "Department SaaS connector hosts through the out-of-uid broker", rule 9,
/// last bullet; decision 5). An executor credential is never bound into the
/// session, but the approved-call executor binds it in a launcher broker
/// under the REST server's uid, which a session under a third-party grant
/// must not trust either, so an executor-only connector (the built-in
/// `quickbooks-accounting`) is refused until its approved calls bind through
/// the out-of-uid broker. This predicate is deliberately wider than the
/// launch's own `is_credentialed_connector` (in `ah-cli`), which decides what
/// the session's broker binds and so ignores executor credentials.
pub fn refuse_credentialed_connectors_in_third_party_session<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtensionManifest)>,
    grant: ThirdPartyGrantPresence,
) -> Result<(), GatewayLaunchError> {
    if grant == ThirdPartyGrantPresence::Absent {
        return Ok(());
    }
    let mut connectors: Vec<String> = Vec::new();
    for (name, manifest) in manifests {
        let credentialed =
            !manifest.credentials.is_empty() || !manifest.executor_credentials.is_empty();
        if manifest.connector_policy.is_some()
            && credentialed
            && !connectors.iter().any(|known| known == name)
        {
            connectors.push(name.to_string());
        }
    }
    if connectors.is_empty() {
        return Ok(());
    }
    Err(GatewayLaunchError::CredentialedConnectorInThirdPartySession { connectors })
}

/// Refuse a launch whose connectors declare `shield_patterns` when its LLM
/// traffic does not pass through a shielding proxy
/// (`specs/Department-SaaS-Connectors.md` § "Where the patterns run: the
/// session's LLM proxy"; operator decision E, Department SaaS Connectors M7f).
///
/// The patterns run only in the session's `llm-api-proxy`. A launch path that
/// cannot hand them to one would put connector data into the agent's context
/// and on to the provider untokenized while the connector appears shielded, so
/// each such path calls this with `why`, a description of what routes the
/// traffic around the proxy, before anything is translated, materialized or
/// started: the local launch on an unshielded route, a REST server's task that
/// may be handed off without its Extension selection, a role's set, and the
/// remote-executor delivery. A launch whose connectors declare no pattern is
/// allowed.
pub fn refuse_shield_patterns_without_a_shielding_proxy<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtensionManifest)>,
    why: &str,
) -> Result<(), GatewayLaunchError> {
    let mut connectors: Vec<String> = Vec::new();
    let mut patterns: Vec<String> = Vec::new();
    for (name, manifest) in manifests {
        let Some(policy) = manifest
            .connector_policy
            .as_ref()
            .filter(|policy| !policy.shield_patterns.is_empty())
        else {
            continue;
        };
        if !connectors.iter().any(|known| known == name) {
            connectors.push(name.to_string());
        }
        for pattern in &policy.shield_patterns {
            if !patterns.contains(pattern) {
                patterns.push(pattern.clone());
            }
        }
    }
    if connectors.is_empty() {
        return Ok(());
    }
    Err(GatewayLaunchError::UnshieldedShieldPatterns {
        connectors,
        patterns,
        why: why.to_string(),
    })
}

/// The union of the connectors' `shield_patterns` among `manifests`, resolved
/// in the department registry, in first-seen order and without duplicates
/// (Department SaaS Connectors M7f, operator decision E;
/// `specs/Outbound-Secret-Shielding.md` § Department pattern registry).
///
/// This is the one resolution every launch path runs before anything is
/// materialized: the local `ah <agent>` launch over its own set and over the
/// connectors a REST server's task launch handed it
/// ([`HANDED_OFF_CONNECTORS_ENV`]), and the REST server over the task's set
/// before it is materialized into the workspace. Fails closed: a name outside
/// the registry refuses the launch, naming the connector and the pattern. An
/// Extension without a `[connector_policy]` contributes nothing.
pub fn connector_shield_patterns<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtensionManifest)>,
) -> Result<Vec<ah_active_proxy::shield::ShieldPattern>, GatewayLaunchError> {
    let mut union: Vec<ah_active_proxy::shield::ShieldPattern> = Vec::new();
    for (name, manifest) in manifests {
        let Some(policy) = manifest.connector_policy.as_ref() else {
            continue;
        };
        let resolved = ah_active_proxy::shield::resolve_patterns(&policy.shield_patterns).map_err(
            |unknown| GatewayLaunchError::UnknownShieldPattern {
                connector: name.to_string(),
                unknown,
            },
        )?;
        for pattern in resolved {
            if !union.contains(&pattern) {
                union.push(pattern);
            }
        }
    }
    Ok(union)
}

/// How a launch path delivers a connector's credentials to the session
/// (operator decisions C and G).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectorCredentialDelivery {
    /// The session's egress broker holds the secrets; the sandbox is given
    /// only `ah_broker_ref:<svc>:<cred>` (decision G). The local launch on
    /// Linux and macOS, and the REST server's task launch, which hands its
    /// connectors to that launch.
    Brokered,
    /// The secret would be materialized in the sandbox: a launch path with no
    /// broker. Decision C refuses a write-gated connector's credential here.
    Cleartext,
}

/// The broker placeholder a connector's `credential` is materialized as in
/// the sandbox: `ah_broker_ref:<service>:<name>`, `<service>` being the vault
/// service the credential declares (operator decision H). `None` for a
/// credential that declares no service or whose names are not placeholder
/// components, which manifest validation refuses for a connector.
pub fn connector_credential_placeholder(credential: &crate::schema::Credential) -> Option<String> {
    ah_domain_types::egress_host::broker_placeholder(
        credential.service.as_deref()?,
        &credential.name,
    )
}

/// Whether `manifest` is a connector with at least one write-gated tool.
fn has_write_gated_tools(manifest: &ExtensionManifest) -> bool {
    manifest
        .connector_policy
        .as_ref()
        .is_some_and(|policy| !policy.write_gated_tools.is_empty())
}

/// Refuse a launch of any connector (an Extension with a `[connector_policy]`)
/// that has no session id (`specs/Department-SaaS-Connectors.md` § "Every
/// connector call has a session", item 1, which widens operator decision B
/// from the connectors with write-gated tools to every connector).
///
/// A connector call always belongs to a session: the gateway decides a read
/// from the session's effective capability policy (APR-AREQ11), and the
/// server holds a write-gated call only for a session it knows, taking the
/// proposal's workspace from its own record of it (decision B). A launch
/// without a session is refused up front, naming the first connector, before
/// anything is translated, written or injected. A blank id counts as none.
/// Whether the id names a session the daemon knows is the server's check.
/// A set with no connector needs no session.
pub fn require_session_for_connectors<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtensionManifest)>,
    session: Option<&str>,
) -> Result<(), GatewayLaunchError> {
    if session.is_some_and(|id| !id.trim().is_empty()) {
        return Ok(());
    }
    match manifests.into_iter().find(|(_, manifest)| manifest.connector_policy.is_some()) {
        Some((name, _)) => Err(GatewayLaunchError::NoSession {
            extension: name.to_string(),
        }),
        None => Ok(()),
    }
}

/// Refuse a launch that would put a write-gated connector's credential into
/// the sandbox in cleartext (`specs/Department-SaaS-Connectors.md` §"The
/// interceptor", "Write-gated connectors with credentials"; operator decision
/// C).
///
/// A credential in the sandbox in cleartext would make the write gate
/// decorative: the agent's MCP route goes through the gateway, but any process
/// in the sandbox could read the secret and call the SaaS API itself. Every
/// connector credential is brokered (decision G), so on a `delivery` of
/// [`ConnectorCredentialDelivery::Brokered`] the sandbox holds only the
/// placeholder and nothing is refused: decision C lifted with M7d. A launch
/// path that would still materialize the secret
/// ([`ConnectorCredentialDelivery::Cleartext`]) refuses such a connector
/// outright, before anything is translated or materialized. A connector with
/// only read-only and forbidden tools, or with write-gated tools and no
/// declared credential, launches either way.
pub fn refuse_cleartext_write_gated_credentials<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtensionManifest)>,
    delivery: ConnectorCredentialDelivery,
) -> Result<(), GatewayLaunchError> {
    if delivery == ConnectorCredentialDelivery::Brokered {
        return Ok(());
    }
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

/// The file name of the built-in connector server on this platform
/// (`ah-mcp-connector`, `ah-mcp-connector.exe` on Windows).
pub fn builtin_connector_server_file_name() -> String {
    format!("{BUILTIN_CONNECTOR_SERVER}{}", std::env::consts::EXE_SUFFIX)
}

/// The program the Connector Tool Gateway starts for a connector's declared
/// server command `program` (`specs/Department-SaaS-Connectors.md` § The
/// connector server, "Where the server is found"; operator decision S).
///
/// A **built-in** connector's bare `ah-mcp-connector` is resolved only beside
/// `ah_executable`, the gateway's own `ah`, in the directory of its canonical
/// path: an `ah` reached through a symbolic link (Homebrew's `bin/ah` into
/// `libexec/`) finds the server beside the real binary. It is never looked up
/// on `PATH`. The server receives the connector's credential environment, so
/// a `PATH` entry the workspace or the agent controls must not be able to
/// stand in for it; when it is missing the launch is refused
/// ([`GatewayLaunchError::BuiltinServerNotBesideAh`]) rather than falling back
/// to `PATH`. Unlike the bundled `oq`, the directory of the link itself is
/// not consulted: where the link lives is a `PATH` directory (Homebrew's
/// shared `bin/`, which every formula writes, and macOS reports the invoked
/// path as the executable's), so looking there first would be a `PATH`
/// lookup again. A relative `ah_executable` is refused too, since it would be
/// resolved against the working directory. There is deliberately no
/// environment override: no variable may choose the program a built-in
/// connector's credential is handed to.
///
/// Any other command, including a built-in's command that is not the bare
/// `ah-mcp-connector` and every **installed** (third-party) Extension's
/// command, keeps the ordinary resolution: it is returned unchanged, so the
/// process spawn looks a bare name up on `PATH`.
pub fn resolve_connector_server(
    extension: &str,
    origin: ConnectorOrigin,
    program: &str,
    ah_executable: &Path,
) -> Result<PathBuf, GatewayLaunchError> {
    if origin != ConnectorOrigin::BuiltIn || program != BUILTIN_CONNECTOR_SERVER {
        return Ok(PathBuf::from(program));
    }
    let file_name = builtin_connector_server_file_name();
    let refuse = |looked_for: Vec<PathBuf>| GatewayLaunchError::BuiltinServerNotBesideAh {
        extension: extension.to_string(),
        looked_for,
    };
    // A relative path would be resolved against the working directory, which
    // the workspace controls; `current_exe` always names an absolute one.
    if !ah_executable.is_absolute() {
        return Err(refuse(vec![ah_executable.with_file_name(&file_name)]));
    }
    // Without a canonical path there is no real directory to look in, and the
    // directory the (possibly linked) path names is not one we may use.
    let Some(directory) = dunce::canonicalize(ah_executable)
        .ok()
        .and_then(|canonical| canonical.parent().map(Path::to_path_buf))
    else {
        return Err(refuse(
            ah_executable.parent().map(|dir| dir.join(&file_name)).into_iter().collect(),
        ));
    };
    let candidate = directory.join(&file_name);
    if candidate.is_file() {
        return Ok(candidate);
    }
    Err(refuse(vec![candidate]))
}

/// The connector Extensions among `manifests` (those declaring a
/// `[connector_policy]`), each with the names of the MCP servers it declares.
pub fn connector_servers<'m>(
    manifests: impl IntoIterator<Item = (&'m str, &'m ExtensionManifest)>,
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
/// run `<ah> extensions connector-gateway --extension <ext> --session <id>
/// [--session-trust-class third-party-no-store] -- <its command> <its args>`,
/// keeping its environment. The session id is what the gateway reads the
/// capability policy of and binds every proposal it holds to: the server
/// takes the proposal's workspace from its record of that session, so no
/// workspace is passed. A connector's server is never rewritten without a
/// non-blank session: that refuses the launch with
/// [`GatewayLaunchError::NoSession`] and leaves `servers` unchanged
/// (§ "Every connector call has a session", items 1 and 2). A server that is
/// not a connector's is left alone.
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
    let session = session.map(str::trim).filter(|id| !id.is_empty());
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
                // No gateway without a session. The first connector server
                // refuses it, so none was rewritten before (`servers` is
                // unchanged).
                let Some(session) = session else {
                    return Err(GatewayLaunchError::NoSession {
                        extension: extension.clone(),
                    });
                };
                args.extend(["--extension".to_string(), extension.clone()]);
                args.extend(["--session".to_string(), session.to_string()]);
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
        let manifest: ExtensionManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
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
            "{manifest}\n[[credentials]]\nname = \"stripe-api-key\"\nservice = \"stripe\"\nkind = \"api_key\"\ninject_as = {{ env = \"STRIPE_API_KEY\" }}\n"
        )
    }

    /// Operator decision C as M7d leaves it: a write-gated connector's
    /// credential is refused only where it would reach the sandbox in
    /// cleartext; brokered (every connector credential, decision G) it
    /// launches, and its placeholder names the declared service.
    #[test]
    fn a_write_gated_connector_with_a_credential_is_refused_until_brokering_exists() {
        use crate::test_support::MERCURY_TREASURY_TOML;
        use ConnectorCredentialDelivery::{Brokered, Cleartext};
        let gated: ExtensionManifest =
            toml::from_str(&with_credential(STRIPE_FINANCE_TOML)).unwrap();
        refuse_cleartext_write_gated_credentials([("stripe-finance", &gated)], Brokered)
            .expect("a brokered write-gated connector launches (decision C lifted)");
        assert_eq!(
            connector_credential_placeholder(&gated.credentials[0]).as_deref(),
            Some("ah_broker_ref:stripe:stripe-api-key")
        );
        let err = refuse_cleartext_write_gated_credentials([("stripe-finance", &gated)], Cleartext)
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
        assert!(message.contains("M7d"), "{message}");

        // Without a credential, or without write-gated tools, it launches.
        let no_credential: ExtensionManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let read_only: ExtensionManifest =
            toml::from_str(&with_credential(MERCURY_TREASURY_TOML)).unwrap();
        refuse_cleartext_write_gated_credentials(
            [
                ("stripe-finance", &no_credential),
                ("mercury-brex-treasury", &read_only),
            ],
            Cleartext,
        )
        .expect("nothing to refuse");

        // One refused connector refuses the whole launch, wherever it sits.
        assert!(
            refuse_cleartext_write_gated_credentials(
                [
                    ("mercury-brex-treasury", &read_only),
                    ("stripe-finance", &gated),
                ],
                Cleartext,
            )
            .is_err()
        );
    }

    /// Operator decision F3: under a third-party grant every connector that
    /// declares a credential is refused, read-only or write-gated, all named;
    /// a connector without one, and any connector without the grant, is not.
    #[test]
    fn a_credentialed_connector_is_refused_in_a_third_party_session() {
        use crate::test_support::MERCURY_TREASURY_TOML;
        let gated: ExtensionManifest =
            toml::from_str(&with_credential(STRIPE_FINANCE_TOML)).unwrap();
        let read_only: ExtensionManifest =
            toml::from_str(&with_credential(MERCURY_TREASURY_TOML)).unwrap();
        let bare: ExtensionManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let set = [
            ("mercury-brex-treasury", &read_only),
            ("stripe-plain", &bare),
            ("stripe-finance", &gated),
        ];
        let err = refuse_credentialed_connectors_in_third_party_session(
            set,
            ThirdPartyGrantPresence::Present,
        )
        .expect_err("credentialed connectors under a grant");
        assert_eq!(
            err,
            GatewayLaunchError::CredentialedConnectorInThirdPartySession {
                connectors: vec![
                    "mercury-brex-treasury".to_string(),
                    "stripe-finance".to_string()
                ],
            }
        );
        let message = err.to_string();
        assert!(
            message.contains("third_party_no_store") && message.contains("M8"),
            "{message}"
        );
        refuse_credentialed_connectors_in_third_party_session(
            [("stripe-plain", &bare)],
            ThirdPartyGrantPresence::Present,
        )
        .expect("a connector without credentials launches under a grant");
        refuse_credentialed_connectors_in_third_party_session(set, ThirdPartyGrantPresence::Absent)
            .expect("a trusted-local session is not refused");
    }

    /// Platform Third-Party-Web-Integration.md § "Department SaaS connector
    /// hosts through the out-of-uid broker", rule 9 (last bullet) and
    /// decision 5: the launch-time predicate counts `[[executor_credentials]]`
    /// as well as `[[credentials]]`, so under a third-party grant a connector
    /// that declares only an executor credential is refused like any other
    /// credentialed connector until M8 routes its approved calls through the
    /// out-of-uid broker. Both a synthetic executor-only connector and the
    /// real built-in `quickbooks-accounting` manifest (the one connector that
    /// ships that way) are checked. Controls: the same manifests without the
    /// grant, and a connector with no credential of either kind under it.
    #[test]
    fn an_executor_only_connector_is_refused_in_a_third_party_session() {
        let executor_only: ExtensionManifest = toml::from_str(&format!(
            "{STRIPE_FINANCE_TOML}\n[[executor_credentials]]\nname = \"stripe-write-key\"\n\
             service = \"stripe\"\nkind = \"api_key\"\n\
             inject_as = {{ env = \"STRIPE_API_KEY\" }}\n"
        ))
        .unwrap();
        assert!(
            executor_only.credentials.is_empty() && executor_only.executor_credentials.len() == 1,
            "the fixture declares an executor credential and no session credential"
        );
        let quickbooks_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/extensions/quickbooks-accounting/extension.toml");
        let quickbooks: ExtensionManifest =
            toml::from_str(&std::fs::read_to_string(&quickbooks_path).unwrap()).unwrap();
        assert!(
            quickbooks.credentials.is_empty() && !quickbooks.executor_credentials.is_empty(),
            "quickbooks-accounting gives the session no credential, only the executor one"
        );
        let bare: ExtensionManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let set = [
            ("stripe-executor-only", &executor_only),
            ("stripe-plain", &bare),
            ("quickbooks-accounting", &quickbooks),
        ];

        let err = refuse_credentialed_connectors_in_third_party_session(
            set,
            ThirdPartyGrantPresence::Present,
        )
        .expect_err("executor-only connectors under a grant");
        assert_eq!(
            err,
            GatewayLaunchError::CredentialedConnectorInThirdPartySession {
                connectors: vec![
                    "stripe-executor-only".to_string(),
                    "quickbooks-accounting".to_string()
                ],
            }
        );
        let message = err.to_string();
        assert!(
            message.contains("third_party_no_store")
                && message.contains("executor credentials")
                && message.contains("M8"),
            "{message}"
        );

        refuse_credentialed_connectors_in_third_party_session(set, ThirdPartyGrantPresence::Absent)
            .expect("a trusted-local session is not refused");
        refuse_credentialed_connectors_in_third_party_session(
            [("stripe-plain", &bare)],
            ThirdPartyGrantPresence::Present,
        )
        .expect("a connector with no credential of either kind launches under a grant");
    }

    /// `specs/Department-SaaS-Connectors.md` § "Every connector call has a
    /// session", item 1: every connector, a read-only one included, is
    /// refused without a session id, naming the first connector of the set;
    /// a blank id counts as none. A set with no connector needs no session.
    #[test]
    fn every_connector_without_a_session_is_refused_naming_it() {
        use crate::test_support::MERCURY_TREASURY_TOML;
        let gated: ExtensionManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        let read_only: ExtensionManifest = toml::from_str(MERCURY_TREASURY_TOML).unwrap();
        let plain: ExtensionManifest =
            toml::from_str("name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n").unwrap();
        for session in [None, Some(""), Some("  ")] {
            let err = require_session_for_connectors(
                [
                    ("plain", &plain),
                    ("mercury-brex-treasury", &read_only),
                    ("stripe-finance", &gated),
                ],
                session,
            )
            .expect_err("no session");
            assert_eq!(
                err,
                GatewayLaunchError::NoSession {
                    extension: "mercury-brex-treasury".to_string()
                },
                "{session:?}"
            );
            let message = err.to_string();
            assert!(
                message.contains("mercury-brex-treasury")
                    && message.contains("no Agent Harbor session id"),
                "{message}"
            );
            let err =
                require_session_for_connectors([("mercury-brex-treasury", &read_only)], session)
                    .expect_err("a read-only connector alone needs a session too");
            assert_eq!(
                err,
                GatewayLaunchError::NoSession {
                    extension: "mercury-brex-treasury".to_string()
                },
                "{session:?}"
            );
            require_session_for_connectors([("plain", &plain)], session)
                .expect("a set without a connector needs no session");
        }
        require_session_for_connectors(
            [
                ("mercury-brex-treasury", &read_only),
                ("stripe-finance", &gated),
            ],
            Some("s-1"),
        )
        .expect("a session id");
    }

    /// Item 2 of the same section, on the launch side: a connector's server is
    /// never rewritten into a gateway command without `--session`, whatever
    /// the caller checked before.
    #[test]
    fn a_connector_server_is_never_wrapped_without_a_session() {
        let connectors = vec![("stripe-finance".to_string(), vec!["stripe".to_string()])];
        for session in [None, Some(""), Some(" ")] {
            let mut servers = vec![server(
                "stripe",
                McpTransportType::Stdio,
                Some("ah-mcp-connector"),
            )];
            let before = servers.clone();
            let err = wrap_connector_servers(
                &mut servers,
                &connectors,
                Path::new("/opt/ah"),
                session,
                ThirdPartyGrantPresence::Absent,
            )
            .expect_err("no session");
            assert_eq!(
                err,
                GatewayLaunchError::NoSession {
                    extension: "stripe-finance".to_string()
                },
                "{session:?}"
            );
            assert_eq!(servers, before, "nothing was rewritten: {session:?}");
        }
    }

    #[test]
    fn a_non_connector_manifest_contributes_nothing() {
        let plain: ExtensionManifest = toml::from_str(
            "name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n[[mcp_servers]]\nname = \"s\"\ntype = \"stdio\"\ncommand = \"c\"\n",
        )
        .unwrap();
        assert!(connector_servers([("plain", &plain)]).is_empty());
    }

    /// A manifest of the read-only connector `name` declaring `patterns`.
    fn shield_manifest(name: &str, patterns: &[&str]) -> ExtensionManifest {
        let list: Vec<String> = patterns.iter().map(|p| format!("\"{p}\"")).collect();
        toml::from_str(&format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"x\"\n\
             categories = [\"saas-connector\"]\n[connector_policy]\ndepartment = \"finance\"\n\
             allowed_egress_hosts = [\"api.example\"]\nread_only_tools = [{{ tool = \"t.list\", capability = \"ledger.read\" }}]\n\
             forbidden_tools = [\"*\"]\nshield_patterns = [{}]\n",
            list.join(", ")
        ))
        .unwrap()
    }

    /// M7f: the shared refusal names the declaring connectors in launch order
    /// and the union of their patterns, first-seen and without duplicates,
    /// with the caller's reason; connectors declaring no pattern (and
    /// non-connectors) neither appear in it nor cause it.
    #[test]
    fn shield_patterns_without_a_shielding_proxy_are_refused_naming_them() {
        let a = shield_manifest("ledger-a", &["iban", "routing_number"]);
        let plain = shield_manifest("ledger-plain", &[]);
        let b = shield_manifest("ledger-b", &["routing_number", "tax_id_ein_ssn"]);
        let err = refuse_shield_patterns_without_a_shielding_proxy(
            [("ledger-a", &a), ("ledger-plain", &plain), ("ledger-b", &b)],
            "capture is off",
        )
        .expect_err("pattern-declaring connectors are refused");
        assert_eq!(
            err,
            GatewayLaunchError::UnshieldedShieldPatterns {
                connectors: vec!["ledger-a".to_string(), "ledger-b".to_string()],
                patterns: vec![
                    "iban".to_string(),
                    "routing_number".to_string(),
                    "tax_id_ein_ssn".to_string()
                ],
                why: "capture is off".to_string(),
            }
        );
        let message = err.to_string();
        assert!(
            message.starts_with(
                "refusing to launch: connector(s) [\"ledger-a\", \"ledger-b\"] declare \
                 shield_patterns [\"iban\", \"routing_number\", \"tax_id_ein_ssn\"]"
            ) && message.contains("(capture is off)"),
            "{message}"
        );

        let stripe: ExtensionManifest = toml::from_str(STRIPE_FINANCE_TOML).unwrap();
        refuse_shield_patterns_without_a_shielding_proxy(
            [("ledger-plain", &plain), ("stripe-finance", &stripe)],
            "capture is off",
        )
        .expect("connectors declaring no pattern are not refused");
    }

    /// M7f: the one resolution every launch path runs is the union of the
    /// connectors' patterns in first-seen order without duplicates; an
    /// unknown name refuses, naming the connector and the pattern; a
    /// non-connector contributes nothing.
    #[test]
    fn connector_shield_patterns_are_the_resolved_union_and_refuse_unknown_names() {
        use ah_active_proxy::shield::ShieldPattern;
        let a = shield_manifest("ledger-a", &["iban", "routing_number"]);
        let b = shield_manifest("ledger-b", &["routing_number", "tax_id_ein_ssn"]);
        let plain: ExtensionManifest =
            toml::from_str("name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n").unwrap();
        let union =
            connector_shield_patterns([("ledger-a", &a), ("plain", &plain), ("ledger-b", &b)])
                .expect("known names resolve");
        assert_eq!(
            union,
            vec![
                ShieldPattern::Iban,
                ShieldPattern::RoutingNumber,
                ShieldPattern::TaxIdEinSsn
            ]
        );

        let unknown = shield_manifest("crm-c", &["iban", "customer_email"]);
        let err = connector_shield_patterns([("ledger-a", &a), ("crm-c", &unknown)])
            .expect_err("an unknown name refuses");
        let message = err.to_string();
        assert!(
            matches!(&err, GatewayLaunchError::UnknownShieldPattern { connector, unknown }
                if connector == "crm-c" && unknown.name == "customer_email"),
            "{err:?}"
        );
        assert!(
            message.starts_with(
                "refusing to launch: connector 'crm-c' declares shield pattern \"customer_email\""
            ),
            "{message}"
        );
    }

    /// M7f: a REST server's task launch hands the launcher every connector
    /// that declares a session credential or a shield pattern, and nothing
    /// else.
    #[test]
    fn handed_off_connectors_are_the_credentialed_and_the_pattern_declaring_ones() {
        let shielded = shield_manifest("ledger-a", &["iban"]);
        let plain_connector = shield_manifest("ledger-plain", &[]);
        let mut credentialed = shield_manifest("ledger-key", &[]);
        credentialed.credentials = toml::from_str::<ExtensionManifest>(
            "name = \"k\"\nversion = \"1.0.0\"\ndescription = \"x\"\n\
             [[credentials]]\nname = \"ledger-key\"\nservice = \"ledger\"\nkind = \"api_key\"\n\
             inject_as = { env = \"LEDGER_KEY\" }\n",
        )
        .unwrap()
        .credentials;
        let not_a_connector: ExtensionManifest =
            toml::from_str("name = \"plain\"\nversion = \"1.0.0\"\ndescription = \"x\"\n").unwrap();
        assert!(is_handed_off_connector(&shielded));
        assert!(is_handed_off_connector(&credentialed));
        assert!(!is_handed_off_connector(&plain_connector));
        assert!(!is_handed_off_connector(&not_a_connector));
    }

    /// A fake installation: an `ah` file, and the built-in connector server
    /// beside it when `with_server`. Real files in a temporary directory.
    fn install_dir(with_server: bool) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let ah = dir.path().join(format!("ah{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&ah, b"").unwrap();
        if with_server {
            std::fs::write(dir.path().join(builtin_connector_server_file_name()), b"").unwrap();
        }
        (dir, ah)
    }

    /// Decision S: a built-in connector's bare `ah-mcp-connector` is the file
    /// beside `ah`, as an absolute path, so the spawn never searches `PATH`.
    #[test]
    fn a_builtin_connectors_server_resolves_beside_ah() {
        let (dir, ah) = install_dir(true);
        let resolved = resolve_connector_server(
            "stripe-finance",
            ConnectorOrigin::BuiltIn,
            "ah-mcp-connector",
            &ah,
        )
        .unwrap();
        assert_eq!(
            resolved,
            std::fs::canonicalize(dir.path())
                .unwrap()
                .join(builtin_connector_server_file_name())
        );
        assert!(resolved.is_absolute());
    }

    /// Decision S: without the server beside `ah` the launch is refused,
    /// naming the connector and where it looked; nothing falls back to `PATH`.
    #[test]
    fn a_builtin_connectors_server_missing_beside_ah_is_refused() {
        let (dir, ah) = install_dir(false);
        let err = resolve_connector_server(
            "stripe-finance",
            ConnectorOrigin::BuiltIn,
            "ah-mcp-connector",
            &ah,
        )
        .expect_err("no server beside ah");
        // The directory of `ah`'s canonical path (a temporary directory may
        // itself be reached through a link).
        let expected = std::fs::canonicalize(dir.path())
            .unwrap()
            .join(builtin_connector_server_file_name());
        match &err {
            GatewayLaunchError::BuiltinServerNotBesideAh {
                extension,
                looked_for,
            } => {
                assert_eq!(extension, "stripe-finance");
                assert!(looked_for.contains(&expected), "{looked_for:?}");
            }
            other => panic!("unexpected error {other:?}"),
        }
        let message = err.to_string();
        assert!(message.contains("stripe-finance"), "{message}");
        assert!(message.contains("never one found on PATH"), "{message}");
        assert!(
            message.contains(&expected.display().to_string()),
            "{message}"
        );

        // A relative `ah` names no directory of its own to look in.
        assert!(matches!(
            resolve_connector_server(
                "stripe-finance",
                ConnectorOrigin::BuiltIn,
                "ah-mcp-connector",
                Path::new("ah")
            ),
            Err(GatewayLaunchError::BuiltinServerNotBesideAh { .. })
        ));
    }

    /// An `ah` reached through a symbolic link (Homebrew's `bin/ah` into
    /// `libexec/`) finds the server beside the real binary.
    #[cfg(unix)]
    #[test]
    fn a_builtin_connectors_server_resolves_beside_the_target_of_a_linked_ah() {
        let (real, real_ah) = install_dir(true);
        let links = tempfile::tempdir().unwrap();
        let linked_ah = links.path().join("ah");
        std::os::unix::fs::symlink(&real_ah, &linked_ah).unwrap();
        let resolved = resolve_connector_server(
            "stripe-finance",
            ConnectorOrigin::BuiltIn,
            "ah-mcp-connector",
            &linked_ah,
        )
        .unwrap();
        assert_eq!(
            resolved,
            std::fs::canonicalize(real.path())
                .unwrap()
                .join(builtin_connector_server_file_name())
        );
    }

    /// The directory a link to `ah` lives in is not consulted: it is a `PATH`
    /// directory (Homebrew's shared `bin/`), so a server planted beside the
    /// link but not beside the real binary is refused, not started.
    #[cfg(unix)]
    #[test]
    fn a_server_beside_a_link_to_ah_but_not_beside_the_real_binary_is_refused() {
        let (real, real_ah) = install_dir(false);
        let links = tempfile::tempdir().unwrap();
        let linked_ah = links.path().join("ah");
        std::os::unix::fs::symlink(&real_ah, &linked_ah).unwrap();
        std::fs::write(links.path().join(builtin_connector_server_file_name()), b"").unwrap();
        let err = resolve_connector_server(
            "stripe-finance",
            ConnectorOrigin::BuiltIn,
            "ah-mcp-connector",
            &linked_ah,
        )
        .expect_err("only the real binary's directory counts");
        match err {
            GatewayLaunchError::BuiltinServerNotBesideAh { looked_for, .. } => assert_eq!(
                looked_for,
                [std::fs::canonicalize(real.path())
                    .unwrap()
                    .join(builtin_connector_server_file_name())]
            ),
            other => panic!("unexpected error {other:?}"),
        }
    }

    /// An installed (third-party) Extension's command, and a built-in's
    /// command that is not the bare server name, keep the ordinary resolution:
    /// the program is returned as declared, even with a server beside `ah`.
    #[test]
    fn other_commands_keep_the_ordinary_resolution() {
        let (_dir, ah) = install_dir(true);
        for (origin, program) in [
            (ConnectorOrigin::Installed, "ah-mcp-connector"),
            (ConnectorOrigin::Installed, "acme-connector"),
            (ConnectorOrigin::BuiltIn, "/opt/elsewhere/ah-mcp-connector"),
            (ConnectorOrigin::BuiltIn, "ah-mcp-connector-x"),
        ] {
            assert_eq!(
                resolve_connector_server("acme-ledger", origin, program, &ah).unwrap(),
                PathBuf::from(program),
                "{origin:?} {program}"
            );
        }
    }
}
