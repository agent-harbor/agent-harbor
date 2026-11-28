// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Devcontainer and VM guests in remote mode (RLP-AREQ5, gap G11;
//! `specs/Remote-LLM-Proxy-Launch.md` § Devcontainer and VM guests, decisions
//! Q63-Q66).
//!
//! An agent `ah` runs in a devcontainer or VM guest is served by a **guest
//! relay** on the host ([`start_guest_relay`]): a device relay
//! ([`llm_api_proxy::remote::relay::DeviceRelay::bind_for_guest`]) that this
//! `ah` process runs for the one guest session, on this host's loopback, for
//! as long as it waits for the session. The relay holds the device token; the
//! guest never does.
//!
//! - **Reach (Q63).** The guest dials the host's loopback over the channel its
//!   executor already gives it ([`GuestNetwork`]): a devcontainer on the
//!   host's network (`--network host`, the default) shares it, and a local
//!   QEMU guest's user-mode networking reaches it at the gateway `10.0.2.2`.
//!   Every other channel is refused.
//! - **Access (Q64).** The relay admits only connections presenting the
//!   session's [`GuestAccessKey`], which the guest receives in its proxy URL.
//!   A host-network container shares the loopback of every relay on the host,
//!   so the listener alone is not a capability; the key binds a connection to
//!   this session's scope. The key is useless anywhere else (the proxy and
//!   the server never see it) and dies with the listener.
//! - **What the guest receives (Q65).** Only [`GuestRelay::credential_files`]
//!   and [`GuestRelay::credential_env`], shipped as the session's scoped
//!   credential payload in place of the host's credentials: the proxy URL,
//!   the verified CA certificate (public) and the trust variables naming it,
//!   and placeholders in the agent's own formats. No device token, no real
//!   credential, no credential reference.
//! - **Teardown.** [`GuestRelay::shutdown`] (or dropping it) closes the
//!   listener and every tunnel when the session ends.
//!
//! The guest's executor daemon installs the files under the agent's home and
//! expands [`AGENT_HOME_REFERENCE`] in the variables to that home
//! ([`expand_agent_home_reference`]); it does not start its own capture proxy
//! for a session marked with [`GUEST_SESSION_ENV`].

use std::path::Path;

use ah_credentials::held_placeholder::PlaceholderDescriptor;
use ah_domain_types::AgentSoftware;
use ah_executor_control_proto::{AgentCredentialEnv, AgentCredentialFile};
use anyhow::Context as _;
use llm_api_proxy::remote::relay::{
    DeviceRelay, GuestAccessKey, RelayCredential, RelayHandle, RelayTarget,
};

use super::{RemoteLlmProxyLaunch, capture_params, joined_capture_session, prepare_relay};

/// The prefix of a credential variable's value that the guest's executor
/// daemon replaces by the agent's home directory, so a variable can name a
/// file of the credential payload, whose path the host does not know.
pub const AGENT_HOME_REFERENCE: &str = "${AH_AGENT_HOME}";

/// Marks a guest session served by a guest relay. The guest's executor
/// daemon then starts no capture proxy of its own, whose `HTTPS_PROXY` would
/// take the agent around the relay.
pub const GUEST_SESSION_ENV: &str = "AH_REMOTE_LLM_PROXY_GUEST";

/// Where, under the guest agent's home, the CA certificate and bundle go.
pub const GUEST_TRUST_DIR: &str = ".agent-harbor/remote-llm-proxy";

/// The guest's QEMU user-mode gateway, where the host's loopback is reached.
pub const QEMU_USER_NETWORK_HOST: &str = "10.0.2.2";

/// How a devcontainer or VM guest reaches this host's loopback (decision
/// Q63).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuestNetwork {
    /// A container on the host's network (`--network host`): the host's
    /// loopback is its own.
    HostNetwork,
    /// QEMU user-mode networking: the host's loopback is at the guest's
    /// gateway, [`QEMU_USER_NETWORK_HOST`].
    QemuUserNetworking,
    /// No channel from the guest to the host's loopback; why.
    Unreachable(String),
}

impl GuestNetwork {
    /// The network of a devcontainer guest whose container runs on
    /// `network` (`AH_DEVCONTAINER_NETWORK`, `host` when unset).
    pub fn devcontainer(network: Option<&str>) -> Self {
        match network.map(str::trim).filter(|network| !network.is_empty()) {
            None | Some("host") => Self::HostNetwork,
            Some(other) => Self::Unreachable(format!(
                "the devcontainer runs on the `{other}` network (AH_DEVCONTAINER_NETWORK), which \
                 does not share this host's loopback"
            )),
        }
    }

    /// The network of a VM guest of `vm_orchestrator`.
    pub fn vm(vm_orchestrator: &str) -> Self {
        if qemu_user_networking(vm_orchestrator) {
            Self::QemuUserNetworking
        } else {
            Self::Unreachable(format!(
                "a `{vm_orchestrator}` VM guest has no channel to this host's loopback (only a \
                 local QEMU guest's user-mode networking and a host-network devcontainer have one)"
            ))
        }
    }

    /// The host the guest dials for this host's loopback.
    fn guest_host(&self) -> Option<&'static str> {
        match self {
            Self::HostNetwork => Some("127.0.0.1"),
            Self::QemuUserNetworking => Some(QEMU_USER_NETWORK_HOST),
            Self::Unreachable(_) => None,
        }
    }

    /// Refuse a guest on a network the guest relay cannot be reached from.
    pub(super) fn require_reachable(&self, proxy_url: &str) -> anyhow::Result<()> {
        match self {
            Self::Unreachable(why) => anyhow::bail!(
                "remote LLM proxy mode ([llm-proxy] url {proxy_url}) serves a devcontainer or VM \
                 guest through a relay on this host, and {why}. The launch is refused rather than \
                 sent to the provider directly; use a host-network devcontainer or a local QEMU \
                 VM, run the agent on the host, or remove [llm-proxy] url."
            ),
            Self::HostNetwork | Self::QemuUserNetworking => Ok(()),
        }
    }
}

/// Refuse a guest whose container or VM a daemon on another host would start.
///
/// The guest relay listens on **this** host's loopback, and both channels of
/// [`GuestNetwork`] lead to the loopback of the host the guest runs on, which
/// is the host of the daemon that starts it. `launch_url` is the
/// `vm-sessions/launch` endpoint override (`AH_VM_SESSION_LAUNCH_URL`), when
/// set; the discovered daemon is this host's own. A daemon elsewhere would
/// boot a guest that cannot reach the relay (and whose `10.0.2.2` is that
/// host's loopback), so the launch is refused before anything is opened.
pub fn require_local_guest_executor(
    launch_url: Option<&str>,
    proxy_url: &str,
) -> anyhow::Result<()> {
    let Some(launch_url) = launch_url.map(str::trim).filter(|url| !url.is_empty()) else {
        return Ok(());
    };
    let local = url::Url::parse(launch_url).ok().is_some_and(|url| match url.host() {
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    });
    if local {
        return Ok(());
    }
    anyhow::bail!(
        "remote LLM proxy mode ([llm-proxy] url {proxy_url}) serves a devcontainer or VM guest \
         through a relay on this host's loopback, and the guest would be started by the daemon \
         at {launch_url} (AH_VM_SESSION_LAUNCH_URL), which is not on this host, so the guest \
         could not reach the relay. The launch is refused rather than sent to the provider \
         directly; launch through this host's daemon, run the agent on the host, or remove \
         [llm-proxy] url."
    )
}

/// Whether a `vm_orchestrator` VM guest uses QEMU user-mode networking
/// (`qemu`, and `auto` on Linux, which selects QEMU).
pub fn qemu_user_networking(vm_orchestrator: &str) -> bool {
    matches!(vm_orchestrator, "qemu") || (cfg!(target_os = "linux") && vm_orchestrator == "auto")
}

/// Refuse an agent remote mode cannot yet serve in a guest (decision Q65).
///
/// The guest's executor daemon builds the agent's arguments itself, so only
/// agents whose remote-mode launch needs nothing but environment variables
/// and a login file are served: Claude Code, Codex, grok, OpenCode and Amp.
/// The others need an adapter-built argument (Copilot's
/// `--disable-builtin-mcps`, Goose's and Qwen Code's provider and endpoint)
/// or a session-scoped configuration directory (cursor-agent, Gemini CLI,
/// agy).
pub(super) fn require_guest_agent(agent: AgentSoftware, proxy_url: &str) -> anyhow::Result<()> {
    if matches!(
        agent,
        AgentSoftware::Claude
            | AgentSoftware::Codex
            | AgentSoftware::Grok
            | AgentSoftware::Opencode
            | AgentSoftware::Amp
    ) {
        return Ok(());
    }
    anyhow::bail!(
        "remote LLM proxy mode ([llm-proxy] url {proxy_url}) does not yet serve `{}` in a \
         devcontainer or VM guest (the guest serves claude, codex, grok, opencode and amp). The \
         launch is refused rather than sent to the provider directly; run it on the host, or \
         list it in llm-proxy.direct-agents.",
        agent.cli_arg()
    )
}

/// Replace a leading [`AGENT_HOME_REFERENCE`] in `value` by `home`; any other
/// value is returned unchanged. Called by the guest's executor daemon on
/// each credential variable.
pub fn expand_agent_home_reference(value: &str, home: &Path) -> String {
    match value.strip_prefix(AGENT_HOME_REFERENCE) {
        Some(rest) => format!("{}{rest}", home.display()),
        None => value.to_string(),
    }
}

/// A guest relay serving one guest session, and the payload the guest gets.
pub struct GuestRelay {
    handle: RelayHandle,
    capture_session_id: String,
    /// Files for the guest agent's home: the CA certificate, the CA bundle
    /// and a placeholder login. Nothing in them is secret.
    pub credential_files: Vec<AgentCredentialFile>,
    /// Variables for the guest agent: the proxy URL with the guest key, the
    /// trust variables, placeholders and [`GUEST_SESSION_ENV`].
    pub credential_env: Vec<AgentCredentialEnv>,
}

impl std::fmt::Debug for GuestRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuestRelay")
            .field("listen", &self.handle.local_addr())
            .field("capture_session_id", &self.capture_session_id)
            .field("credential_files", &self.credential_files)
            .field("credential_env", &self.credential_env)
            .finish()
    }
}

impl GuestRelay {
    /// The host address the relay listens on.
    pub fn local_addr(&self) -> std::net::SocketAddr {
        self.handle.local_addr()
    }

    /// The capture session the relay presents.
    pub fn capture_session_id(&self) -> &str {
        &self.capture_session_id
    }

    /// End the session's service: close the listener and every tunnel.
    pub async fn shutdown(self) {
        self.handle.shutdown().await;
    }
}

/// Start the guest relay for one guest session of `agent` and build the
/// payload the guest receives (decisions Q63-Q65).
///
/// The capture session is the one the launch opened (or the recorded
/// launcher opened, [`super::RECORD_LLM_PROXY_ENV`]); the CA, the device
/// token and the placeholder descriptor are obtained here, on the host.
pub async fn start_guest_relay(
    launch: &RemoteLlmProxyLaunch,
    agent: AgentSoftware,
    network: &GuestNetwork,
    session_id: Option<&str>,
    account: Option<&str>,
) -> anyhow::Result<GuestRelay> {
    let proxy_url = launch.proxy.url.origin().to_string();
    network.require_reachable(&proxy_url)?;
    require_guest_agent(agent, &proxy_url)?;
    let guest_host = network.guest_host().context("the guest network has no host address")?;
    let session_id = session_id
        .map(str::to_string)
        .unwrap_or_else(|| format!("agent-start-{}", uuid::Uuid::new_v4()));
    let prepared = prepare_relay(
        launch,
        &capture_params(launch, agent, &session_id, account),
        launch.opened.clone().or_else(joined_capture_session),
    )
    .await?;
    let ca_pem = llm_api_proxy::remote::relay::load_verified_ca(
        &prepared.ca_path,
        &prepared.ca_sha256,
        launch.proxy.url.bare_host(),
    )
    .context("the verified proxy CA does not check out")?;

    // The placeholder login, before anything is bound: a login the guest
    // cannot be given refuses the launch.
    let login = match &prepared.placeholder {
        Some(descriptor) => guest_login(agent, descriptor)?,
        None => GuestLogin::default(),
    };

    let key = GuestAccessKey::generate().context("generate the guest access key")?;
    let credential = RelayCredential::new(
        prepared.capture_session_id.clone(),
        prepared.token.expose().to_string(),
    )
    .context("the device credential")?
    // LRC-AREQ5: a guest relay, too, opens a new capture session when the
    // proxy closes this one while the guest's agent runs.
    .with_capture_session_replay(prepared.capture_session_replay()?);
    let relay = DeviceRelay::bind_for_guest(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        RelayTarget {
            url: launch.proxy.url.clone(),
            ca_pem: ca_pem.clone(),
            credential,
            dial: None,
        },
        &super::session_scoped_hosts(prepared.placeholder.as_ref()),
        key.clone(),
    )
    .await
    .context("bind the guest relay")?;
    let handle = relay.spawn().context("start the guest relay")?;
    let port = handle.local_addr().port();

    let (credential_files, trust_env) = guest_trust_payload(agent, &ca_pem)?;
    let mut credential_env = Vec::new();
    let mut set = |name: &str, value: String| {
        credential_env.retain(|entry: &AgentCredentialEnv| entry.name != name);
        credential_env.push(AgentCredentialEnv {
            name: name.to_string(),
            value,
        });
    };
    // The placeholders of an ordinary remote-mode launch (Q12); a held login
    // runs with no credential variable at all, so none outranks its login
    // file, and neither does Claude Code's placeholder subscription token
    // (`ANTHROPIC_AUTH_TOKEN` would take precedence over it).
    for (name, value) in super::agent_environment_overrides(agent) {
        let Some(value) = value else { continue };
        if name == "AH_REQUEST_CAPTURE_ACTIVE"
            || ((login.file.is_some() || login.replaces_credential_env)
                && ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS.contains(&name))
        {
            continue;
        }
        set(name, value.to_string());
    }
    for (name, value) in &login.env {
        set(name, value.clone());
    }
    for (name, value) in trust_env {
        set(name, value);
    }
    for (name, value) in llm_api_proxy::remote::relay::guest_proxy_env(guest_host, port, &key) {
        set(name, value);
    }
    set(GUEST_SESSION_ENV, "1".to_string());
    let mut credential_files = credential_files;
    if let Some((relative_path, bytes)) = login.file {
        credential_files.push(AgentCredentialFile {
            relative_path,
            contents_utf8: String::from_utf8(bytes)
                .context("the placeholder login is not UTF-8")?,
        });
    }
    tracing::info!(
        target: "ah::agent::remote_llm_proxy",
        listen = %handle.local_addr(),
        guest_host,
        capture_session_id = %prepared.capture_session_id,
        "guest relay serving a devcontainer or VM guest session"
    );
    Ok(GuestRelay {
        handle,
        capture_session_id: prepared.capture_session_id,
        credential_files,
        credential_env,
    })
}

/// The placeholder login of a guest session: a login file, or variables.
#[derive(Default)]
struct GuestLogin {
    file: Option<(String, Vec<u8>)>,
    env: Vec<(&'static str, String)>,
    /// Whether `env` stands in for every credential variable (Claude Code's
    /// placeholder subscription token), as a login file does.
    replaces_credential_env: bool,
}

/// [`GuestLogin`] for `descriptor`: OpenCode's in its variable, Claude Code's
/// static subscription token in `CLAUDE_CODE_OAUTH_TOKEN`, Amp's in the
/// placeholder key every launch sets, the others in their login file
/// ([`super::held_placeholder::guest_login_file`]).
fn guest_login(
    agent: AgentSoftware,
    descriptor: &PlaceholderDescriptor,
) -> anyhow::Result<GuestLogin> {
    let now = chrono::Utc::now();
    match descriptor {
        PlaceholderDescriptor::Amp { .. } => {
            descriptor.validate_for(agent).context(
                "the remote LLM proxy described a login this agent cannot use; the launch is \
                 refused",
            )?;
            Ok(GuestLogin::default())
        }
        _ if agent == AgentSoftware::Opencode => Ok(GuestLogin {
            file: None,
            env: super::held_placeholder::opencode_placeholder_env(descriptor, now)?,
            replaces_credential_env: false,
        }),
        PlaceholderDescriptor::ClaudeOauthToken {} => {
            descriptor.validate_for(agent).context(
                "the remote LLM proxy described a login this agent cannot use; the launch is \
                 refused",
            )?;
            Ok(GuestLogin {
                file: None,
                env: super::held_placeholder::claude_oauth_token_env(descriptor)?,
                replaces_credential_env: true,
            })
        }
        _ => Ok(GuestLogin {
            file: Some(super::held_placeholder::guest_login_file(
                agent, descriptor, now,
            )?),
            env: Vec::new(),
            replaces_credential_env: false,
        }),
    }
}

/// Variables for the guest agent, by name.
type GuestVariables = Vec<(&'static str, String)>;

/// The trust files and variables a guest agent gets: the agent's trust
/// variables ([`llm_api_proxy::trust_env::TrustEnvFlags::for_agent`], plus
/// grok's own bundle variable) naming the verified CA certificate and, for
/// OpenSSL-style clients, a bundle of this host's roots and the CA (the
/// guest's non-provider traffic is tunnelled to the real hosts, so the bundle
/// keeps the public roots). Everything here is public.
fn guest_trust_payload(
    agent: AgentSoftware,
    ca_pem: &str,
) -> anyhow::Result<(Vec<AgentCredentialFile>, GuestVariables)> {
    let scratch = tempfile::tempdir().context("create a directory for the guest's trust files")?;
    let ca_path = scratch.path().join(llm_api_proxy::remote::relay::REMOTE_CA_FILE_NAME);
    std::fs::write(&ca_path, ca_pem).context("write the guest's CA certificate")?;
    let trust = llm_api_proxy::trust_env::TrustEnv::build(
        &ca_path,
        scratch.path(),
        llm_api_proxy::trust_env::TrustEnvFlags::for_agent(agent),
    )
    .context("build the guest's trust environment")?;
    let mut files = Vec::new();
    let mut env = Vec::new();
    let mut ship = |host_path: &Path| -> anyhow::Result<String> {
        let name = host_path
            .file_name()
            .and_then(|name| name.to_str())
            .context("a trust file has no name")?;
        let relative_path = format!("{GUEST_TRUST_DIR}/{name}");
        if !files
            .iter()
            .any(|file: &AgentCredentialFile| file.relative_path == relative_path)
        {
            files.push(AgentCredentialFile {
                relative_path: relative_path.clone(),
                contents_utf8: std::fs::read_to_string(host_path)
                    .with_context(|| format!("read {}", host_path.display()))?,
            });
        }
        Ok(format!("{AGENT_HOME_REFERENCE}/{relative_path}"))
    };
    let ca_value = ship(&ca_path)?;
    for (name, path) in trust.assignments() {
        env.push((*name, ship(path)?));
    }
    if agent == AgentSoftware::Grok {
        env.push((super::GROK_EXTRA_CA_BUNDLE_ENV, ca_value));
    }
    Ok((files, env))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn guest_networks_follow_the_executor_channel() {
        assert_eq!(GuestNetwork::devcontainer(None), GuestNetwork::HostNetwork);
        assert_eq!(
            GuestNetwork::devcontainer(Some("host")),
            GuestNetwork::HostNetwork
        );
        assert!(matches!(
            GuestNetwork::devcontainer(Some("bridge")),
            GuestNetwork::Unreachable(_)
        ));
        assert_eq!(GuestNetwork::vm("qemu"), GuestNetwork::QemuUserNetworking);
        assert!(matches!(
            GuestNetwork::vm("tart"),
            GuestNetwork::Unreachable(_)
        ));
        assert_eq!(
            GuestNetwork::vm("auto") == GuestNetwork::QemuUserNetworking,
            cfg!(target_os = "linux")
        );
        let refusal = GuestNetwork::vm("tart")
            .require_reachable("https://proxy.example:1")
            .expect_err("refused");
        assert!(refusal.to_string().contains("tart"), "{refusal}");
        assert!(GuestNetwork::HostNetwork.require_reachable("https://p:1").is_ok());
    }

    /// Decision Q99: a guest's Claude Code on a static subscription token
    /// gets the placeholder in `CLAUDE_CODE_OAUTH_TOKEN` and no login file,
    /// and the remote-mode credential placeholders are left out, as for a
    /// login file (`ANTHROPIC_AUTH_TOKEN` would outrank the token).
    #[test]
    #[serial_test::parallel(env)]
    fn a_guest_claude_on_a_setup_token_gets_the_placeholder_token_alone() {
        let login = guest_login(
            AgentSoftware::Claude,
            &PlaceholderDescriptor::ClaudeOauthToken {},
        )
        .expect("guest login");
        assert!(login.file.is_none());
        assert!(login.replaces_credential_env);
        assert_eq!(
            login.env,
            vec![("CLAUDE_CODE_OAUTH_TOKEN", "ah-proxy-managed".to_string())]
        );
        assert!(
            guest_login(
                AgentSoftware::Codex,
                &PlaceholderDescriptor::ClaudeOauthToken {}
            )
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_guest_must_be_started_by_a_daemon_on_this_host() {
        for local in [
            None,
            Some(""),
            Some("http://127.0.0.1:8080"),
            Some("http://localhost:1/"),
            Some("http://[::1]:2"),
        ] {
            assert!(
                require_local_guest_executor(local, "https://p:1").is_ok(),
                "{local:?}"
            );
        }
        for remote in [
            "http://192.0.2.10:8080",
            "https://daemon.example:443",
            "not a url",
        ] {
            let refusal =
                require_local_guest_executor(Some(remote), "https://p:1").expect_err("refused");
            assert!(refusal.to_string().contains(remote), "{refusal}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_env_and_login_file_agents_are_served_in_guests() {
        for agent in [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Grok,
            AgentSoftware::Opencode,
            AgentSoftware::Amp,
        ] {
            assert!(require_guest_agent(agent, "https://p:1").is_ok(), "{agent}");
        }
        for agent in [
            AgentSoftware::Copilot,
            AgentSoftware::Goose,
            AgentSoftware::Qwen,
            AgentSoftware::CursorCli,
            AgentSoftware::Gemini,
            AgentSoftware::AntiGravity,
        ] {
            let error = require_guest_agent(agent, "https://p:1").expect_err("refused");
            assert!(error.to_string().contains(agent.cli_arg()), "{error}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_agent_home_reference_expands_only_as_a_prefix() {
        let home = Path::new("/home/agent");
        assert_eq!(
            expand_agent_home_reference("${AH_AGENT_HOME}/.agent-harbor/ca.pem", home),
            "/home/agent/.agent-harbor/ca.pem"
        );
        assert_eq!(
            expand_agent_home_reference("x${AH_AGENT_HOME}/y", home),
            "x${AH_AGENT_HOME}/y"
        );
        assert_eq!(expand_agent_home_reference("plain", home), "plain");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_trust_payload_names_its_own_files_and_holds_no_key_material() {
        let ca = llm_api_proxy::mitm::generate_ca("guest-trust-test-ca").expect("CA");
        for agent in [
            AgentSoftware::Claude,
            AgentSoftware::Codex,
            AgentSoftware::Grok,
        ] {
            let (files, env) = guest_trust_payload(agent, &ca.cert_pem).expect("payload");
            for (name, value) in &env {
                let relative = value
                    .strip_prefix(&format!("{AGENT_HOME_REFERENCE}/"))
                    .unwrap_or_else(|| panic!("{name}={value} names a payload file"));
                assert!(
                    files.iter().any(|file| file.relative_path == relative),
                    "{name}={value} is shipped"
                );
            }
            for file in &files {
                assert!(file.relative_path.starts_with(GUEST_TRUST_DIR));
                assert!(file.contents_utf8.contains(ca.cert_pem.trim()));
                assert!(!file.contents_utf8.contains("PRIVATE KEY"));
            }
            let names: Vec<&str> = env.iter().map(|(name, _)| *name).collect();
            match agent {
                AgentSoftware::Claude => assert_eq!(names, ["NODE_EXTRA_CA_CERTS"]),
                AgentSoftware::Codex => {
                    assert!(names.contains(&"CODEX_CA_CERTIFICATE"));
                    assert!(names.contains(&"SSL_CERT_FILE"));
                }
                _ => assert!(names.contains(&super::super::GROK_EXTRA_CA_BUNDLE_ENV)),
            }
        }
    }
}
