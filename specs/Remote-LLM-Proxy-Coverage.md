# Remote LLM Proxy: Coverage

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: which agents and launch paths the proxy serves, measured against
> [RLP-AREQ1](Remote-LLM-Proxy.md#rlp-areq1-every-agent-ah-launches-is-covered).
>
> **Status:** audit of the code as of decisions Q1-Q38 (2026-10-23).
> Requirement ([RLP-AREQ1](Remote-LLM-Proxy.md#rlp-areq1-every-agent-ah-launches-is-covered)): credential
> management, account selection and rollover work for **every** provider and
> agent that `ah` launches. Every case the remote
> proxy cannot serve is a **gap**, listed in [§ Gaps](#gaps). Account
> selection and rollover through the proxy (G1) and sessions under a
> repository LLM policy (G12) are closed; no agent row is complete yet,
> because each still has an open credential, platform or account gap.

Every cell below is read from the code and tests named in its evidence
column ([§ Evidence](#evidence)). "Untested on macOS" means no refusal in the
code and no test that runs there: every remote-mode launch test is
`#![cfg(target_os = "linux")]` (E6, E7).

## Columns

- **Provider hosts:** the hosts the proxy intercepts for the agent and
  presents a credential to (E1). A `HermeticTestOnly` host is not routed in
  production, so the device relay tunnels it directly.
- **Credential kinds:** ✓ served, ✗ refused (with the refusal code), for API
  key, subscription OAuth, rotating OAuth and Google login.
- **Routed:** whether a launch in remote mode reaches the provider through
  the proxy with a proxy-host credential. "Partial" means some kinds only.
- **Single-holder login:** whether the agent's own subscription login can be
  kept on the proxy host alone ([single-holder ownership](Remote-LLM-Proxy-Held-Logins.md),
  [Google OAuth logins](Remote-LLM-Proxy-Google-Logins.md)), so devices hold only a placeholder.
- **Linux / macOS:** the device's platform.
- **Selection and rollover:** whether multi-account selection and account
  rollover apply through the proxy.

## Agents

| Agent                                                         | Provider hosts                                                                                                                                                                 | Credential kinds                                                                                                                                                             | Routed            | Single-holder login                                                                   | Linux                                               | macOS                                                                                                       | Selection and rollover | Evidence               |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------- | ------------------------------------------------------------------------------------- | --------------------------------------------------- | ----------------------------------------------------------------------------------------------------------- | ---------------------- | ---------------------- |
| `claude`                                                      | `api.anthropic.com`                                                                                                                                                            | API key ✓; minted setup token (subscription, non-rotating) ✓; interactive subscription OAuth (rotating) ✗ `remote_proxy_rotating_credential_unsupported`                     | Partial           | No: holding is not defined for Claude Code's OAuth login                              | Yes, with a probe agent standing in for Claude Code | Untested on macOS; not refused; Node trust (`NODE_EXTRA_CA_CERTS`)                                          | Yes (Q33-Q37)          | E1 E3 E4 E5 E6 E13 E17 |
| `codex`                                                       | `api.openai.com`, `chatgpt.com`; token host `auth.openai.com`                                                                                                                  | API key ✓; ChatGPT login (rotating) ✓ when the proxy host holds it, ✗ `remote_proxy_rotating_credential_unsupported` otherwise                                               | Yes               | Yes                                                                                   | Yes, real Codex CLI                                 | Untested on macOS; not refused; `CODEX_CA_CERTIFICATE` and the augmented bundle                             | Yes (Q33-Q37)          | E3 E7 E8 E13 E17       |
| `agy`                                                         | `cloudcode-pa`, `daily-cloudcode-pa`, `businessaicode` (`.googleapis.com`); session-scoped `oauth2.googleapis.com`, `www.googleapis.com`; `antigravity-unleash.goog` tunnelled | Google login (`consumer`) ✓, refreshed by the proxy; `gcp` login ✗ `remote_proxy_unsupported_credential`; agy has no API-key mode                                            | Yes on Linux      | Not needed: the refresh token does not rotate, so the login is served without custody | Yes, real agy 1.4.5                                 | 🚧 Served once installation trusts the CA (RLP-AREQ2); refused naming `ah health fix-proxy-trust` otherwise | Yes (Q33-Q37)          | E7 E9 E10 E17          |
| `grok`                                                        | `api.x.ai`, `cli-chat-proxy.grok.com`; token host `auth.x.ai`                                                                                                                  | xAI API key ✓; `grok login` OIDC (rotating) ✓ when held, ✗ otherwise                                                                                                         | Yes               | Yes                                                                                   | Yes, real grok CLI                                  | Untested on macOS; not refused; Rust/native, `SSL_CERT_FILE`/`CURL_CA_BUNDLE` only                          | Yes (Q33-Q37)          | E3 E7 E8 E13 E17       |
| `opencode`                                                    | `opencode.ai`, `api.openai.com`, `api.anthropic.com` intercepted                                                                                                               | None: the registry refuses OpenCode accounts and `ah credentials` has no OpenCode kind, so `remote_proxy_no_account`; `opencode.ai` answers `remote_proxy_no_injection_rule` | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                                          | No accounts            | E1 E2 E11 E18          |
| `amp`                                                         | `ampcode.com` is `HermeticTestOnly`: not intercepted                                                                                                                           | None: no registry or import path (`AMP_API_KEY` is only scrubbed and replaced by the placeholder); `remote_proxy_no_account`                                                 | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                                          | No accounts            | E1 E2 E18              |
| `cursor-cli`                                                  | `api2.cursor.sh`                                                                                                                                                               | Cursor login (access token with `refreshToken`) ✗ `remote_proxy_rotating_credential_unsupported`; an account storing only an API key is mapped, untested                     | Partial, untested | No: holding is not defined for Cursor's login                                         | Untested                                            | Untested                                                                                                    | Yes (Q33-Q37)          | E1 E3 E12 E13          |
| `gemini`                                                      | `generativelanguage.googleapis.com`; `cloudcode-pa.googleapis.com` is intercepted with no Gemini rule                                                                          | API key ✓; Google login ✗ `remote_proxy_rotating_credential_unsupported` (the guard sees its refresh token; no placeholder shape)                                            | Partial           | No: Gemini CLI's Google login is not served                                           | API key at the proxy only; no launch test           | Untested                                                                                                    | Yes (Q33-Q37)          | E1 E3 E8 E9 E11        |
| `goose`                                                       | `api.openai.com`                                                                                                                                                               | None: no registry or import path; `remote_proxy_no_account`                                                                                                                  | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                                          | No accounts            | E1 E2 E18              |
| `qwen`                                                        | `api.openai.com`; its DashScope hosts are `HermeticTestOnly`: not intercepted                                                                                                  | None: no registry or import path; `remote_proxy_no_account`                                                                                                                  | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                                          | No accounts            | E1 E2 E18              |
| `copilot`                                                     | `api.githubcopilot.com` is `HermeticTestOnly`: not intercepted (Copilot's `api.openai.com` entry is test-only too)                                                             | None: the registry holds no Copilot accounts (vault objects only); `remote_proxy_no_account`                                                                                 | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                                          | No accounts            | E1 E2 E18              |
| `cursor` (GUI)                                                | `api2.cursor.sh`                                                                                                                                                               | None in practice: `ah credentials add`/`import cursor` store `cursor-cli` accounts, and the proxy matches an account's agent exactly; `remote_proxy_no_account`              | No                | No                                                                                    | No: fails, or launches directly (Q31)               | No                                                                                                          | No accounts            | E1 E2 E3 E12           |
| `antigravity` (GUI)                                           | as `agy`                                                                                                                                                                       | None: not a registry agent; `remote_proxy_no_account`                                                                                                                        | No                | No                                                                                    | No                                                  | No                                                                                                          | No accounts            | E1 E2                  |
| `cloud-codex`, `cloud-copilot`, `cloud-cursor`, `cloud-jules` | none (browser automation)                                                                                                                                                      | Browser sessions; never reach the proxy                                                                                                                                      | **Refused**       | No                                                                                    | Refused                                             | Refused                                                                                                     | No                     | E10                    |

## Launch paths

| Launch path                                        | Behaviour in remote mode                                                                                                                                                                        | Evidence |
| -------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------- |
| ACP client (`--agent acp`)                         | **Refused**: it bridges to another agent whose provider traffic the relay cannot attribute                                                                                                      | E10      |
| Devcontainer executor                              | **Refused**: the guest starts the agent outside the device relay; no test. ☐ Planned: RLP-AREQ5 (G11)                                                                                           | E14      |
| VM executors                                       | **Refused**, as the devcontainer executor; no test. ☐ Planned: RLP-AREQ5 (G11)                                                                                                                  | E14      |
| Sessions under a repository LLM policy             | Served: the capture session carries the portable policy and the proxy host selects, switches and waits out within it; refused only when no proxy-host account satisfies it (RLP-AREQ6, Q35-Q36) | E15      |
| Native Windows devices                             | **Refused** for every agent: the device token reaches the relay on a Unix FIFO; no test                                                                                                         | E16      |
| Linux namespace sandbox (the default `ah <agent>`) | Served: the relay runs inside the sandbox, its egress allowlist admits the proxy                                                                                                                | E6       |
| Recorded launches                                  | Served: the recorder and the launch it records share one capture session (Q15)                                                                                                                  | E6       |

## `direct-agents` and `unserved-agents` are a stopgap

`llm-proxy.direct-agents` and `llm-proxy.unserved-agents = "direct"`
(decision Q31) close **no** gap in this table. They make a device usable
while a gap is open, by launching the agent **directly, with the device's
own login** and the local capture proxy. Such a launch has none of what the
remote proxy is for: the provider credential is on the device, it is not
shared across the fleet, and no proxy-side selection, rollover or custody
applies. An agent served only through either key counts as **not covered**
([RLP-AREQ1](Remote-LLM-Proxy.md#rlp-areq1-every-agent-ah-launches-is-covered)).
Each key stays until the gaps of the agents it is used for are closed.

## Gaps

Ordered by fleet use. The evidence for the order: the spec and its decisions
are built around Codex and grok (single-holder ownership, Q17-Q27), agy
(Q32) and Claude (the end-to-end launch tests); `claude`, `codex`, `goose`,
`grok`, `opencode` and `agy` are the per-agent `ah` launchers
(`LAUNCHING_COMMANDS` in `crates/ah-cli/src/common_agent_flags.rs`, described
in `specs/Auto-Daemonization.md`); the remote proxy
milestones mention OpenCode more than any other agent (its gateway's
injection rule); the operator names `amp` and `cursor-cli` next. The other agents follow.

- **G1. Account selection and rollover through the proxy (every agent).**
  ✓ Closed (decisions Q33-Q38,
  [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).
  The proxy host selects the account of an unnamed capture session with the
  scored policy over its own accounts (fleet-wide live load, the
  per-account cap, health back-off, the limits it observes), keeps it
  durably per AH session id across capture sessions, restarts, crash
  restore, `switch-os` and forks, and on a limit or credential fault waits
  out or switches per RAR5, re-binding the capture session and logging the
  switch against its id (E17). It applies to every agent the proxy has
  accounts for; the agents without accounts stay G5-G9.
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
  launch tests of `remote_llm_proxy_e2e.rs` on macOS. An agent that does
  not trust the CA per process is served through the CA trust that
  installation sets up (RLP-AREQ2,
  [Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)).
- **G4. `agy`: macOS** (Q11). 🚧 Implemented, macOS verification pending:
  the refusal is lifted, and a launch checks the system trust of the
  verified CA instead. Previously refused, because Go on macOS verifies with
  the system verifier and a launch never modifies the keychain (E10).
  _Fix direction (implemented):_ the CA trust that installation sets up
  on macOS (RLP-AREQ2), which Go's system verifier honours; the launch then
  checks that trust instead of refusing, and fails with a diagnostic naming
  `ah health fix-proxy-trust` when it is missing
  ([Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)).
  Listing agy in `direct-agents` on macOS keeps it usable meanwhile and
  leaves it not covered (RLP-AREQ1).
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
  (E14). Required by
  [RLP-AREQ5](Remote-LLM-Proxy.md#rlp-areq5-devcontainer-and-vm-guests-are-served-by-the-relay-on-the-host):
  the guest is served by the relay on the host, and no device token or
  real credential enters it. _Design, channels per executor and required
  tests:_ [Remote-LLM-Proxy-Launch.md § Devcontainer and VM guests](Remote-LLM-Proxy-Launch.md#-devcontainer-and-vm-guests).

- **G12. Sessions under a repository LLM policy.** ✓ Closed
  ([RLP-AREQ6](Remote-LLM-Proxy.md#rlp-areq6-sessions-under-a-repository-llm-policy-are-served-in-remote-mode),
  decisions Q35-Q36). The capture-session request carries the session's
  effective policy in portable form; the proxy host evaluates it against its
  own accounts and holds selection, runtime switching, wait-out and
  auxiliary calls to it, refusing with `disjoint-repository-llm-policy`
  only when no account of its own satisfies it (E15).
- **G13. Native Windows devices.** Missing: refused, untested (E16).
  _Fix direction:_ a Windows hand-off of the device token to the relay (an
  inherited handle or a named pipe with an owner-only ACL).
- **G14. `cloud-*` agents.** Refused: browser automation has no provider
  traffic on the device (E10). Not a proxy gap: their sessions belong to
  browser-profile management.

## Evidence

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
  (one account; `RegistryCredentialSource::select` chooses it, E17;
  `remote_proxy_no_account` when the agent has no active account;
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
- **E15** `agent::repo_llm_policy::resolve_launch_remote_policy` and the
  capture-session request of `agent::remote_llm_proxy` (device);
  `ah_credentials::remote_policy::PortableRepoLlmPolicy::evaluate` and
  `RegistryCredentialSource::select` (proxy); tests
  `a_governed_session_gets_only_permitted_accounts` and
  `a_named_account_wins_but_not_outside_the_policy`
  (`crates/llm-api-proxy/tests/remote_account_selection.rs`),
  `portable_policy_evaluates_like_the_local_resolver`.
- **E16** `agent::remote_llm_proxy::wrap_in_relay` (`#[cfg(not(unix))]`
  refusal). No test.
- **E17** `llm_api_proxy::remote::selection` (choice order, limit book),
  `RegistryCredentialSource::select`, the durable binding in
  `llm_api_proxy::remote::capture`, and `ConnectionInjection`'s replay
  decision; tests `twelve_sessions_spread_over_three_accounts_within_the_cap`,
  `a_session_keeps_its_account_across_requests_restart_and_continuations`,
  `a_limit_is_waited_out_or_switched_inside_the_policy`.
- **E18** Decision Q31: `open_capture_session`, `falls_back_when_unserved`;
  tests `e2e_remote_proxy_scopes_agents_and_falls_back_only_for_unserved_agents`
  and `only_an_unserved_agent_falls_back`.
