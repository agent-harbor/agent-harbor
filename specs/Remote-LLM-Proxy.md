# Remote LLM Proxy

> **Status:** ✓ Implemented — milestones M0-M5 of
> [2026-10-16-Remote-LLM-Proxy.milestones.org](../milestones/2026-10-16-Remote-LLM-Proxy.milestones.org).
> The open points below were resolved conservatively there (decisions Q1-Q16),
> pending confirmation by the spec owner. ✓ Single-holder ownership of
> rotating subscription logins (Codex ChatGPT, `grok login`) is implemented,
> see [Planned Changes](#planned-changes) (decisions Q17-Q27): the proxy side
> (holder record, refresh, journal, per-request injection, failure codes),
> taking custody through the existing commands, the retirement of copies,
> sync and `held_accounts`, the device placeholder and the auth-host
> interception, verified against the real Codex and grok CLIs. ✓ Three
> fleet-deployment gaps are closed (decisions Q28-Q30): launches use the
> token `ah servers proxy register` stores, proxy tokens are not issued
> over plain HTTP across a network, and a proxy may have several public
> names. ✓ Two more are closed (decisions Q31-Q32): remote mode is scoped
> per agent (`llm-proxy.direct-agents`, `llm-proxy.unserved-agents`), and
> the proxy serves agy's Google OAuth login, refreshing its access token
> itself, while the device's agy runs with a placeholder. ✗ Coverage is
> incomplete: [§ Coverage](#coverage) lists, per agent and launch path, what
> the proxy serves, and the gaps against the requirement that credential
> management and account rollover work for every agent the fleet uses.

## Overview

Agent Harbor's LLM API proxy (`llm-api-proxy`) sits between a third-party agent
and its LLM provider. It captures requests, injects credentials, shields
secrets, and switches accounts. Today `ah` starts the proxy on the same machine
as the agent, per session, with a fresh certificate authority (CA) for TLS
interception. It makes the agent trust that CA per process: `NODE_EXTRA_CA_CERTS`,
`SSL_CERT_FILE`/`CURL_CA_BUNDLE` pointing to an augmented bundle, and
`CODEX_CA_CERTIFICATE`
([LLM-Request-Capture.md § Process-Scoped Trust Injection](LLM-Request-Capture.md#process-scoped-trust-injection)).

A **remote proxy** runs as a long-lived service on another machine, typically
the user's shared Agent Harbor server. Agents on every device route through
it. The benefit is that real provider credentials can stay on that one host:
devices hold only a proxy credential, and the proxy injects the provider
credential upstream. This is the token-injecting proxy control of
[Credential-Threat-Model.md](Credential-Threat-Model.md) (T4, T5), applied
across a fleet. It also gives one place for capture, account switching and
wait-out across all of a user's devices.

## Goals

- `ah <agent>` on any device routes the agent through a configured remote proxy
  with the same per-process trust injection as the local proxy.
- A device obtains the remote proxy's CA certificate automatically and safely:
  the proxy serves it, and the device verifies it against a fingerprint
  delivered over an authenticated channel.
- Only authenticated devices can use the proxy.
- Real provider credentials need not be present on devices.

## Non-goals

- Distributing a CA **private key**. The CA private key is generated on the proxy host
  and never leaves it. This keeps the rule of
  [Managed-Agent-Sandbox-Executor.md](Managed-Agent-Sandbox-Executor.md) that
  the server never issues, holds for others, or distributes a MITM CA private
  key. That rule exists because a key shared across many trust stores lets
  anyone holding it intercept everyone who trusts it.
- Serving untrusted tenants. A remote proxy serves one user's (or one team's)
  devices. Hosted multi-tenant proxying is out of scope.

## Coverage

> **Status:** audit of the code as of decisions Q1-Q32 (2026-10-23).
> Requirement (operator): credential management and account rollover work
> for **every** provider and agent the fleet uses. Every case the remote
> proxy cannot serve is a **gap**, listed in [§ Gaps](#gaps). No row is
> complete: account selection and rollover through the proxy are missing
> for every agent (G1).

Every cell below is read from the code and tests named in its evidence
column ([§ Evidence](#evidence)). "Untested on macOS" means no refusal in the
code and no test that runs there: every remote-mode launch test is
`#![cfg(target_os = "linux")]` (E6, E7).

### Columns

- **Provider hosts:** the hosts the proxy intercepts for the agent and
  presents a credential to (E1). A `HermeticTestOnly` host is not routed in
  production, so the device relay tunnels it directly.
- **Credential kinds:** ✓ served, ✗ refused (with the refusal code), for API
  key, subscription OAuth, rotating OAuth and Google login.
- **Routed:** whether a launch in remote mode reaches the provider through
  the proxy with a proxy-host credential. "Partial" means some kinds only.
- **Single-holder login:** whether the agent's own subscription login can be
  kept on the proxy host alone (§ Single-holder ownership, § Google OAuth
  logins), so devices hold only a placeholder.
- **Linux / macOS:** the device's platform.
- **Selection and rollover:** whether multi-account selection and account
  rollover apply through the proxy.

### Agents

| Agent                                                         | Provider hosts                                                                                                                                                                 | Credential kinds                                                                                                                                                             | Routed            | Single-holder login                                                                   | Linux                                               | macOS                                                                              | Selection and rollover | Evidence               |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- | ------------------------------------------------------------------------------------- | --------------------------------------------------- | ---------------------------------------------------------------------------------- | ---------------------- | ---------------------- |
| `claude`                                                      | `api.anthropic.com`                                                                                                                                                            | API key ✓; minted setup token (subscription, non-rotating) ✓; interactive subscription OAuth (rotating) ✗ `remote_proxy_rotating_credential_unsupported`                     | Partial           | No: holding is not defined for Claude Code's OAuth login                              | Yes, with a probe agent standing in for Claude Code | Untested on macOS; not refused; Node trust (`NODE_EXTRA_CA_CERTS`)                 | No (G1)                | E1 E3 E4 E5 E6 E13 E17 |
| `codex`                                                       | `api.openai.com`, `chatgpt.com`; token host `auth.openai.com`                                                                                                                  | API key ✓; ChatGPT login (rotating) ✓ when the proxy host holds it, ✗ `remote_proxy_rotating_credential_unsupported` otherwise                                               | Yes               | Yes                                                                                   | Yes, real Codex CLI                                 | Untested on macOS; not refused; `CODEX_CA_CERTIFICATE` and the augmented bundle    | No (G1)                | E3 E7 E8 E13 E17       |
| `agy`                                                         | `cloudcode-pa`, `daily-cloudcode-pa`, `businessaicode` (`.googleapis.com`); session-scoped `oauth2.googleapis.com`, `www.googleapis.com`; `antigravity-unleash.goog` tunnelled | Google login (`consumer`) ✓, refreshed by the proxy; `gcp` login ✗ `remote_proxy_unsupported_credential`; agy has no API-key mode                                            | Yes on Linux      | Not needed: the refresh token does not rotate, so the login is served without custody | Yes, real agy 1.4.5                                 | **Refused** (Q11): Go ignores `SSL_CERT_FILE` on macOS                             | No (G1)                | E7 E9 E10 E17          |
| `grok`                                                        | `api.x.ai`, `cli-chat-proxy.grok.com`; token host `auth.x.ai`                                                                                                                  | xAI API key ✓; `grok login` OIDC (rotating) ✓ when held, ✗ otherwise                                                                                                         | Yes               | Yes                                                                                   | Yes, real grok CLI                                  | Untested on macOS; not refused; Rust/native, `SSL_CERT_FILE`/`CURL_CA_BUNDLE` only | No (G1)                | E3 E7 E8 E13 E17       |
| `opencode`                                                    | `opencode.ai`, `api.openai.com`, `api.anthropic.com` intercepted                                                                                                               | None: the registry refuses OpenCode accounts and `ah credentials` has no OpenCode kind, so `remote_proxy_no_account`; `opencode.ai` answers `remote_proxy_no_injection_rule` | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                 | No accounts            | E1 E2 E11 E18          |
| `amp`                                                         | `ampcode.com` is `HermeticTestOnly`: not intercepted                                                                                                                           | None: no registry or import path (`AMP_API_KEY` is only scrubbed and replaced by the placeholder); `remote_proxy_no_account`                                                 | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                 | No accounts            | E1 E2 E18              |
| `cursor-cli`                                                  | `api2.cursor.sh`                                                                                                                                                               | Cursor login (access token with `refreshToken`) ✗ `remote_proxy_rotating_credential_unsupported`; an account storing only an API key is mapped, untested                     | Partial, untested | No: holding is not defined for Cursor's login                                         | Untested                                            | Untested                                                                           | No (G1)                | E1 E3 E12 E13          |
| `gemini`                                                      | `generativelanguage.googleapis.com`; `cloudcode-pa.googleapis.com` is intercepted with no Gemini rule                                                                          | API key ✓; Google login ✗ `remote_proxy_rotating_credential_unsupported` (the guard sees its refresh token; no placeholder shape)                                            | Partial           | No: Gemini CLI's Google login is not served                                           | API key at the proxy only; no launch test           | Untested                                                                           | No (G1)                | E1 E3 E8 E9 E11        |
| `goose`                                                       | `api.openai.com`                                                                                                                                                               | None: no registry or import path; `remote_proxy_no_account`                                                                                                                  | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                 | No accounts            | E1 E2 E18              |
| `qwen`                                                        | `api.openai.com`; its DashScope hosts are `HermeticTestOnly`: not intercepted                                                                                                  | None: no registry or import path; `remote_proxy_no_account`                                                                                                                  | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                 | No accounts            | E1 E2 E18              |
| `copilot`                                                     | `api.githubcopilot.com` is `HermeticTestOnly`: not intercepted (Copilot's `api.openai.com` entry is test-only too)                                                             | None: the registry holds no Copilot accounts (vault objects only); `remote_proxy_no_account`                                                                                 | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                 | No accounts            | E1 E2 E18              |
| `cursor` (GUI)                                                | `api2.cursor.sh`                                                                                                                                                               | None in practice: `ah credentials add`/`import cursor` store `cursor-cli` accounts, and the proxy matches an account's agent exactly; `remote_proxy_no_account`              | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                 | No accounts            | E1 E2 E3 E12           |
| `antigravity` (GUI)                                           | as `agy`                                                                                                                                                                       | None: not a registry agent; `remote_proxy_no_account`                                                                                                                        | No                | No                                                                                    | No                                                  | No                                                                                 | No accounts            | E1 E2                  |
| `cloud-codex`, `cloud-copilot`, `cloud-cursor`, `cloud-jules` | none (browser automation)                                                                                                                                                      | Browser sessions; never reach the proxy                                                                                                                                      | **Refused**       | No                                                                                    | Refused                                             | Refused                                                                            | No                     | E10                    |

### Launch paths

| Launch path                                        | Behaviour in remote mode                                                                             | Evidence |
| -------------------------------------------------- | ---------------------------------------------------------------------------------------------------- | -------- |
| ACP client (`--agent acp`)                         | **Refused**: it bridges to another agent whose provider traffic the relay cannot attribute           | E10      |
| Devcontainer executor                              | **Refused**: the guest starts the agent outside the device relay; no test                            | E14      |
| VM executors                                       | **Refused**, as the devcontainer executor; no test                                                   | E14      |
| Sessions under a repository LLM policy             | **Refused** when the policy (or the session's persisted allow-lists) restricts providers or accounts | E15      |
| Native Windows devices                             | **Refused** for every agent: the device token reaches the relay on a Unix FIFO; no test              | E16      |
| Linux namespace sandbox (the default `ah <agent>`) | Served: the relay runs inside the sandbox, its egress allowlist admits the proxy                     | E6       |
| Recorded launches                                  | Served: the recorder and the launch it records share one capture session (Q15)                       | E6       |

### `direct-agents` and `unserved-agents` are a stopgap

`llm-proxy.direct-agents` and `llm-proxy.unserved-agents = "direct"`
(decision Q31) close **no** gap in this table. They make a device usable
while a gap is open, by launching the agent **directly, with the device's
own login** and the local capture proxy. Such a launch has none of what the
remote proxy is for: the provider credential is on the device, it is not
shared across the fleet, and no proxy-side selection, rollover or custody
applies. An agent served only through either key counts as **not covered**.
Each key stays until the gaps of the agents it is used for are closed.

### Gaps

Ordered by fleet use. The evidence for the order: the spec and its decisions
are built around Codex and grok (single-holder ownership, Q17-Q27), agy
(Q32) and Claude (the end-to-end launch tests); `claude`, `codex`, `goose`,
`grok`, `opencode` and `agy` are the per-agent `ah` launchers
(`LAUNCHING_COMMANDS` in `crates/ah-cli/src/common_agent_flags.rs`, described
in `specs/Auto-Daemonization.md`); the remote proxy
milestones mention OpenCode more than any other agent (its gateway's
injection rule); the operator names `amp` and `cursor-cli` next. The other agents follow.

- **G1. Account selection and rollover through the proxy (every agent).**
  Missing: the proxy picks the account named by `--account`, else the
  proxy host's `[credentials] default-accounts` entry, and keeps it for the
  capture session. The device skips account selection in remote mode, and
  the proxy has no ranking, rollover or wait-out on a limit (E17).
  _Fix direction:_ run account selection on the proxy host when the capture
  session opens (`ah_credentials::selection::select_assignments` over the
  proxy host's accounts, with their limits), and the local proxy's runtime
  switching and wait-out (RAR5) per capture session in `serve-remote`,
  reporting switches against the capture session id.
- **G2. `claude`: interactive subscription OAuth.** Missing: Claude Code's
  own login rotates on refresh and holding is not defined for it, so it is
  refused (E4); only API keys and minted setup tokens are served (E5).
  _Fix direction:_ a held-login shape for `claudeAiOauth` in
  `ah_credentials::held::HeldLoginShape` (refresh grant, journal, the
  token host added to `REMOTE_PROXY_AUTH_HOSTS`), and a placeholder shape
  where Claude Code reads its login; until then, mint a setup token per
  account on the proxy host. No test runs the real Claude Code through the
  proxy (E6).
- **G3. `codex`, `grok`, `claude`: macOS.** Missing: not refused, never run
  on macOS (E6, E7). Grok's trust path on macOS is `SSL_CERT_FILE` only,
  which a Rust/native client need not honour (E13). _Fix direction:_ run
  the real-binary tests of `held_login_remote_launch_e2e.rs` and the
  launch tests of `remote_llm_proxy_e2e.rs` on macOS, and refuse an agent
  there (as Q11 does for agy) if it does not trust the CA per process.
- **G4. `agy`: macOS** (Q11). Missing: refused, because Go on macOS
  verifies with the system verifier and a launch never modifies the
  keychain (E10). _Fix direction:_ a per-process way into agy's trust or
  endpoints (an agy endpoint override pointing at a base-URL listener of
  the relay, if agy has one); otherwise the refusal stays and the agent
  belongs in `direct-agents` on macOS.
- **G5. `opencode`: no stored accounts.** Missing: the registry refuses
  OpenCode accounts and `ah credentials add`/`import` have no OpenCode kind
  (E2, E11). _Fix direction:_ make OpenCode a registry agent
  (`AgentSoftware::supports_credentials`, an import from OpenCode's own
  auth file). The proxy side exists: `CredentialAudience::OpenCodeGateway`
  presents OpenCode's own key to `opencode.ai` and provider keys to their
  providers, and `has_injection_rule` follows the registry. OpenCode's
  subscription logins, if they rotate, then need a held-login shape (G2).
- **G6. `amp`: no route and no accounts.** Missing: `ampcode.com` is not
  intercepted and Amp is not a registry agent (E1, E2). _Fix direction:_
  route `ampcode.com` in production (`provider_model`), a registry kind
  and import for Amp's API key, and an injection rule for it.
- **G7. `cursor-cli` (and the Cursor GUI): login refused, API key
  untested, GUI has no accounts.** Missing: Cursor's login carries a
  refresh token and is refused; nothing tests an API-key account or the
  CLI's proxy and CA behaviour, which is undocumented (E12, E13). A
  `cursor` (GUI) launch finds no account: `ah credentials` stores Cursor
  logins as `cursor-cli` accounts and the proxy matches the agent exactly
  (E2, E3). _Fix direction:_ establish whether Cursor's refresh token
  rotates (`RefreshTokenSemantics::of` treats it as rotating); a held-login
  shape if it does, serving without custody (as for agy) if it does not;
  resolve a `cursor` launch to the `cursor-cli` accounts; a real-binary
  test.
- **G8. `gemini`: Google login.** Missing: Gemini CLI's Google login is
  refused and `cloudcode-pa.googleapis.com` has no Gemini rule (E9, E11).
  _Fix direction:_ extend `ah_credentials::google_login::GoogleLogin::of`
  and the placeholder shapes to Gemini CLI's `oauth_creds.json` (its refresh
  token does not rotate, like agy's), and a launch test.
- **G9. `goose`, `qwen`, `copilot`, the Antigravity GUI: no accounts, and
  for Qwen and Copilot no route.** Missing: none is a registry agent (E2);
  Qwen's DashScope hosts and Copilot's hosts are not intercepted (E1).
  _Fix direction:_ as G5 and G6: a registry kind and import per agent,
  production routes for the hosts the agent really uses, injection rules.
- **G10. ACP client.** Missing: refused (E10). _Fix direction:_ resolve the
  bridged agent (`--acp-agent-cmd`) to an `AgentSoftware` and wrap that
  agent's process in the relay as `ah <agent>` does.
- **G11. Devcontainer and VM executors.** Missing: refused, untested
  (E14). _Fix direction:_ the proxy on the host serves the guest; the
  relay does not move into it. The device relay stays on the host with a
  per-session listener, and the executor exposes that listener to the
  guest over the channel it already sets up for the guest's enrollment
  daemon, or one it adds. It sets the guest agent's `HTTPS_PROXY` (or base
  URL) and CA bundle to point at it, through the credential files and
  environment the launch already ships to the guest (E14). The device
  token and every real credential stay on the host; the guest receives
  only placeholders in place of the credentials that launch ships today. The
  guest agent's traffic is attributed to the capture session by the
  per-session listener it reaches, not by a host process. The channels
  that exist today (E14):
  - **Devcontainer:** `--network host` by default, so the guest dials
    the host's loopback listener directly. With
    `AH_DEVCONTAINER_NETWORK=bridge`, the operator's own port forwarding
    must cover the listener.
  - **Local QEMU VM:** user-mode networking reaches the host's loopback
    as `10.0.2.2`. The launch already rewrites the guest's callback URLs
    to it.
  - **Other local VMs (Tart and others):** the guest dials the host on
    the bridge address it is given (`AH_VM_SESSION_LAUNCH_URL`); the
    listener must be bound where the guest can reach
    it.
  - **Remote and cloud VMs:** these work only through a forwarded
    channel. The guest reaches only the fleet gateway, and the fleet
    QUIC `OpenTunnel` stream runs from the access point **into** the
    executor, not from the guest to the host. Until a guest-to-host
    stream exists, remote mode stays refused there.

  Required tests: a devcontainer launch and a VM launch through the
  proxy, each asserting that no device token or real credential is
  present in the guest. Add the refusal test now.

- **G12. Sessions under a repository LLM policy.** Missing: refused (E15).
  _Fix direction:_ send the policy's provider and account allow-lists in
  the capture-session request and have the proxy host check its account
  against them (it knows the account's provider and name), refusing there.
- **G13. Native Windows devices.** Missing: refused, untested (E16).
  _Fix direction:_ a Windows hand-off of the device token to the relay (an
  inherited handle or a named pipe with an owner-only ACL).
- **G14. `cloud-*` agents.** Refused: browser automation has no provider
  traffic on the device (E10). Not a proxy gap: their sessions belong to
  browser-profile management.

### Evidence

- **E1** Provider hosts: `AgentSoftware::provider_model`
  (`crates/ah-domain-types/src/agent.rs`; `HermeticTestOnly` hosts are not
  routed), `remote_proxy_provider_hosts`, `remote_proxy_intercept_hosts`,
  `REMOTE_PROXY_SESSION_SCOPED_HOSTS`; test
  `provider_model_hosted_subscription_host_sets`.
- **E2** Registry agents: `AgentSoftware::supports_credentials` and
  `credential_capable_variants` (`codex`, `claude`, `cursor-cli`, `cursor`,
  `gemini`, `grok`, `agy`), enforced by
  `ah_credentials::validation::validate_agent_type`; `ah credentials`
  `AgentKind` (`crates/ah-cli/src/credentials/commands.rs`;
  `agent_kind_to_software` maps `cursor` to `cursor-cli`, and `antigravity`
  to the GUI, which `validate_agent_type` refuses); Copilot is in
  `VAULT_OBJECT_ONLY_AGENTS`.
- **E3** Account resolution and refusals:
  `llm_api_proxy::remote::injection::RegistryCredentialSource::resolve_selection`
  (`--account`, else `default_account_for_agent`; `remote_proxy_no_account`;
  `CredentialKind::rotates_on_use` refuses every login with a refresh token
  unless this host holds it and `HeldLoginShape::of` defines it, Codex and
  grok only).
- **E4** Tests `remote_injection_refuses_rotating_token_account` (a Claude
  `claudeAiOauth` login) and `rotating_logins_not_held_here_are_still_refused`.
- **E5** `ah_credentials::provider_headers::claude_credential_info` (setup
  token as a subscription token); tests
  `rotates_on_use_finds_nested_refresh_tokens_and_declared_kinds` and
  `apply_adds_the_oauth_beta_for_claude_subscription_tokens`.
- **E6** `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
  (`#![cfg(target_os = "linux")]`; `remote-proxy-probe-agent` stands in for
  Claude Code through `AH_CLAUDE_BINARY`):
  `e2e_remote_proxy_injects_server_credential_and_rejects_unauthenticated`,
  `e2e_remote_proxy_works_under_default_linux_sandbox`,
  `e2e_remote_proxy_recorded_launch_records_and_joins_capture_session`.
- **E7** `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
  (`#![cfg(target_os = "linux")]`):
  `e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`,
  `e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`,
  `e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`;
  `two_devices_share_held_logins_over_many_refresh_cycles_without_reuse`.
- **E8** Tests `remote_injection_replaces_placeholder_and_never_forwards_agent_credential`
  (Codex and Gemini API keys) and `injection_hosts_keep_each_provider_on_its_own_hosts`.
- **E9** `ah_credentials::google_login::GoogleLogin::of` (agy `consumer`
  logins only; `gcp` is `remote_proxy_unsupported_credential`); test
  `agy_google_login_is_served_and_refreshed_on_the_proxy_host`.
- **E10** `ah-cli` `agent::remote_llm_proxy::unsupported_agent_reason` (agy
  on macOS, the ACP client, `cloud-*`); tests
  `remote_mode_follows_q5_and_refuses_unsupported_agents` and
  `direct_agents_launch_directly_before_any_remote_refusal`.
- **E11** Test `remote_injection_refuses_hosts_without_injection_rule`
  (OpenCode's capture session is `remote_proxy_no_account`; `opencode.ai`
  is `remote_proxy_no_injection_rule`; a Gemini key is not presented to
  `cloudcode-pa.googleapis.com`); `has_injection_rule`.
- **E12** `ah_credentials::provider_headers::cursor_credential_info`;
  `ah_agents::cursor` stores the login with its `refreshToken`;
  `injection_hosts` maps Cursor to `api2.cursor.sh`. No remote-proxy test
  names Cursor.
- **E13** `llm_api_proxy::trust_env::TrustEnvFlags::for_agent`; the relay
  points the agent at itself with `HTTPS_PROXY` (`llm_api_proxy::remote::relay`);
  [Monitoring-Transport-Trust-and-Proxy-Research.md](3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md)
  § 3 (Go on macOS, Rust/native trust) and § 4 (Cursor CLI: "Low").
- **E14** `agent::remote_llm_proxy::resolve_for_launch` (`runs_in_guest`,
  set by `ah agent start` for `ExecutionTarget::Devcontainer` and
  `ExecutionTarget::Vm`, and by the recorded launcher). No test runs it
  with `runs_in_guest` set. Guest channels:
  `agent::devcontainer_session_launcher` (`docker run --network host`,
  `AH_DEVCONTAINER_NETWORK`); `rewrite_localhost_url_host(url, "10.0.2.2")`
  for QEMU user networking (`crates/ah-cli/src/agent/start.rs`);
  `ah_connectivity::control_messages::OpenTunnel` (access point to
  executor only). Credentials reach the guest as the files and environment
  of `prepare_remote_launch_with`, sent by `run_vm_task` as the session's
  scoped credential payload.
- **E15** `agent::remote_llm_proxy::refuse_policy_restricted`, called by
  `ah agent start` with the repository LLM policy and the persisted
  allow-lists; test `a_restricting_repository_policy_refuses_remote_mode`.
- **E16** `agent::remote_llm_proxy::wrap_in_relay` (`#[cfg(not(unix))]`
  refusal). No test.
- **E17** `ah agent start` in remote mode uses
  `ResolvedCredentials::EnvironmentFallback` and skips the continuation
  re-binding (`crates/ah-cli/src/agent/start.rs`); the account comes from
  `resolve_selection` (E3); `serve-remote` has no account cache, switching
  or wait-out (`llm_api_proxy::remote::server`).
- **E18** Decision Q31: `settle_unserved_agent`, `falls_back_when_unserved`;
  tests `e2e_remote_proxy_scopes_agents_and_falls_back_only_for_unserved_agents`
  and `only_an_unserved_agent_falls_back`.

## Design

### The proxy service

`llm-api-proxy serve-remote` runs the MITM proxy as a service:

- **Listener:** HTTPS-proxy style (`CONNECT` plus TLS interception for the
  routed provider hosts), and base-URL style for agents configured with a base
  URL (`ANTHROPIC_BASE_URL`). TLS on the listener itself, so device-to-proxy
  traffic is encrypted even on an untrusted network.
- **CA:** generated on first start, stored with mode `0600` on the proxy host,
  and rotated on request. The CA is **name-constrained** (RFC 5280 §4.2.1.10)
  to the hosts the proxy intercepts (`api.anthropic.com`,
  `chatgpt.com`, `api.openai.com`, `generativelanguage.googleapis.com`,
  `api.x.ai`, …, the token endpoint hosts of the logins the proxy
  refreshes, `auth.openai.com`, `auth.x.ai` and `oauth2.googleapis.com`,
  and agy's identity host `www.googleapis.com`). A leaked key then cannot impersonate other sites to the
  devices that trust it. The route table and the constraint list are generated
  from one source, so they cannot drift.
- **Upstream credentials:** resolved from the server's credential store per
  request, according to the device's account selection and the routing policy
  ([Credentials-Management.md](Credentials-Management.md)). Placeholder
  credentials sent by the agent are replaced, never forwarded.

### Device authentication

The proxy injects real credentials, so an unauthenticated proxy would be an
open relay for the user's accounts. Every request must carry a **device proxy
token**:

- Issued by the Agent Harbor server to an enrolled device (`ah servers` /
  `ah login`). Scoped to the proxy, revocable per device.
- Sent as `Proxy-Authorization` for `CONNECT`, or as a header in base-URL mode.
- The proxy rejects missing, expired or revoked tokens before any upstream
  connection.

**One token per device (decision Q28).** A device holds one device proxy
token per vouching server, in its **device token store**
(`$XDG_STATE_HOME/agent-harbor/llm-proxy/<server>/device-token.json`, mode
`0600`, see [Configuration.md § `[llm-proxy]`](Configuration.md#llm-proxy-section)).
`ah servers proxy register` issues the device's token into that store, and
every launch in remote mode reads it from there:

- A launch that finds a token for this server and device uses it and issues
  nothing.
- A launch that finds no token registers the device itself, with the same
  request and into the same store, so a device that never ran `register`
  still ends up with exactly one token. A token the store records as expired
  (or within five minutes of expiry) is renewed the same way.
- A token the proxy refuses (revoked with `ah servers proxy tokens revoke`, or
  expired early on the server) fails the launch with a diagnostic that names
  the token id and `ah servers proxy register`. It is **not** replaced
  automatically: an automatic replacement would make revoking a token
  meaningless, because the next launch would mint a new one over the same
  user session. The refused token stays in the store, so every later launch
  fails the same way until the operator registers again (or, for a revoked
  device, until the device is allowed again and registered).
- `register` replaces the stored token and revokes the token it replaces, so
  re-registering never leaves a second active token behind.

**Device tokens never cross a network in plain HTTP (decision Q29).** The
token issue response carries the token value. `ah` refuses to request a
device token (`register`, a launch's own registration) or a proxy service
token (`service-token mint`) from a server URL that is plain `http://` to a
host other than a loopback host (`localhost`, `127.0.0.0/8`, `::1`). The
server refuses to issue either kind to a request that reached it in plain
HTTP from a non-loopback peer address (`403` `llm_proxy_plain_http_refused`;
the server itself never terminates TLS, so a request from a non-loopback
peer crossed a network without it; a front end on the same host that
reports `X-Forwarded-Proto: http` for a non-loopback client counts the same
way). Both refusals can be lifted for a network the operator trusts to
protect the traffic (a WireGuard or similar overlay) with one setting on each
side, `llm-proxy.allow-plain-http = true`: in the device's configuration, and
in the server's TOML file (`ah-rest-server --config`). The proxy's own
introspection client keeps its stricter rule (`https://`, or `http://` to a
loopback host, with no override), because it sends the service token and a
device token in every request.

### Certificate distribution

The proxy publishes its CA **certificate** (never the key):

```text
GET /.well-known/agent-harbor/proxy-ca.pem     -> PEM certificate
GET /.well-known/agent-harbor/proxy-ca.json    -> { sha256, not_after, name_constraints, rotated_at }
```

Devices fetch the certificate from the proxy and verify it against the
fingerprint the Agent Harbor server reports for that proxy. The server reports
it in an authenticated API response, over the device's existing server session.
The fingerprint may also be pinned in configuration. A mismatch fails closed.
Devices cache the verified certificate under Agent Harbor's state directory.
Before each launch, a device fetches it again it when the cache is older than its
`rotated_at` or the fingerprint changed.

**Which name constraints a device accepts (decision Q30).** A proxy may be
reachable under several public names (`serve-remote --public-name` repeated:
a LAN name, an overlay name, an address), and its CA permits all of them. A
device accepts the CA when, beyond the fingerprint check:

- it is a CA with a critical name-constraints extension that permits at least
  one DNS subtree and no subtree of another kind;
- the host of the configured proxy URL is permitted: a DNS host equal to (or
  under) a permitted DNS subtree, an IP host as a single-address permitted
  iPAddress subtree;
- every other permitted DNS subtree is an intercepted provider host (or a
  name under one) or a public name the server's report declares
  (`name_constraints.permitted_dns`), and has at least two labels (or is
  `localhost`): a one-label subtree such as `internal` or `lan` would cover a
  whole namespace;
- no permitted DNS subtree other than an intercepted host is a parent domain
  of one (`openai.com` above `auth.openai.com`): it would cover the
  provider's other hosts, which the proxy never intercepts;
- every permitted iPAddress subtree is a single address that is the URL's IP
  host or that the report declares (`name_constraints.permitted_ip`);
- each address family is either excluded as a whole (`0.0.0.0/0`, `::/0`) or
  restricted to such single addresses.

_Rationale._ The name constraint protects devices against a **leaked CA
key**: whoever holds it can impersonate exactly the permitted names to the
agents that trust the CA. The proxy's own public names are names of the
proxy, which a leaked key can already impersonate under the URL host; adding
the proxy's other names adds no host outside the operator's own service. The
names a device accepts are the ones the server reports for the proxy (and
`ah servers proxy status` shows to the operator), never ones only the served
certificate claims, so a proxy cannot widen the set without that showing at
the server. IP subtrees stay single addresses, because a subnet would cover
other machines. A server that reported an unrelated name (another
service's domain) would widen what a leaked key impersonates to that name;
this is accepted because the server is already trusted to vouch for the CA
itself, the agent's traffic to non-intercepted hosts never passes through the
proxy (the relay tunnels it from the device), so exploiting the name also
needs a position on the device's network path, and a provider's own domain,
the valuable target, is refused as above. The relay (`raw-tls-mitm-launch --remote-proxy`), which
receives a certificate `ah` already verified against the report and pins by
fingerprint, re-checks the same structure with the certificate's own extra
names as the declared ones.

### Client side

```toml
[llm-proxy]
url = "https://proxy.example.internal:18443"
server = "home"            # the Agent Harbor server that vouches for the proxy
# ca-sha256 = "…"          # optional pin; otherwise taken from the server
```

When `[llm-proxy] url` is set (or `--llm-api-proxy-url` is given), `ah <agent>`:

1. obtains a device proxy token and the verified CA certificate;
2. builds the per-process trust environment exactly as for the local proxy
   (the augmented bundle plus the agent-specific variables);
3. points the agent at the proxy (`HTTPS_PROXY` or the agent's base-URL
   variable) with the token, and gives it a placeholder credential when the
   agent requires one to start;

   _Implemented as (decision Q6):_ the agent is pointed at a loopback
   **device relay** (`HTTPS_PROXY`), and only the relay holds the token: it
   adds `Proxy-Authorization: Basic base64(capture_session_id:token)` on its
   own connections to the proxy, and tunnels non-provider `CONNECT` targets
   from the device directly (Q8). The token is never in the agent's
   environment, argv or files
   ([LLM-Request-Capture.md § Remote-mode launch](LLM-Request-Capture.md#remote-mode-launch-device-relay)).
   Every provider credential the operator exported is removed from the
   agent's environment and the placeholder is set instead (Q12). Under the
   default Linux namespace sandbox the relay runs inside the sandbox with the
   agent, as the local capture wrapper does, and the sandbox's egress
   allowlist admits the proxy as the agent's LLM endpoint
   ([LLM-Request-Capture.md § Remote-mode launch](LLM-Request-Capture.md#remote-mode-launch-device-relay)).
   `--account` names an account of the proxy host's registry; it travels in
   the capture-session request and is never resolved against the device's
   registry (Q2).

4. records the proxy's capture session id in the session record, so capture
   from the remote proxy can be correlated with the local AHR recording.

#### Which agents remote mode applies to (decision Q31)

`[llm-proxy] url` turns remote mode on for every agent launch on the device.
Two keys of the same section scope it per agent. There is no per-agent
configuration section in Agent Harbor's configuration (agents are configured
by their own native files), so the scope is a list of agent names in the
section that turns remote mode on:

```toml
[llm-proxy]
url = "https://proxy.example.internal:18443"
server = "home"
direct-agents = ["cursor-cli"]   # never through the proxy
unserved-agents = "direct"        # agents the proxy has no account for
```

- **`direct-agents`** (agent names as `--agent` takes them, default empty):
  a listed agent launches as if `llm-proxy.url` were not set: with the
  device's own login and the local capture proxy, without contacting the
  remote proxy or its server. The launch prints one line on stderr,
  `ah: llm-proxy: <agent> is listed in llm-proxy.direct-agents; it launches
directly with this device's own login, not through <url>`. The device
  refusals of § Failure behaviour (Q11) do not apply to a listed agent,
  because it is not routed. An unknown agent name fails the configuration.
- **`unserved-agents`** (`"fail"`, the default, or `"direct"`): what a launch
  does when the proxy reports that it serves **no account of the agent**:
  the capture session is refused with `remote_proxy_no_account` (no
  `--account` was named and the proxy host has no default account for the
  agent). With `"direct"` the launch falls back to a direct launch, as for a
  `direct-agents` entry, and prints
  `ah: llm-proxy: <url> serves no <agent> account (remote_proxy_no_account);
llm-proxy.unserved-agents = "direct", so <agent> launches directly with
this device's own login`. With `"fail"` it fails as before.

  The capture session is requested before the agent is prepared, so the
  agent is prepared once, for the mode it runs in. A recorded launch makes
  the same decision before the recorder starts and again in the launch it
  records (which prints the line).

**What never falls back.** Only `remote_proxy_no_account` for a launch
without `--account` is "the proxy does not serve this agent". Everything
else still fails the launch, with or without `unserved-agents = "direct"`:
an `--account` the proxy does not have (`remote_proxy_account_not_found`;
the operator chose that account), an account the proxy has but cannot
present (`..._account_inactive`, `..._account_locked`,
`..._unsupported_credential`, `..._provider_not_routed`,
`..._rotating_credential_unsupported`; the proxy host's configuration
names the account, so the operator meant it to be served), a held or Google
login that cannot be refreshed, `remote_proxy_ca_rotation_required`, a
refused, revoked or expired device token, a plain-HTTP refusal, a
fingerprint mismatch or unconstrained CA, an unreachable proxy or server,
and the device refusals of § Failure behaviour. Each of these means the
operator's intent to route the agent is known and something is broken; a
direct launch would take the agent's traffic around the capture and the
account the operator chose.

_Rationale._ A silent fallback is what § Failure behaviour forbids: it would
send traffic, and the device's own credentials, around the controls the
operator configured. Both keys are explicit, per-device configuration, and
both print the line on every launch they apply to, so the choice is visible
where the session runs. `direct-agents` covers an agent the operator knows
the proxy cannot route; `unserved-agents = "direct"` covers a fleet where
the set of agents the proxy serves is decided on the proxy host (by which
agents have a default account there), so devices need no list that must be
kept in step with it. The fallback keys on the proxy's answer about the
**agent**, not about an account or the connection, because only that answer
says the operator did not ask for this agent to be proxied.

### Failure behaviour

An unreachable proxy, a fingerprint mismatch, or a rejected token fails the
launch with a diagnostic. There is no silent fallback to direct provider
access. A fallback would send traffic around the user's chosen controls.
The only direct launches in remote mode are the configured ones of
§ Which agents remote mode applies to (Q31), each announced on stderr.

Remote mode applies with or without `--no-monitoring`. It refuses, with a
diagnostic, the launches it cannot route: devcontainer and VM executors, the
ACP client, browser-automation agents and Go-based agents on macOS (Q11). It
also refuses a session whose repository LLM policy restricts providers or
accounts, because the device cannot check an account of the proxy host
against that policy.

## Planned Changes

### ✓ Single-holder ownership of rotating logins

_Implementation status:_ ✓ the holder record and `retired` status
(`ah_credentials::HolderRecord`), the proxy's refresh of a held login with
its single-flight, lock, journal and recovery (`ah_credentials::held`), the
per-request lookup and the `401` refresh in `serve-remote`, the failure codes
of the proxy side, and their display in `ah credentials list` / `status`
(§ Holding a login, § Refreshing a held login, § Failure behaviour of held
logins; Verification 1-3), independent of how a login is taken into
custody (the holder record is the whole model). ✓ Taking custody through
the existing `add`, `import`, `push` and `pull` on the proxy's credential
store (`llm-proxy-store.json`, Q18 as revised), the handover object, the
retirement of copies and `remove` of retired copies, holder tombstones,
`credential_held_by_llm_proxy` on `push` and for a local launch (Q25),
`vault_device` / `vault_fingerprint` / `held_accounts` in the registration
and `ah servers proxy status` (§ How a login reaches the proxy host through
§ Sync of held logins; Verification 4 and 6, in
`crates/ah-cli/tests/held_login_custody_e2e.rs`). ✓ The device placeholder
(`ah_credentials::held_placeholder`, the capture-session `placeholder`
descriptor, the session-scoped configuration directory of
`ah-cli`'s `agent::remote_llm_proxy::held_placeholder`), the auth-host
interception (`llm_api_proxy::remote::auth_host`) and
`remote_proxy_ca_rotation_required` (§ What the device's agent sees;
Verification 5 and 7, in `crates/llm-api-proxy/tests/remote_held_logins.rs`
and `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`). The real-binary
checks changed two details of the design, recorded in § What the device's
agent sees: the Codex placeholder carries the held login's ChatGPT account
id, and the grok placeholder entry carries a `user_id` (Q27).

**Problem.** The logins a fleet most wants to share are subscription logins
whose refresh token rotates on every refresh, with reuse detection: a Codex
ChatGPT login (`auth.json`) and a `grok login`. A copy on two machines
breaks both, because the first refresh retires the token the other copy
still holds and the provider then reports reuse ("refresh token reused") and
may revoke the token family
([RFC 9700 §4.14.2](https://www.rfc-editor.org/rfc/rfc9700#section-4.14.2)).
Q10 therefore refuses them today. The fleet goal is that the proxy host is
the **only** holder of each such login, and devices hold only a device proxy
token and a placeholder.

**Scope.** Holding is defined for two login shapes, whose refresh behaviour
was read from the agents themselves (§ Rationale below): Codex ChatGPT
logins (`auth_mode` `chatgpt`) and Grok OIDC logins (an
`https://auth.x.ai::<client-id>` entry). Every other rotating credential
keeps the Q10 refusal.

#### Holding a login

A login is **held** when its registry entry on the proxy host carries a
**holder record**. The record is part of the account entry in
`accounts.toml` ([Credentials-Management.md](Credentials-Management.md)
§ Account Metadata):

```toml
[[accounts]]
name = "work"
agent = "codex"
credential_kind = "rotating-token"
status = "active"

[accounts.holder]
device = "0123456789abcdef0123456789abcdef"   # this host's vault device id
since = "2026-10-22T09:00:00Z"
handed_over_refresh_token_sha256 = "…"        # see § Retiring the other copies
last_refresh = "2026-10-22T09:00:02Z"
last_refresh_error = ""                       # a code from § Failure behaviour, or empty
last_refresh_error_reason = ""                # why: the provider's code, or interrupted_refresh
```

"This host" is the vault device whose id `vault/this-device.json` in the
credentials directory records; a host that is not an enrolled vault device
holds nothing.

The proxy's credential source (`RegistryCredentialSource`) keeps every
check it makes today, with one change: a rotating credential is served when
its account has a holder record naming this host, and refused with
`remote_proxy_rotating_credential_unsupported` otherwise. The credential is
looked up **per request** from an in-memory cache of held credentials that
each committed refresh updates, instead of once per connection, because a
tunnel can outlive an access token.

A held account is always a plaintext registry entry: the proxy cannot open
a passphrase-encrypted one (it refuses those today,
`remote_proxy_account_locked`), so custody refuses an `encrypted` account
(§ How a login reaches the proxy host). The refresh journal below is therefore no
weaker than the key file it sits next to. For a held account the source
answers the held-login code of § Failure behaviour recorded in
`last_refresh_error` when the entry's `status` is `expired`, rather than
`remote_proxy_account_inactive`, and `ah credentials reauth` on the proxy
host sets `status` back to `active` and clears `last_refresh_error`.
`retired` (§ Retiring the other copies) is a new `AccountStatus` value.

#### Refreshing a held login

The proxy refreshes a held login itself, against the token endpoint the
login was issued by:

| Login | Endpoint                                                                                              | Grant                                                                                                     | Stored back                                                                                                             |
| ----- | ----------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| Codex | `POST https://auth.openai.com/oauth/token`                                                            | JSON `{client_id, grant_type: "refresh_token", refresh_token}`, the client id Codex uses, no `scope`      | Only the fields returned (`id_token`, `access_token`, `refresh_token`), and `last_refresh`, as Codex's own refresh does |
| Grok  | the `token_endpoint` of `{oidc_issuer}/.well-known/openid-configuration` (issuer `https://auth.x.ai`) | form-encoded `grant_type=refresh_token&refresh_token=…&client_id={oidc_client_id}` (a public PKCE client) | `key`, `refresh_token`, `expires_at` (from `expires_in`)                                                                |

**When.** Before a request is injected, when the stored access token is
inside the agent's own refresh window (Codex: the access token's JWT `exp`
is at most five minutes away, else `last_refresh` is more than eight days
old; Grok: `expires_at` minus 300 seconds has passed), and after an upstream
`401` answered to a request that carried the current access token (Q21).
Requests drive refreshes; an idle login is refreshed on its next use.

**One refresh at a time.** Per `(agent, account)`:

1. An in-process single-flight: concurrent requests that need a refresh
   wait for the one in flight and then use its result.
2. Across processes (a second `serve-remote` on the same registry, or
   a command taking custody or `ah credentials reauth` on the host), the existing credential-file
   lock (`ah_credentials::storage::lock_account_credentials`, crate-private
   today and exported for the proxy) is held for the whole refresh. After
   taking it the refresher re-reads the key file; when the stored refresh
   token differs from the one it meant to present, another process
   refreshed, and it adopts that result instead of refreshing. The lock is
   waited for at most `CREDENTIAL_LOCK_TIMEOUT` (10 s), so the provider call
   is bounded below that; a waiter that times out answers
   `remote_proxy_held_credential_refresh_unavailable` and never refreshes
   without the lock. Codex (`refresh_token` and `reload_if_account_id_matches`)
   and grok (`refresh/oidc_refresher.rs`: "disk has valid AT, adopting
   instead of consuming RT") guard their own refreshes the same way.

**Write-ahead journal.** A refresh writes
`keys/<account>/.<agent>.refresh.json` (mode `0600`) in three steps, each
written with the store's atomic write (temporary file, `fsync`, rename,
directory `fsync`):

1. **Before the provider call:** `{"state": "sent", "started_at",
"presented_refresh_token_sha256"}`.
2. **On a `2xx` answer, before anything else:** `{"state": "received",
"presented_refresh_token_sha256", "response": {...}}`, the token fields of
   the answer.
3. **Commit:** the key file is replaced with the merged credential (atomic
   write), the holder record's `last_refresh` is updated, the journal is
   removed and the in-memory cache updated.

On a refusal the error is recorded in `last_refresh_error` (and `status`)
first and the journal removed after, so a crash between the two leaves a
`sent` journal rather than a forgotten refusal. A failure known to precede
delivery (name resolution, connect, TLS handshake) also removes the journal.
Any other transient failure (a timeout or reset after the request was
written, a `5xx`, an unparseable answer) leaves the journal in `sent`: the
provider may have rotated the token, exactly as after a crash, and the next
attempt is the recovery below. Recovery runs under the lock whenever a
journal is found: at `serve-remote` start, before every refresh of an
account, and when custody is taken:

- `received`, and the stored refresh token is the one presented (or already
  the one received): the commit is re-applied (it is idempotent) and the
  journal removed. A crash after the answer arrived loses nothing.
- `received` with any other stored token: the login was replaced since (`ah
credentials reauth` or a new custody, which start a new token family);
  the journal is removed, never merged over the new login. `reauth` and
  custody also remove the journal themselves, under the lock.
- `sent`, and the stored refresh token's SHA-256 equals
  `presented_refresh_token_sha256`: the provider may or may not have
  processed the request. The proxy retries once with the stored token before
  serving the account (Q24); requests for the account meanwhile wait for
  that retry (the single-flight), and get `503`
  `remote_proxy_held_credential_refresh_unavailable` with `Retry-After` when
  it fails transiently or outlasts the lock bound. A
  rejection of the retry, including a `refresh_token_reused` answer (the
  expected one when the lost request had been processed), is reported as
  `remote_proxy_held_credential_needs_login` with the reason
  `interrupted_refresh`, not as reuse detected, because the copy that used
  the token was this proxy's own lost request.
- `sent` with a different stored token: a later commit superseded it; the
  journal is removed.

The proxy's configuration and the registry are still re-read per
connection, so a held login added, re-authenticated (`ah credentials
reauth`, which keeps the holder record and starts a new token family) or
removed on the proxy host applies without a restart.

#### How a login reaches the proxy host

There is no custody subcommand (Q18). A login is taken into custody by the
commands that already put a login into a credential store, `ah credentials
add`, `import` and `pull`, and it is moved from a device by `ah credentials
push`. What decides is the store the login lands in.

**The proxy's credential store.** `serve-remote` serves the registry its
`--credentials-config` / `--credentials-dir` name. At start, when that
directory belongs to an enrolled vault device (`vault/this-device.json`), it
records the fact in the store: `llm-proxy-store.json` (mode `0600`),

```json
{ "format": "ah-llm-proxy-store/v1", "vault_device": "<this device id>", "since": "<RFC 3339>" }
```

A store whose marker names this host's own vault device is a **proxy
store**. The marker is the one addition this design makes, and the smallest
one that works: no existing configuration on the `ah` side says that a
credential store serves a proxy (`serve-remote` is configured by its own
flags only), and asking the server from every `add` and `import` would put a
network round trip and a server session into commands that work offline
today. The proxy writes the marker itself, so no operator step is needed.
An operator who stops using a host as the proxy deletes the file; a marker
that names another device (a copied credentials directory) is ignored.

The proxy also reports its store in its registration with the server
(§ Sync of held logins): `vault_device`, and `vault_fingerprint`, the
SHA-256 of the vault's identity Ed25519 public key (`vault/umk.json`), which
every device of one vault shares and no other vault has. That is how a
device learns where to hand a login over. It needs no new configuration on
the device either: `push` already resolves the server (`--server`, else the
server `ah login` resolves).

- **A fresh login on the proxy host (recommended).** `ah credentials add
codex work` on the proxy host. The login exists nowhere else. Because the
  store is a proxy store and the login is a Codex ChatGPT or Grok OIDC
  login, `add` takes custody (below) instead of sealing the login for sync.
- **A login already on the proxy host.** `ah credentials import codex work`
  (from `$CODEX_HOME/auth.json` or `~/.codex/auth.json`; Grok from
  `$GROK_HOME/auth.json` or `~/.grok/auth.json`) on the proxy host. The
  native file is the other copy; `import` retires it (§ Retiring the other
  copies) before custody is committed, which needs the operator's
  confirmation on a terminal.
- **A login on another device.** On that device: `ah credentials push
--include-rotating` (after `ah credentials import` if the login is only in
  the agent's own files). When the server's proxy registration names a proxy
  store of this device's vault (`vault_fingerprint` equals this vault's and
  `vault_device` is another device in this vault's device roster), `push`
  hands each Codex ChatGPT and Grok OIDC login it would seal over to that
  store instead of sealing it under the UMK. A login already opted into
  sync (an existing vault object, sealed by `add` or `mint` on a device with
  a vault) is handed over by a plain `push` too, because sealing it under
  the UMK again would give every device a copy. A login that was never
  opted in is skipped as today, with a note that `--include-rotating` hands
  it over. For each login it hands over, `push`
  1. refuses while an Agent Harbor session that uses the account is running
     on the device (the daemon's session registry counts it live; the agent
     holds the token in memory and could refresh it);
  2. retires every copy on the device (§ Retiring the other copies); when a
     native copy is not confirmed, `push` changes nothing, uploads nothing
     and exits non-zero;
  3. seals the login as a **handover object**: the existing
     `ah-registry-credential/v1` envelope with `handover_to: <DEVICE_ID>`
     is sealed under the UMK like any registry object, and that sealed
     object is sealed again under a fresh data key wrapped only to the
     target device's X25519 public key from the vault's device roster
     (`ah_vault_crypto::wrap::wrap_to_recipient`, the wrapping enrollment
     uses for the UMK). Opening it takes both the target device's private
     key and the UMK, so no other enrolled device can open it, and only a
     device of this vault can have written it: the relay, which knows the
     target's public key, cannot plant one;
  4. replaces the account's own vault object with a tombstone naming the
     target device (§ Sync of held logins), so the push uploads no copy
     sealed under the UMK;
  5. uploads both through the blind relay (`PUT
/api/v1/vault/objects/{id}`). The handover object has its own id,
     `handover_<DEVICE_ID>_<account object id>`, never the account's, so
     another device's `push` of a stale copy cannot overwrite it. When the
     upload fails, `push` exits non-zero; both objects stay in the local
     vault and the next `push` uploads them.

  Then on the proxy host: `ah credentials pull`. A handover object
  addressed to this device is opened and taken into custody; `pull` then
  replaces both the handover object and the account's object with
  tombstones and uploads the two at once, so the relay keeps no ciphertext
  of the token. A handover of an account this host already holds is never
  taken: no device can hand over a held account (its `push` is refused),
  so it is a stale object the relay served again (versions are not
  authenticated), and storing its spent token would trip reuse detection
  at the provider. `pull` replaces it with a tombstone, reports it and
  leaves the held login unchanged.

- **Moving custody to another proxy host.** Start `serve-remote` on the new
  host with its own store; its registration then names the new store. On the
  current holder, `ah credentials push --include-rotating` hands each held
  login over exactly as above, after taking the credential-file lock (so no
  refresh is in flight) and recovering any journal; the held copy is
  retired and the running proxy stops serving it. `ah credentials pull` on
  the new host takes custody.

**Taking custody** (`add`, `import` and `pull` on a proxy store, every path)
runs in this order:

1. Only Codex ChatGPT and Grok OIDC logins are held. Any other login is
   stored as today. An encrypted account is refused: `add` and `import`
   of `codex` or `grok` with `--encrypted` on a proxy store fail before
   anything is acquired or stored, naming the reason (the proxy cannot open
   an encrypted entry), and a handover arrives decrypted and is stored in
   plaintext. `ah credentials encrypt` refuses a held account.
2. Retire the other local copies (the native files and AH-managed agent
   homes holding the same refresh token; the registry key file is the held
   copy and stays).
3. Write the key file and the holder record under the credential-file lock,
   and drop any refresh journal of an earlier login under that name.
4. Replace the account's vault object with a tombstone. `pull` uploads it at
   once; after `add` and `import` the next `push` does.
5. The running proxy reads the registry per connection, so it serves the
   login from its next connection and pushes the new `held_accounts`.
6. Perform one refresh through the journal, so a dead login fails here with
   the diagnostic of § Failure behaviour rather than at the first launch.
   The refresh uses the endpoints the agents themselves use, overridable
   only as the agents' own are (`CODEX_REFRESH_TOKEN_URL_OVERRIDE`;
   `GROK_OIDC_ISSUER`, else `GROK_OAUTH2_ISSUER`; an extra root CA from
   `CODEX_CA_CERTIFICATE`, else `SSL_CERT_FILE`, as Codex reads them). A rejection leaves the
   account held with the recorded failure (the command exits non-zero; `ah
credentials reauth` fixes it); a transient failure is a warning.

**Removing a held login** (`ah credentials remove` on the proxy host)
deletes the key file, the journal and the entry, and leaves the tombstone in
the vault. Nothing is revoked at the provider, and the tombstone keeps every
device from reviving a retired copy of the removed login; a later login
under the same name replaces it. The proxy stops serving the account on its
next connection and pushes `held_accounts` without it.

#### Retiring the other copies

A copy is found by the SHA-256 of its refresh token, recorded when custody
starts (`handed_over_refresh_token_sha256`). Retiring never deletes, and a
retired copy is never projected, refreshed, imported, pushed or used for a
launch:

- **Copies Agent Harbor owns** (the registry key file, the native credential
  file in an AH-managed agent home `$AH_HOME/agents/<agent>/` carrying the
  same refresh token): renamed to `<file>.retired-<UTC timestamp>` (mode
  `0600`), and the account entry gets `status = "retired"` with the holder
  record of the device that now holds it. `ah credentials list` shows the
  account as retired and names the holder. The operator confirms removal by
  running `ah credentials remove <ACCOUNT>`, which deletes the retired files
  (the renamed key file, and AH-managed home copies carrying the recorded
  refresh-token hash) and the entry.
- **Copies in the agent's own native locations** (`$CODEX_HOME/auth.json`,
  `~/.codex/auth.json`, `$GROK_HOME/auth.json`, `~/.grok/auth.json`): these
  are source-only for Agent Harbor
  ([Credentials-Management.md](Credentials-Management.md) § AH-Managed Agent
  Homes rule 4), so a native copy is retired only on the operator's
  confirmation. The command taking custody or handing the login over
  (`import` on the proxy host, `push` on a device) lists each file and asks
  on the terminal, per file, to move it to
  `<file>.retired-by-agent-harbor-<UTC timestamp>`. Declining any file, or
  running without a terminal, stops the command before anything is changed,
  stored or uploaded; it prints the files and exits non-zero, and the
  operator can move them away by hand and run it again. `import` reads its
  login from such a file, so an import on the proxy host always needs that
  confirmation; an unattended setup uses `add`. After the move the agent
  finds no login in that location. `pull` never moves a native file; it reports one that carries a
  held login's refresh token.
- **Never `codex logout`.** It revokes the refresh token at
  `https://auth.openai.com/oauth/revoke` before removing the file
  (`codex-rs/login/src/auth/revoke.rs`, `revoke_auth_tokens`), which would
  revoke the login the proxy now holds. `grok logout` clears the local
  credentials; it is not needed either. The diagnostics that name a native
  copy say so.

#### What the device's agent sees

A remote-mode launch whose capture session selects a held account receives,
in the capture-session `201` answer, a `placeholder` descriptor with the
login's non-secret shape (`{"shape": "codex-chatgpt", "plan_type": "plus",
"account_id": "…"}` or `{"shape": "grok-oidc", "issuer": "https://auth.x.ai",
"client_id": "…"}`); the device checks it (the shape matches the agent, the
issuer is `https://auth.x.ai`, every value a short plain identifier) before
writing anything. The adapter is given no API key, and `ah` writes a
placeholder login in the agent's own format into a **session-scoped**
configuration directory, never into the agent's own configuration directory
in the persistent AH-managed home, whose lineage the device keeps for its
own non-remote launches. The directory (`held-login-<id>`, mode `0700`)
lives under `.agent-harbor/held-login/` of the agent's isolated session
home, because Codex refuses to set up its helper commands (the `apply_patch`
alias) for a `CODEX_HOME` under the system temporary directory
(`codex-rs/arg0/src/lib.rs`), where the relay directory usually is; it
links every other entry of the agent's own configuration directory, so
settings, skills and session history stay the usual ones, and directories
of sessions older than a week are removed by later launches. (A launch in
the caller's own home uses the relay directory instead.) The agent's
credential variables are removed rather than set to the placeholder,
because Codex prefers `CODEX_API_KEY` over `auth.json` and an API-key
placeholder would send it to `api.openai.com` instead of the ChatGPT
backend:

- **Codex** (`CODEX_HOME/auth.json`): `auth_mode` `chatgpt`,
  `OPENAI_API_KEY` `null`, `tokens.refresh_token` `ah-proxy-managed`,
  `tokens.account_id` the held login's ChatGPT account id from the
  descriptor (`ah-proxy-managed` when the held login records none),
  `last_refresh` the launch time, and `id_token` and `access_token` unsigned
  JWT-shaped placeholders (header `{"alg":"none"}`, a non-empty literal
  signature segment) whose payload has `exp` one year ahead and, in the id
  token, the `chatgpt_plan_type` and `chatgpt_account_id` from the
  descriptor and no e-mail or user id. Codex parses these claims without
  verifying a signature, and refreshes only when the access token's `exp` is
  within five minutes, so it never refreshes proactively during a session.
  The account id must be the held login's: before a model request Codex
  0.154 and later look it up in the backend's account list (`GET
/backend-api/wham/accounts/check`, workspace routing discovery,
  `codex-rs/app-server/src/request_processors/account_processor/workspace_routing.rs`),
  which the backend answers for the held login, and fail with "selected
  workspace missing from routing discovery" for any other id. It is a
  workspace identifier, not a credential, and the proxy sends it upstream as
  `ChatGPT-Account-ID` anyway. The proxy replaces `Authorization` and
  `ChatGPT-Account-ID` on every request, as it does today.
- **Grok** (`GROK_HOME/auth.json`): one `https://auth.x.ai::<client-id>`
  entry with `auth_mode` `oidc`, `key` an unsigned JWT-shaped placeholder,
  `refresh_token` `ah-proxy-managed`, `expires_at` one year ahead,
  `create_time` the launch time, `oidc_issuer` / `oidc_client_id` from the
  descriptor, and `user_id` `ah-proxy-managed` (Q27: grok 1.0.52 refuses an
  entry without `user_id` and then reports "Not signed in"; it sends the
  value nowhere, so a placeholder suffices). grok uses only the entry keyed
  by its own client id (`b1a00492-073a-47ea-816f-4c329264a828` for the
  default `grok login` of grok 1.0.52, observed in its device-code request
  to a simulated issuer); a held login carries it, since that login was made
  by grok.
- **The placeholder is never imported.** The managed-home re-import and the
  host-credential import treat a login whose refresh token is
  `ah-proxy-managed` as placeholder material, as they already treat a
  placeholder API key.

**The agent's own refresh never reaches the provider.** Both agents still
refresh after a `401`, and a future version could refresh earlier. The
remote proxy therefore intercepts the agents' token endpoint hosts,
`auth.openai.com` and `auth.x.ai` (and `oauth2.googleapis.com` for agy's
Google login, § Google OAuth logins): they join the intercepted host set (so
the device relay forwards them to the proxy instead of tunnelling them
directly, and they join the CA's name constraints, Q26). On those hosts the
proxy:

- answers a refresh grant (`grant_type` `refresh_token`, JSON or
  form-encoded, on any path) whose refresh token is the placeholder itself,
  never forwarding it: it waits for a refresh of the session's held account
  that is in flight, then returns `200` `{"access_token": <new placeholder>,
"refresh_token": "ah-proxy-managed", "token_type": "Bearer",
"expires_in": <one year>}` (no `id_token`, which Codex keeps when absent).
  When the held account needs a login it answers `502` with the code of
  § Failure behaviour instead, never `400 invalid_grant`, because Codex
  caches an `invalid_grant` as a permanent failure and grok clears its
  credentials on one;
- refuses a refresh grant carrying any other refresh token with `403`
  `remote_proxy_device_refresh_token_refused`, without forwarding it: a real
  refresh token on a device is a copy that should have been retired, and the
  log entry names the device and account;
- answers `GET` of the issuer's OpenID discovery document and JWKS by
  fetching them from the issuer (or its `--route`) itself, without any
  header of the agent's (they carry no credential), rewriting a
  `token_endpoint` or `jwks_uri` that names another host to the same path on
  the issuer host, so the refresh stays on an intercepted host;
- refuses everything else (authorization, device-code and revocation
  requests) with `403` `remote_proxy_auth_host_refused`. A login is never
  performed through the proxy; it is performed on the proxy host.

**After an upstream `401`** (Q21): Codex's recovery first reloads
`auth.json`, finds it unchanged, and retries the request; that retry
already carries the refreshed token. Only a second `401` makes it send the
placeholder refresh grant. grok 1.0.52 re-reads its login, finds an
unexpired token and retries with it ("adopting instead of consuming RT"),
without any request to `auth.x.ai`. Either way the retry is injected with
the token the proxy's refresh committed. Both agents send their refresh
grant otherwise only when the placeholder falls inside their refresh window
(Codex five minutes, grok 300 seconds before expiry), which a one-year
placeholder does not during a session; grok then also fetches the issuer's
discovery document. All of this was observed with the real CLIs
(Verification 7).

#### Sync of held logins

- **`push` never uploads a held login.** `reconcile_registry_into_vault`
  skips an account with a holder record ("held by the LLM proxy; never
  synced"), with or without `--include-rotating`, and skips a retired
  account. The one exception is the handover of § How a login reaches the
  proxy host, which never seals under the UMK. A device's `push` also reads
  the proxy registration of its server (`GET
/api/v1/llm-proxy/registration`) and, when `held_accounts` lists an
  account it still has as a live copy, fails with
  `credential_held_by_llm_proxy` before anything is sealed or uploaded,
  naming `ah credentials pull`, so a stale copy on a device that never
  pulled the tombstone cannot be re-uploaded. The registration is read only
  when the device has a Codex ChatGPT or Grok OIDC login to seal; when it
  cannot be read, those logins are skipped with the reason and the rest of
  the push proceeds.
- **Names match within one vault only.** `held_accounts` names accounts by
  agent and account name, and account names are a namespace of one vault
  (the vault object id is derived from them). A device compares names only
  when the registration's `vault_fingerprint` equals its own vault's; the
  devices of another vault in the organization (another user) are never
  refused because of a held account of the same name.
- **The vault object of a held login is a tombstone**: an
  `ah-registry-credential/v1` envelope with the account metadata, the holder
  record and no credential payload. The device that hands a login over and
  the proxy host that takes custody write it, replacing a previously sealed
  copy, so the relay keeps no ciphertext of the token. In a sync conflict a
  tombstone always wins over a sealed copy.
- **`pull` never materializes a held login.** A tombstone retires the local
  copies of that account (§ Retiring the other copies; AH-owned copies only,
  native copies are reported with the instruction to move them away), on
  every device except the holder. A tombstone of an account the device does
  not have creates nothing. A handover object (recognised by its
  `handover_` id) addressed to another device is skipped without trying to
  open it; one addressed to this device is taken into custody (§ How a
  login reaches the proxy host).
- **The server records the holder.** The proxy adds its store and
  `held_accounts` to its registration (`PUT
/api/v1/llm-proxy/registration`): `vault_device`, `vault_fingerprint`,
  and for each held login `{agent, account, holder_device, since, state,
state_changed_at}`, where `state` is `ok`, `refreshing`,
  `refresh_unavailable`, `needs_login` or `reuse_detected`. Names, device
  ids, a public-key fingerprint and states only, never a token or a token
  hash. The proxy pushes it again when a held login is added or removed or
  its state changes. `ah servers proxy status` prints it on any device.

#### Failure behaviour of held logins

| Condition                                                                                                                                 | Code                                               | Answer to the agent           | Account state         |
| ----------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------- | ----------------------------- | --------------------- |
| Refresh rejected: `invalid_grant`, `refresh_token_expired`, `refresh_token_invalidated`, a `401`, or an unrecoverable interrupted refresh | `remote_proxy_held_credential_needs_login`         | `502`                         | `needs_login`         |
| Refresh rejected as reuse (`refresh_token_reused`)                                                                                        | `remote_proxy_held_credential_reuse_detected`      | `502`                         | `reuse_detected`      |
| Provider unreachable, `5xx`, unparseable answer, interrupted refresh being retried                                                        | `remote_proxy_held_credential_refresh_unavailable` | `503` with `Retry-After`      | `refresh_unavailable` |
| Request to an auth host that is not a placeholder refresh or discovery                                                                    | `remote_proxy_auth_host_refused`                   | `403`                         | unchanged             |
| Refresh grant with a non-placeholder refresh token                                                                                        | `remote_proxy_device_refresh_token_refused`        | `403`                         | unchanged             |
| Held Codex or Grok account (or agy Google account), CA without its auth host                                                              | `remote_proxy_ca_rotation_required`                | capture session refused `502` | unchanged             |
| Rotating login not held by this host                                                                                                      | `remote_proxy_rotating_credential_unsupported`     | `502` (unchanged)             | unchanged             |
| agy Google login: Google rejected the refresh (§ Google OAuth logins)                                                                     | `remote_proxy_google_login_needs_login`            | `502`                         | in memory only        |
| agy Google login: token endpoint unreachable, `5xx`, unparseable                                                                          | `remote_proxy_google_login_refresh_unavailable`    | `503` with `Retry-After`      | in memory only        |
| Request to the identity host that is not the user-info lookup                                                                             | `remote_proxy_identity_path_refused`               | `403`                         | unchanged             |

- The provider's error code is classified as Codex classifies it
  (`classify_refresh_token_failure`): `refresh_token_reused` is reuse;
  `refresh_token_expired`, `refresh_token_invalidated`, a `401`, and `400`
  `invalid_grant` are permanent; anything else is transient. Grok reports
  rejections as a plain OAuth `invalid_grant`, which cannot tell reuse from
  other rejections, so it is `needs_login`. Reuse means another holder
  exists: its message tells the operator to look for a copy that was not
  retired, then re-authenticate.
- A permanent state stays until `ah credentials reauth <ACCOUNT>` on the
  proxy host replaces the login; the proxy does not refresh again with a
  rejected token. A transient state is retried on the next request, at
  most once per 30 seconds per account.
- **Where it surfaces.** The JSON body `{"error": "<code>", "message":
"..."}` returned to the agent (the message names the agent, the account
  and the fix, never a token); the capture-session refusal, which fails a
  launch before the agent starts with the code; the proxy's log, one
  `held credential refresh` event per refresh with the agent, account,
  outcome, code and duration (no token, no token hash); the holder record's
  `last_refresh_error` and the account `status` (`expired` for the permanent
  states), shown by `ah credentials list` and as the CREDENTIAL column of
  `ah credentials status` on the proxy host ("held, access ok 52m", "held:
  needs login (reuse detected)"); and `held_accounts` in
  `ah servers proxy status` on devices.

#### Rationale: how the agents refresh

Read from source at Codex revision `a9b0815167` (paths under
`third-party/codex/codex-rs/`):

- **Endpoint.** `login/src/auth/manager.rs`: `REFRESH_TOKEN_URL =
"https://auth.openai.com/oauth/token"`, overridable only by
  `CODEX_REFRESH_TOKEN_URL_OVERRIDE` (`refresh_token_endpoint`); no base-URL
  setting moves it. `request_chatgpt_token_refresh` posts JSON
  `{client_id, grant_type, refresh_token}` (`login/src/oauth/client.rs`,
  `OAuthClient::refresh`); `persist_tokens` stores only the returned fields
  and sets `last_refresh`.
- **Trigger.** `AuthManager::should_refresh_proactively`: the access
  token's JWT `exp` within `CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES` (5);
  only when it has no parseable `exp`, `last_refresh` older than
  `TOKEN_REFRESH_INTERVAL` (8 days). The id token's `exp` is not used.
- **On `401`.** `UnauthorizedRecovery` (manager.rs): `Reload` (re-read
  `auth.json`, only when `tokens.account_id` matches, so the placeholder
  carries one), retry, then `RefreshToken`, retry, then the error. Callers in
  `core/src/client.rs`, `handle_unauthorized`.
- **Failures.** `classify_refresh_token_failure`: `refresh_token_expired`,
  `refresh_token_reused`, `refresh_token_invalidated`, else `Other`; a `401`,
  a non-`Other` reason or `400 invalid_grant` is permanent and is cached
  against the auth snapshot; other statuses are transient.
- **Parsing.** `login/src/token_data.rs`, `decode_jwt_payload`: three
  non-empty segments, payload base64url JSON, no signature check. An
  unparseable `id_token` makes `auth.json` fail to load, which Codex treats
  as signed out.
- **Precedence.** `load_auth`: `CODEX_API_KEY` from the environment wins over
  `auth.json`.
- **Logout.** `logout_with_revoke` revokes the refresh token
  (`login/src/auth/revoke.rs`).

Grok has no source in the workspace: grok 1.0.52 is a stripped,
closed-source binary. What follows comes from the `file.rs:line` tracing
labels and documentation embedded in it (crate `xai-grok-login`) and from
[3rd-Party-Agents/Grok-Build.md](3rd-Party-Agents/Grok-Build.md); the
real-binary checks in § Verification confirm what the design relies on:

- **Endpoint.** Issuer `https://auth.x.ai`; the token endpoint is discovered
  from `{issuer}/.well-known/openid-configuration` (`oidc/protocol.rs`);
  overridable by `GROK_OAUTH2_ISSUER` / `GROK_OIDC_ISSUER`. The default
  `grok login` is the OAuth2 flow at `auth.x.ai` with client id
  `b1a00492-073a-47ea-816f-4c329264a828` (observed in its device-code
  request; overridable by `GROK_OAUTH2_CLIENT_ID`), stored as an
  `https://auth.x.ai::<client-id>` entry with `auth_mode` `oidc` and the
  fields `key`, `refresh_token`, `expires_at`, `create_time`, `user_id`
  (required), `email`, `oidc_issuer` and `oidc_client_id`. The proxy uses
  the stored entry's `oidc_client_id`.
- **Trigger.** A background task refreshes at `expires_at` minus
  `GROK_AUTH_EARLY_INVALIDATION_SECS` (default 300; `manager.rs`,
  `start_proactive_refresh`); on a `401` it re-reads its login and retries
  (`recovery.rs`), refreshing only when the stored token is expired or
  inside that window (observed, Verification 7). No evidence that the JWT
  `exp` drives refresh.
- **Rotation.** Built for single-use refresh tokens: it re-reads
  `auth.json` under `auth.json.lock` before refreshing and adopts a sibling's
  token (`refresh/oidc_refresher.rs`, `manager/refresh_chain.rs`: "returning
  transient to avoid refresh token reuse"); after a permanent failure it
  clears the stored login (`manager.rs`, "cleared credentials after permanent
  refresh failure").

#### Verification

Integration tests of the implementation. Items 1-3 are implemented in
`crates/llm-api-proxy/tests/remote_held_logins.rs`
(`two_devices_share_held_logins_over_many_refresh_cycles_without_reuse`,
`rejected_and_failed_refreshes_are_diagnosed`,
`upstream_401_refreshes_the_held_login_and_is_passed_through`,
`restart_mid_refresh_keeps_the_token_pair`, and
`rotating_logins_not_held_here_are_still_refused` for the Q10 refusal that
stays), with the device side played by test clients. Item 5 is
`device_agent_refresh_is_answered_by_the_proxy_and_never_forwarded` (proxy
side, with test clients) and
`e2e_held_login_launch_writes_the_placeholder_and_scrubs_credentials`
(`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`: the real `ah agent
start` launch path with a stand-in agent), plus
`held_logins_need_a_ca_that_permits_the_auth_hosts` for Q26; item 7 is
`e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`
and
`e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`
in the same file. In item 2, the `ah credentials list` / `status` display is covered by
unit tests (`list_labels_show_held_and_retired_accounts`,
`held_logins_show_their_custody_state_in_the_credential_column`), and
`ah servers proxy status` waits for `held_accounts`. Simulated providers are
justified in each test header, as the guidelines require: the real token
endpoints cannot be driven to reuse detection on demand. The simulators
(a Codex-style JSON token endpoint and a Grok-style OIDC issuer with
discovery and a form-encoded token endpoint, both reached through the
existing `serve-remote --route HOST=URL`) implement refresh-token rotation
with reuse detection: every refresh retires the presented token, and
presenting a retired one answers the provider's reuse error and revokes the
family. They count refresh grants per token family and log every refresh
token presented.

1. **Two devices, many refresh cycles, no reuse.** Codex-style and
   Grok-style held logins; two devices (separate state directories and
   device tokens) run concurrent requests through one proxy while the
   simulator's access tokens expire every few seconds, over at least five
   refresh cycles. No request fails, the simulator sees exactly one refresh
   per cycle and no reuse, and neither device's files, environment or argv
   ever contain a real refresh or access token (only the placeholder).
2. **Refresh failure is diagnosed.** The simulator rejects the refresh
   (`invalid_grant`, and separately `refresh_token_reused`): the agent's
   request gets `502` with `remote_proxy_held_credential_needs_login` /
   `..._reuse_detected`; a new launch fails at the capture session with the
   same code before the agent starts; `ah credentials list` / `status` on
   the proxy host and `ah servers proxy status` show the state; the proxy
   log has the event and no token. A transient `5xx` gives `503` with
   `Retry-After` and recovers on the next request.
3. **Restart mid-refresh keeps the pair.** The proxy process is killed
   (a) after the simulator rotated the token and the journal says
   `received`, and (b) after the request was sent and before an answer was
   written to the journal (the simulator holds its answer). After restart, (a) serves
   with the rotated pair and no further refresh; (b) retries once, and the
   test asserts both outcomes: the simulator had not processed the request
   (retry succeeds) and had processed it (`needs_login`,
   `interrupted_refresh`). The key file is never left torn or empty.
4. **Push and pull never carry a held login.** On a host with a held login,
   `ah credentials push` and `push --include-rotating` upload no object
   containing a token (the relay's stored ciphertext is opened with the vault
   key and checked); the tombstone is uploaded instead. A second device that
   still has a registry copy is refused by `push` with
   `credential_held_by_llm_proxy`, and its `pull` retires the copy (renamed,
   `status = "retired"`, nothing deleted) until `ah credentials remove`.
5. ✓ **The agent's own refresh never reaches the provider.** With the
   device's placeholder, a forced `401` makes the agent send its refresh
   grant; the proxy answers it, the simulator's token endpoint receives no
   request carrying the placeholder, and a refresh grant with a
   non-placeholder token is refused with
   `remote_proxy_device_refresh_token_refused` and not forwarded.
   Authorization, device-code and revocation requests to the auth hosts get
   `remote_proxy_auth_host_refused`, a held login that needs a login answers
   the placeholder refresh with its `502` code, and grok's discovery is
   answered with its token endpoint on `auth.x.ai`. On the device, the
   launch writes the placeholder into a session-scoped directory, removes
   every credential variable, and leaves no real token in any file
   (followed through the directory's links), the environment or the argv.
6. **Handover.** `push --include-rotating` from a device of the proxy's
   vault: refused while a session uses the account; without a terminal it
   changes nothing and lists the native copy; with confirmation it retires
   every copy, only the target device can open the handover object (another
   enrolled device's `pull` skips it), and `pull` on the proxy host takes
   custody, leaves tombstones and serves the login. `add` and `import` on a
   proxy store take custody directly; `import` without a terminal changes
   nothing.
7. ✓ **Real binaries against the simulated provider.** Codex CLI and grok
   CLI launched in remote mode (`ah agent start`) with a held account: each
   starts with the placeholder (Codex in ChatGPT mode, reaching the
   simulated `chatgpt.com/backend-api/codex`), completes requests across
   several proxy-side refreshes, recovers from forced upstream `401`s
   through its own recovery path, and never refreshes proactively with the
   one-year placeholder. A second launch with a placeholder inside the
   agent's refresh window (the test seam
   `_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS`) drives the agent's own refresh
   grant, which the proxy answers; the agent stores the one-year answer and
   keeps its login. Grok's check also settled Q27. When a binary is absent
   (`AH_CODEX_BINARY` / `AH_GROK_BINARY`, else `PATH`; grok older than 1.0
   counts as absent) the test skips with a message naming it, and
   `AH_TEST_REQUIRE_REAL_AGENTS=1` makes that a failure. Observed on
   2026-10-22 with Codex 0.162.1 and 0.154.0 and grok 1.0.52: Codex's two
   `401`s were followed by one `POST auth.openai.com/oauth/token` answered by
   the proxy and a served retry; grok recovered from three `401`s without
   contacting `auth.x.ai`, and with the near-expiry placeholder sent one
   discovery `GET` and one grant, both answered. Codex's only connection
   outside the intercepted hosts was its metrics export to `ab.chatgpt.com`,
   which the relay tunnels directly; the test turns Codex analytics off in
   the device's Codex configuration so that it reaches no real host, and
   fails if the relay tunnels any connection of either agent directly.

### ✓ Google OAuth logins (agy)

_Implementation status:_ ✓ the proxy side (`ah_credentials::google_login`:
the login shape, the refresh grant and the in-memory token cache;
`llm_api_proxy::remote::injection`, `auth_host`), the device placeholder
(`ah_credentials::held_placeholder`, shape `agy-google`; the session-scoped
home of `ah-cli`'s `agent::remote_llm_proxy::held_placeholder`), the
interception of `oauth2.googleapis.com` and the per-host CA check
(decision Q32; Verification below), checked against the real agy 1.4.5.

**Problem.** agy (the AntiGravity CLI) signs in with a Google account. Its
login carries a Google OAuth refresh token, so the proxy's rotating-credential
guard (`CredentialKind::rotates_on_use`, Q10) refused it with
`remote_proxy_rotating_credential_unsupported`, although Google refresh
tokens do not rotate: a refresh returns no new refresh token, and the token
stays valid until it is revoked, unused for six months or otherwise expired
([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)).
Sync already treats such a login as shareable for that reason
(`RefreshTokenSemantics::of`, [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)).

**Scope.** An agy login of the Google-account kind, the `StoredToken` of
[3rd-Party-Agents/AntiGravity.md](3rd-Party-Agents/AntiGravity.md#credentials)
with `auth_method` `consumer`, a non-empty `token.refresh_token` and
`token.access_token`. A `gcp` login is not served
(`remote_proxy_unsupported_credential`): agy 1.4.5 does not refresh it but
starts its interactive login (observed), so its refresh grant is unknown.
Gemini CLI's Google login keeps the Q10 refusal; no placeholder shape is
defined for it.

#### Serving without custody

The login is served from the proxy host's registry like a static key or a
setup token: no holder record, no refresh journal, no retirement of other
copies, no tombstone. Copies of a non-rotating login do not invalidate each
other, so the single-holder machinery of § Single-holder ownership has
nothing to protect; the same account may also be synced to devices by
`ah credentials push` as today. The device does not need it either way: the
device's agy runs with a placeholder (below). The recorded kind does not
matter: an agy account an earlier release recorded `rotating-token` is
served too, because whether a refresh token rotates is the provider's
property ([`RefreshTokenSemantics::of`](../crates/ah-credentials/src/kind.rs)),
not the account's.

**Refresh on the proxy host.** The stored access token expires after an
hour, so the proxy refreshes it itself, as agy would:

| Endpoint                                   | Grant                                                                                                                                                        | Kept                                                    |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------- |
| `POST https://oauth2.googleapis.com/token` | form-encoded `grant_type=refresh_token&refresh_token=…&client_id=…&client_secret=…`, agy's Google-account OAuth client (§ Where the OAuth client comes from) | `access_token` and its expiry (`expires_in`), in memory |

**Where the OAuth client comes from.** A refresh token is bound to the OAuth
client it was issued to, so the proxy must present agy's own `client_id` and
`client_secret`. agy does not store them in its login files, and Agent Harbor
**never hard-codes the secret**: a committed secret (even a public installed-app
one Google does not treat as confidential,
<https://developers.google.com/identity/protocols/oauth2/native-app>) is a
committed credential, which the campaign rules and secret-scanning push
protection forbid. Instead the client is **recorded alongside the login** in
the account's stored payload (`google_oauth_client` =
`{"client_id", "client_secret"}`, the secret one value or an array of
candidates). `ah credentials add` / `import` of an agy `consumer` login on a
proxy store records it, scanning the installed agy binary for the secret
(`ah_agents::antigravity::agy_google_oauth_client`, which locates agy by
`AH_AGY_BINARY` else `PATH` and reads the `client_secret` pattern Google
issues: the installed-app prefix and 28 characters, cut at that length
because agy is a Go binary whose string literals are laid out back to back,
so a secret is directly followed by the next literal — in agy 1.4.5 by a
word, and by another secret). The `client_id` is a public, documented identifier (not a secret),
and defaults to the one in
[3rd-Party-Agents/AntiGravity.md](3rd-Party-Agents/AntiGravity.md#credentials)
when the record names none. Because nothing in the binary reliably pairs a
secret with a client id and a release may embed several, the record carries
every secret candidate and the proxy's refresher tries each, caching the one
the provider accepts (a wrong one answers `invalid_client`, which consumes no
token). When no client is recorded and none can be sourced, the login cannot
be refreshed: the proxy answers `remote_proxy_google_login_needs_login` with
the reason `oauth_client_unavailable`, and the fix is to run `ah credentials
import agy` on the proxy host where agy is installed. An operator may also
record the client by hand in the payload (for a host without an agy binary).

- **When.** Before a request is injected, when the cached access token
  expires within five minutes (agy itself, a Go `oauth2.TokenSource`,
  refreshes ten seconds before `expiry`; the wider margin keeps a long
  streaming request inside the token's life), and after an upstream `401`
  answered to a request that carried the current access token (the `401`
  is then passed on, as for a held login, Q21). One refresh in flight per
  account (an in-process single-flight); requests that need it wait for it.
  The stored access token is used first while it is valid.
- **Nothing is written back.** The refreshed access token lives in the
  proxy's memory only, keyed by the account and the SHA-256 of the stored
  refresh token. The key file is not rewritten: its refresh token stays
  valid, and leaving the file alone keeps the account's vault object stable
  for sync. A restart refreshes once more. A re-imported or re-added login
  (another refresh token) starts a new cache entry. A `refresh_token` in
  Google's answer (Google sends none for a refresh grant) is ignored.
- **The endpoint is overridable** only as the other refresh endpoints are:
  `serve-remote --route oauth2.googleapis.com=URL` (with `--upstream-ca-cert`
  for a simulated provider's CA).
- **Failures.** A rejection (`400 invalid_grant`, a `401`, `invalid_client`)
  is `remote_proxy_google_login_needs_login` (`502`): the login was revoked,
  expired unused or belongs to another client; the operator signs in again
  and re-imports it on the proxy host (`ah credentials import agy`, `ah
credentials reauth`). The rejection is remembered for that refresh token,
  so the proxy does not ask Google again until the stored login changes. An
  unreachable endpoint, a `5xx` or an unparseable answer is
  `remote_proxy_google_login_refresh_unavailable` (`503` with `Retry-After`),
  retried at most once per 30 seconds per account. Both refuse the capture
  session too, so a launch fails before agy starts.
- **Hosts.** The access token is presented, as `Authorization: Bearer` in
  place of the placeholder, to agy's Cloud Code hosts
  (`cloudcode-pa.googleapis.com`, `daily-cloudcode-pa.googleapis.com`,
  `businessaicode.googleapis.com`) and to agy's **identity host**
  `www.googleapis.com` for its user-info lookup only: `GET
/oauth2/v2/userinfo` (or `/oauth2/v3/userinfo`). agy 1.4.5 refuses to
  start without it ("Eligibility check failed: failed to fetch user info:
  401 Unauthorized", observed with the placeholder sent to Google), so the
  host is intercepted (it joins the intercepted set and the CA's name
  constraints). Every other request there is refused with `403`
  `remote_proxy_identity_path_refused` before any credential is looked up
  or anything is forwarded: the host serves every Google API, and the
  login's token (whose scopes include `cloud-platform`) must reach none of
  them. The answer gives the device the account's e-mail and name, which
  identify the account but grant nothing. A session for another agent's
  account is refused there as on any host its credential does not belong to
  (`remote_proxy_host_not_served_by_account`), so no agent's traffic to
  `www.googleapis.com` is forwarded with any credential.
- **Only the sessions that need them route the Google hosts.**
  `oauth2.googleapis.com` and `www.googleapis.com` serve far more than agy:
  any process an agent starts (`gcloud`, Google client libraries, a `curl`
  of a Google API) reaches them with the device's own Google credentials,
  and the proxy answers only a placeholder refresh and the user-info lookup
  there. So they are **session-scoped**
  (`ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS`): the device relay
  forwards them to the proxy only when the launcher names them
  (`raw-tls-mitm-launch --remote-proxy-session-host HOST`), which `ah` does
  for a session whose capture-session answer carries the `agy-google`
  placeholder. Every other session, of agy too when it is not served a
  Google login, tunnels them from the device like any other host (Q8). They
  stay in the intercepted set and the CA's name constraints, so the proxy
  can serve them when asked; the token endpoints of the rotating logins
  (`auth.openai.com`, `auth.x.ai`) stay routed for every session (Q26).

#### What the device's agy sees

The capture-session `201` answer carries the descriptor
`{"shape": "agy-google", "auth_method": "consumer"}`. The device writes a
placeholder `StoredToken`:

```json
{
  "auth_method": "consumer",
  "token": {
    "access_token": "<unsigned JWT-shaped placeholder>",
    "token_type": "Bearer",
    "refresh_token": "ah-proxy-managed",
    "expiry": "<one year ahead, RFC 3339>"
  }
}
```

- **Where.** agy 1.4.5 reads its login from
  `$HOME/.gemini/antigravity-cli/antigravity-oauth-token` and ignores
  `GEMINI_DIR` for it (observed; AntiGravity.md), so the placeholder needs
  a `HOME` of its own. The launch makes a **session-scoped home**
  (`held-login-<id>`, mode `0700`, under `.agent-harbor/held-login/` of the
  agent's managed home, as for Codex and grok): every entry of the managed
  home is linked into it, except `.gemini`, which is rebuilt one level at a
  time so that the two token files (the CLI file above and
  `.gemini/jetski-standalone-oauth-token`, which older releases read) are the
  placeholder and both keyring-unavailable markers
  (`.gemini/antigravity-cli/cache/` and `.gemini/cache/`) are fresh; every
  other entry, conversations and settings included, is a link to the managed
  home's own. `HOME`, `USERPROFILE` and `GEMINI_DIR` point into it. The
  managed home's own login is never written, so the device's non-remote agy
  launches keep their lineage, and the placeholder is never imported
  (`is_placeholder_login`).
- **The OS keyring.** agy reads the OS keyring before its token file unless
  a keyring-unavailable marker is less than an hour old, so the fresh
  markers keep it on the placeholder (the existing rule of AntiGravity.md
  § Known limitations applies: a session that outlives the marker's hour may
  read a keyring login of the device's own, which the proxy then replaces on
  every Cloud Code request).
- **agy never refreshes during a session.** agy refreshes only when its
  token's `expiry` has passed (observed with agy 1.4.5: a Cloud Code `401`
  answered to an unexpired token is reported as an error, not refreshed),
  and the placeholder's is a year ahead. When it does refresh (the test seam
  `_AH_TEST_HELD_PLACEHOLDER_LIFETIME_SECS`), its grant goes to
  `oauth2.googleapis.com`, which the proxy intercepts as an auth host
  (§ What the device's agent sees): a grant carrying the placeholder is
  answered with the held logins' answer (`{"access_token": <new
placeholder>, "refresh_token": "ah-proxy-managed", "token_type": "Bearer",
"expires_in": <one year>}`; agy stores the access token and its expiry
  and keeps the placeholder refresh token, observed), a grant carrying any
  other refresh token is refused with `403`
  `remote_proxy_device_refresh_token_refused`, and everything else there
  (device-code requests) with `403` `remote_proxy_auth_host_refused`. The
  answer is never `400 invalid_grant`: agy 1.4.5 answers that by starting
  its interactive login (observed).
- **Hosts the proxy does not intercept.** agy also reaches its feature
  catalog (`antigravity-unleash.goog`), its updater and telemetry
  (`play.googleapis.com`, which it sends its access token to). These are not
  intercepted (the relay tunnels them from the device, Q8), so telemetry
  carries only the placeholder; agy 1.4.5 completes its turn when they fail
  (observed with the relay refusing them).

#### Verification

`crates/llm-api-proxy/tests/remote_google_login.rs` (the proxy and a
simulated Google token endpoint behind `--route oauth2.googleapis.com=…`,
with test clients as devices): a capture session for an agy Google account
is issued with the `agy-google` descriptor; Cloud Code requests carry the
access token the proxy obtained, never the placeholder; an expiring access
token is refreshed on the proxy host once per expiry with agy's grant shape
(the stored refresh token, form-encoded) and an upstream `401` refreshes it;
the key file is unchanged; the identity host forwards the user-info lookup
and refuses another Google API with `remote_proxy_identity_path_refused`;
a placeholder refresh grant to
`oauth2.googleapis.com` is answered without reaching the simulator, and one
with another refresh token is refused; a rejected refresh is
`remote_proxy_google_login_needs_login` at the capture session and on
requests (and is not retried for the same refresh token), a `5xx` is
`..._refresh_unavailable` with `Retry-After`, a `gcp` login is
`remote_proxy_unsupported_credential`; the client secret is read from the
account's recorded `google_oauth_client` (a fake value, not a real
secret), and an account with no recorded client answers
`remote_proxy_google_login_needs_login` (`oauth_client_unavailable`); a CA
rotated for Q26 only (without
the Google hosts) refuses the capture session with
`remote_proxy_ca_rotation_required` while a held Codex session is served,
and both are served after `rotate-ca`
(`agy_google_login_is_served_and_refreshed_on_the_proxy_host`,
`google_login_failures_and_the_per_host_ca_rule`).
`crates/ah-cli/tests/held_login_remote_launch_e2e.rs`,
`e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`
runs the real agy (`AH_AGY_BINARY`, else `PATH`; 1.4 or newer, else
skipped) through `ah agent start` in remote mode against the simulated token
endpoint and Cloud Code (`llm-api-proxy test-server`): no refresh token on
the device, the turn completes, the proxy refreshes on expiry with the
client secret recorded from the agy binary under test (the simulator accepts
exactly those candidates; no secret is hard-coded, in the test or the
product), and agy's own
refresh with an expired placeholder is answered by the proxy and never
reaches the simulated Google endpoint. The device's agy runs with temporary
homes and fresh keyring-unavailable markers, so neither the host's agy login
nor its keyring is read, and the relay's test seam
(`_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS`) refuses the hosts the proxy does
not intercept. Observed on 2026-10-23 with agy 1.4.5 (Linux musl release):
the turn completed through the proxy with two proxy-side refreshes; its
user-info lookup and every Cloud Code request upstream carried the proxy's
access token; with an expired placeholder it sent two refresh grants to
`oauth2.googleapis.com` (one per credential stack), both answered by the
proxy, and kept the placeholder refresh token; the relay refused its
connections to `antigravity-unleash.goog`, `play.googleapis.com` and the
Playwright download hosts (`*.azureedge.net`), which did not keep it from
completing the turn. Simulator note: agy first asks for a conversation title,
which the Cloud Code test server answers from the scenario, so its scenario
carries the answer twice.

## Open Questions

- **Go clients on macOS.** Go ignores `SSL_CERT_FILE` on macOS, so Go-based
  agents need the CA in the user's login keychain trust settings or an
  agent-specific option. Which agents are affected is tracked in
  [3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md](3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md).

  _Resolved (Q11):_ an affected agent (`agy`) fails the launch on macOS
  with a diagnostic; a launch never modifies the keychain.

- **Subscription credentials.** Some subscription logins (OAuth refresh tokens)
  rotate on use. A proxy injecting them centrally must be their only user, or
  refresh-token reuse invalidates them on every device.

  _Resolved (Q10):_ the proxy refuses credentials that rotate on use
  (`remote_proxy_rotating_credential_unsupported`) until single-holder
  ownership is designed.

  _Resolved (Q10, amended 2026-10-22):_ resolved by **single-holder
  ownership** ([Planned Changes](#planned-changes), Q17-Q27). A rotating
  login that the proxy host **holds** (its registry entry carries a holder
  record naming this host) is refreshed by the proxy alone and injected per
  request. The refusal stays, unchanged, for every rotating credential the
  proxy host does not hold: an imported or pulled login that was never
  taken into custody, a login another device holds, a browser session, and
  every rotating kind holding is not defined for (Claude Code's interactive
  OAuth login, goose, Cline). Holding is defined for Codex ChatGPT logins
  and `grok login` OIDC logins only.

- **Who refreshes a held login, and how a crash is survived.**

  _Resolved (Q17):_ the proxy host's credential store owns a held login.
  The proxy refreshes it itself: one refresh in flight per account (an
  in-process single-flight plus the existing credential-file lock across
  processes), a write-ahead refresh journal written before the provider call
  and again with the provider's answer before the key file is replaced, and
  a recovery rule for each journal state after a restart
  ([§ Refreshing a held login](#refreshing-a-held-login)).

- **How a login reaches the proxy host.**

  _Resolved (Q18, revised 2026-10-22 at the spec owner's request):_ by the
  existing commands and the credential store, with no new subcommand and
  no new flag. A `serve-remote` marks the store it serves
  (`llm-proxy-store.json`, naming its vault device) and reports it in its
  registration (`vault_device`, `vault_fingerprint`). On that store, `ah
credentials add` and `import` of a Codex ChatGPT or Grok OIDC login take
  custody instead of sealing the login for sync. On a device of the same
  vault, `ah credentials push` (`--include-rotating`, or an account already
  opted into sync) hands such a login over instead of sealing it under the
  UMK: it retires the device's copies and uploads a handover object sealed
  to the proxy host's device key with the vault's existing X25519 recipient
  wrapping, plus a tombstone; `ah credentials pull` on the proxy host takes
  custody of it. The retired copies are removed with the existing `ah
credentials remove`. Moving custody to another proxy host is the same
  `push` on the current holder once the new host's proxy has registered.
  `ah credentials add` on the proxy host is the recommended path, because a
  fresh login has no other holder
  ([§ How a login reaches the proxy host](#how-a-login-reaches-the-proxy-host)).

  _Rationale._ The first resolution introduced `ah credentials hold
<ACCOUNT> [--on <DEVICE_ID>]`, arguing that custody is a separate act on
  an existing account. Custody is in fact decided by where a login lives:
  a rotating login stored on the proxy host is useful only when held there,
  and one uploaded for the fleet is useful only when it reaches that host.
  The commands that store and move logins already exist, and both ends of
  the move can be derived (the proxy knows its own store; the server already
  carries the proxy's registration to every device), so a second way to do
  the same thing, and a device id the operator must copy by hand, add
  nothing. The one piece that existing configuration cannot express, that a
  store serves a proxy, is recorded by the proxy itself (the store marker),
  and the registration gains the two fields devices need to address it.

- **What happens to the other copies.**

  _Resolved (Q19):_ they are **retired**, never silently deleted. An
  Agent-Harbor-owned copy (registry key file, managed agent home) is moved
  to a `retired` name and marked so it is never projected, refreshed, pushed
  or imported; the operator removes it with `ah credentials remove`. A copy
  in the agent's own native location (`~/.codex/auth.json`,
  `~/.grok/auth.json`) is moved aside only after the operator confirms each
  file on a terminal; without a terminal the command (`import` on the proxy
  host, `push` on a device) changes nothing, lists the files and exits
  non-zero. `codex logout` must not be used to retire a
  copy: it revokes the refresh token at the provider
  ([§ Retiring the other copies](#retiring-the-other-copies)).

- **What the device's agent sees.**

  _Resolved (Q20):_ a placeholder login in the agent's own format, with a
  far-future expiry so the agent never refreshes proactively, and a
  placeholder refresh token that the proxy answers itself: the agent's token
  endpoint host (`auth.openai.com` for Codex, `auth.x.ai` for Grok) is
  intercepted by the remote proxy, and a refresh grant carrying the
  placeholder is answered with a new placeholder and never forwarded
  ([§ What the device's agent sees](#what-the-devices-agent-sees)).

  _Amended (2026-10-22, real-binary check):_ the Codex placeholder carries
  the held login's ChatGPT account id (in the descriptor's `account_id`),
  because Codex's workspace routing discovery fails for any account id the
  backend does not list for the held login; the placeholder is written under
  the agent's session home rather than the system temporary directory, so
  Codex keeps its helper commands.

- **Upstream `401` for a held login.**

  _Resolved (Q21):_ the proxy refreshes (or joins the refresh in flight) and
  passes the `401` to the agent, whose own recovery retries the request; the
  retry carries the new token. The proxy does not replay requests itself,
  because a streaming request body cannot be replayed.

- **Sync.**

  _Resolved (Q22):_ `ah credentials push` never seals a held login, with or
  without `--include-rotating`. Its vault object becomes a **holder
  tombstone** (no secret). `pull` never materializes a held login and retires
  local copies when it sees a tombstone. The Agent Harbor server records
  which accounts the proxy holds in the proxy's registration
  (`held_accounts`, matched within the proxy's own vault only), so a
  device that never pulled the tombstone is still refused ([§ Sync](#sync-of-held-logins)).

- **Failure diagnostics.**

  _Resolved (Q23):_ new codes in the existing style:
  `remote_proxy_held_credential_needs_login`,
  `remote_proxy_held_credential_reuse_detected`,
  `remote_proxy_held_credential_refresh_unavailable`,
  `remote_proxy_auth_host_refused`,
  `remote_proxy_device_refresh_token_refused` and
  `remote_proxy_ca_rotation_required`, plus `credential_held_by_llm_proxy`
  on the CLI. They surface in the HTTP body returned to the agent, in the
  capture-session refusal that fails a launch before the agent starts, in
  the proxy's log, in `ah credentials list` / `status` on the proxy host and
  in `ah servers proxy status` on devices
  ([§ Failure behaviour](#failure-behaviour-of-held-logins)).

- **The interrupted refresh.**

  _Resolved (Q24):_ when a restart finds a journal that says a refresh was
  sent but no answer was recorded, the proxy retries once with the stored
  refresh token before serving the account. If the provider processed the
  lost request, the stored token is already retired and the retry fails, but
  the new token was lost with the crash and cannot be recovered any other
  way, so the retry costs nothing that was not already lost. A transient
  failure after the request was written (timeout, reset, `5xx`) is the same
  ambiguity and takes the same path; a rejection of that retry is reported
  as `needs_login` (`interrupted_refresh`), never as reuse.

- **Local use of a held login on the proxy host.**

  _Resolved (Q25):_ refused (`credential_held_by_llm_proxy`). A held login
  is never projected into an AH-managed agent home, because the agent there
  would refresh it too. Sessions on the proxy host use the proxy like any
  device (`[llm-proxy] url` pointing at it).

- **CA name constraints after an upgrade.**

  _Resolved (Q26):_ the auth hosts join the intercepted set, so they join
  the CA's name constraints. A proxy whose current CA predates that keeps
  serving everything else and refuses a capture session for a held Codex or
  Grok account with `remote_proxy_ca_rotation_required` until the operator
  runs `serve-remote rotate-ca`. Such a CA routes neither auth host, and a
  `CONNECT` to one is refused with the same code.

  _Amended (Q32, 2026-10-22):_ the check is per host.
  `oauth2.googleapis.com` and the identity host `www.googleapis.com` joined
  the set after `auth.openai.com` and `auth.x.ai`, so a CA rotated for Q26
  permits the first two and not these. Each such host the CA permits is
  routed, each one it does not is refused (`CONNECT` and capture session
  alike) with `remote_proxy_ca_rotation_required`, and a capture session is
  refused only when its placeholder needs a host the CA does not permit: a
  held Codex or grok account keeps working under a Q26 CA, and an agy Google
  account needs the rotation.

- **Grok placeholder shape.**

  _Resolved (Q27), confirmed by the real-binary test:_ grok 1.0.52 refuses
  an entry without `user_id` (serde "missing field `user_id`", then "Not
  signed in") and needs no other principal field (`principal_type`,
  `principal_id`, `team_id`). It sends `user_id` nowhere, so the placeholder
  carries `user_id` `ah-proxy-managed` rather than the held login's
  principal, and still no `email` or name.

- **Which device token a launch uses.** A fleet deployment found that
  `ah servers proxy register` issued a token that no launch read: launches
  issued and cached their own, so every device held two tokens and revoking
  the registered one changed nothing.

  _Resolved (Q28, 2026-10-22):_ one token per device and vouching server, in
  the device token store that launches already used
  ([§ Device authentication](#device-authentication)). `register` (for this
  device, without `--output`) writes the token there instead of printing it,
  and revokes the token it replaces; `--output` and `--device-id` of another
  device keep their behaviour (a file, or a value printed once, for use
  elsewhere). A launch with an empty store registers the device itself; an
  expired token is renewed; a token the proxy refuses fails the launch with a
  diagnostic and is never replaced automatically (previously exactly one
  replacement was issued), so revoking a token stops the device until it
  registers again. Without `--server`, `ah servers proxy` uses
  `llm-proxy.server` when it is set (the server launches use), else the
  server `ah login` resolves. No flag is added.

- **Device tokens over plain HTTP.** The issue response carries the token, so
  a hub reached at `http://` over a network puts it on the wire in clear text.

  _Resolved (Q29, 2026-10-22):_ refused on both sides unless the operator
  allows it ([§ Device authentication](#device-authentication)): `ah` will not
  request a device or service token from a non-loopback `http://` server, and
  the server will not issue one over plain HTTP to a non-loopback peer. The
  setting is a configuration key, not a flag, and the same key on both
  sides: `llm-proxy.allow-plain-http` (device configuration; server TOML).
  _Rationale._ The server has no TLS listener of its own, so "not TLS" on the
  server means "a non-loopback peer, or a same-host front end that says the
  client used `http`". Introspection is not refused by the server: the token
  is in the request, so a refusal would come after it crossed; the proxy's
  client already refuses a non-loopback `http://` server.

- **A proxy with several public names.** `serve-remote` accepts several
  `--public-name` values, but devices refused any CA permitting more than the
  proxy URL's host, or permitting an IP address, so a proxy reachable under a
  LAN name and an overlay name could not be used.

  _Resolved (Q30, 2026-10-22):_ a device accepts a CA whose extra permitted
  names are the public names the server's report declares, provided the URL
  host is among the permitted names, every IP subtree is a single declared
  address and no extra DNS subtree has fewer than two labels (except
  `localhost`); an unconstrained CA is still refused
  ([§ Certificate distribution](#certificate-distribution), with the
  rationale). The auth hosts and LLM hosts stay permitted as intercepted
  hosts.

- **Agents the proxy cannot serve.** With `[llm-proxy] url` set fleet-wide,
  every agent the proxy has no account for failed its launch, so remote mode
  could not be enabled for a fleet that also runs such agents.

  _Resolved (Q31, 2026-10-22):_ remote mode is scoped per agent by two keys
  of `[llm-proxy]` (the configuration has no per-agent section):
  `direct-agents`, agents that always launch directly, and
  `unserved-agents = "direct"`, which turns the proxy's
  `remote_proxy_no_account` answer (no `--account` named, no default account
  for the agent on the proxy host) into a direct launch. Both print a line
  on stderr naming the agent and the reason. No other refusal falls back:
  the refusals that say something is broken (token, CA, reachability,
  an account the proxy has but cannot present, a named account it lacks,
  `remote_proxy_ca_rotation_required`) still fail the launch
  ([§ Which agents remote mode applies to](#which-agents-remote-mode-applies-to-decision-q31)).
  No flag is added.

- **agy's Google login through the proxy.** The proxy refused agy's Google
  OAuth login as rotating because it carries a refresh token, although
  Google refresh tokens do not rotate (the rule `c7326da697` applied to
  `push`).

  _Resolved (Q32, 2026-10-22):_ the proxy serves an agy `consumer` login
  from its registry **without custody** (no holder record): copies of a
  non-rotating login do not invalidate each other, so single-holder
  ownership protects nothing here. The proxy refreshes the access token
  itself at `oauth2.googleapis.com/token` with agy's own client and grant
  shape (observed); the client id is public and documented while the client
  **secret is never hard-coded** — it is recorded with the login
  (`google_oauth_client`) by `ah credentials add`/`import`, scanned from the
  installed agy binary, with `remote_proxy_google_login_needs_login`
  (`oauth_client_unavailable`) when none is available. The proxy keeps the
  refreshed token in memory and injects it on agy's
  Cloud Code hosts. The device's agy runs with a placeholder login in a
  session-scoped home (agy 1.4.5 reads its login from `$HOME` regardless of
  `GEMINI_DIR`) with the keyring markers fresh, and `oauth2.googleapis.com`
  is intercepted as an auth host so agy's own refresh of the placeholder is
  answered by the proxy and never reaches Google. `www.googleapis.com` is
  intercepted for agy's user-info lookup only (agy will not start without
  it; every other path there is refused). The CA rule of Q26 becomes per
  host, for the auth hosts and the identity host
  ([§ Google OAuth logins (agy)](#-google-oauth-logins-agy)).

## Key Integration Tests

Implemented (the processes run on separate `127.0.0.1` ports rather than in
separate network namespaces, decision Q16):

- A device with a valid token runs an agent against a simulated provider
  through a remote proxy. The provider sees the real credential, and the
  agent's process environment contains only the placeholder
  (`e2e_remote_proxy_injects_server_credential_and_rejects_unauthenticated`,
  `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`;
  `device_relay_keeps_token_out_of_child_env_argv_and_files`,
  `crates/llm-api-proxy/tests/device_relay.rs`).
- A request without a token, or with a revoked one, is rejected before any
  upstream connection (the same e2e test;
  `e2e_remote_proxy_revoked_device_token_rejected_before_upstream_connection`;
  `serve_remote_rejects_missing_and_unknown_token_before_upstream_connection`).
- A tampered certificate (fingerprint mismatch) fails the launch. A rotated CA
  is picked up on the next launch
  (`remote_proxy_ca_fetch_fails_closed_on_fingerprint_mismatch`, the wrong-pin
  phase of the first e2e test, `e2e_remote_proxy_rotated_ca_picked_up_on_next_launch`).
- A certificate for a host outside the name constraints, signed by the proxy CA, is
  rejected by the agent's TLS stack
  (`remote_proxy_ca_out_of_scope_leaf_rejected_by_agent_tls_stacks`,
  `crates/llm-api-proxy/tests/remote_proxy_ca.rs`: rustls, curl and Node.js).
- An unreachable proxy fails the launch with no direct provider request
  (`e2e_remote_proxy_unreachable_fails_launch_without_fallback`), and a
  recorded launch records the proxy and its capture session in the AHR
  session metadata
  (`e2e_remote_proxy_recorded_launch_records_and_joins_capture_session`).
- The default sandboxed launch (`ah claude` in the Linux namespace sandbox)
  routes the agent through the remote proxy, with the relay inside the
  sandbox (`e2e_remote_proxy_works_under_default_linux_sandbox`), and
  `--account` selects an account that exists only on the proxy host while an
  account the proxy does not have fails the launch before the agent starts
  (`e2e_remote_proxy_account_resolved_on_proxy_host`).
- A launch after `ah servers proxy register` uses exactly the registered
  token and mints none; revoking it fails every later launch with a
  diagnostic naming the token and `register`, again without minting; a
  second `register` replaces and revokes the stored token (Q28:
  `e2e_remote_proxy_launch_uses_registered_token_and_revocation_holds`;
  `remote_proxy_launch_uses_registered_device_token`,
  `remote_proxy_token_store_is_owner_only_and_revocation_holds`,
  `crates/ah-cli/tests/remote_proxy_client.rs`).
- A proxy token is refused over plain HTTP to a non-loopback server on the
  device and on the server, and issued when `llm-proxy.allow-plain-http`
  allows it on both; loopback HTTP and `https://` are unaffected (Q29:
  `remote_proxy_token_refused_over_plain_http_to_non_loopback_server`,
  `remote_proxy_token_channel_decision`;
  `llm_proxy_token_issue_refused_over_plain_http_from_another_host`,
  `crates/ah-rest-server/tests/llm_proxy_tokens.rs`).
- A CA with several public names (two DNS names; a DNS name and addresses)
  is accepted when the URL host is one of them and the server's report
  declares the others, and refused when the URL host is not permitted, a
  name is undeclared, an IP subtree is a subnet, an extra name has one
  label, or the CA is unconstrained (Q30:
  `proxy_ca_with_several_public_names`,
  `crates/llm-api-proxy/src/remote/ca.rs`;
  `remote_proxy_ca_with_several_public_names_is_accepted`,
  `remote_proxy_ca_with_several_public_names_refusals`).
- With remote mode on fleet-wide, an agent in `llm-proxy.direct-agents`
  launches directly with its own login and the stderr line, opening no
  capture session; with `llm-proxy.unserved-agents = "direct"` an agent the
  proxy has no account for launches directly with the line naming
  `remote_proxy_no_account`, a servable agent still goes through the proxy,
  and a revoked token still fails the launch (Q31:
  `e2e_remote_proxy_scopes_agents_and_falls_back_only_for_unserved_agents`,
  `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`; the classification of every
  refusal code: `only_an_unserved_agent_falls_back`).
- agy's Google login is served through the proxy and refreshed there; agy's
  own refresh never reaches Google (Q32, § Google OAuth logins (agy),
  Verification).
