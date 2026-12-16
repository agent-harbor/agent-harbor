# Remote LLM Proxy: Coverage

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: which agents and launch paths the proxy serves, measured against
> [RLP-AREQ1](Remote-LLM-Proxy.md#rlp-areq1-every-agent-ah-launches-is-covered).
>
> **Status:** audit of the code as of decisions Q1-Q52 (2026-10-25). The design
> directions of G5 (OpenCode) and G6 (Amp) rest on research of the real binaries and
> OpenCode's source (E19, E20); G5 follows decision Q39 and is implemented (E21), and G6
> is implemented except for a verified Amp turn (E22). G2 (Claude Code's subscription
> login) follows decision Q40 and is closed on Linux (E23); G3 (macOS for Codex, grok
> and Claude Code) follows decision Q41 and awaits its run on a Mac (E24).
> Decision Q42 holds for every row: the proxy presents a credential only for the
> requests on its host's allowlist and refuses the rest, credential-minting and
> account endpoints among them, with `remote_proxy_path_refused` (E25). Q43
> (one Claude Code secure-storage directory per placeholder shape, so one macOS
> Keychain item) and Q44 (Claude Code's routing variables and `apiKeyHelper`)
> refine G2 and G3.
> G7's `cursor-cli` part follows decisions Q45 (Cursor API keys exchanged on the
> proxy host, the device's exchange answered locally) and Q46 (Cursor logins without
> custody) and is closed on Linux (E26); the Cursor GUI is refused in remote mode (Q47)
> and stays a gap.
> The fleet-deployment fixes Q49-Q52 apply to every row (E28-E31): the proxy host may
> hold its vault as a copied `umk.json` and still become the vault device custody
> needs, `push --include-rotating` never seals a rotating login for every device, a
> Google login (G8, agy) pushed from another device carries its OAuth client, and the
> Linux packages keep proxy CA keys in the Secret Service where one runs.
> G9 follows decisions Q53-Q57 ([Remote-LLM-Proxy-Goose-Qwen-Copilot.md](Remote-LLM-Proxy-Goose-Qwen-Copilot.md))
> and is closed on Linux for Goose's API-key providers and its held ChatGPT and SuperGrok
> logins, Qwen Code's API keys and Copilot CLI's GitHub tokens (E32); Goose's Gemini and
> Copilot providers are not served yet, and the Antigravity GUI is refused in remote mode
> (Q56) and stays a gap.
> An agy launched with its `--app_data_dir` (as the fleet launches it) reads the
> placeholder from that directory since Q58
> ([Remote-LLM-Proxy-Google-Logins.md § What the device's agy sees](Remote-LLM-Proxy-Google-Logins.md#what-the-devices-agy-sees), E33).
> G13 (native Windows devices) follows decision Q97 and is implemented, with its
> Windows-only tests compiled for Windows from Linux; it awaits its run on Windows (E36).
> Requirement ([RLP-AREQ1](Remote-LLM-Proxy.md#rlp-areq1-every-agent-ah-launches-is-covered)): credential
> management, account selection and rollover work for **every** provider and
> agent that `ah` launches. Every case the remote
> proxy cannot serve is a **gap**, listed in [§ Gaps](#gaps). Account
> selection and rollover through the proxy (G1) and sessions under a
> repository LLM policy (G12) are closed; no agent row is complete yet,
> because each still has an open credential, platform or account gap (macOS is
> untested or unverified for every agent).

Every cell below is read from the code and tests named in its evidence
column ([§ Evidence](#evidence)). "Untested on macOS" means no refusal in the
code and no test that has run there: the remote-mode launch tests are
Linux-only (E6, E7), except the `e2e_macos_real_*` checks of G3 (E24),
which have not been run on a Mac yet.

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

| Agent                                                         | Provider hosts                                                                                                                                                                                                                                                                                               | Credential kinds                                                                                                                                                                                                                                                                                                                                                                                                                                                                  | Routed       | Single-holder login                                                                                                                                                                                             | Linux                                                                                                                                                                                                                   | macOS                                                                                                                                                                                 | Selection and rollover                                                               | Evidence                       |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------ | ------------------------------ |
| `claude`                                                      | `api.anthropic.com`; session-scoped token host `platform.claude.com`                                                                                                                                                                                                                                         | API key ✓; minted setup token (subscription, static) ✓; claude.ai subscription login (`claudeAiOauth`, rotating) ✓ when the proxy host holds it (Q40), ✗ `remote_proxy_rotating_credential_unsupported` otherwise                                                                                                                                                                                                                                                                 | Yes          | Yes: the claude.ai login is held on the proxy host; the device's Claude Code runs on a placeholder `.credentials.json` (`CLAUDE_SECURESTORAGE_CONFIG_DIR`); custody is refused on a macOS proxy host (Keychain) | Yes, real Claude Code 2.1.300 (held login with a forced `401` and a near-expiry placeholder; API key; setup token)                                                                                                      | 🚧 Per-process trust (`NODE_EXTRA_CA_CERTS`, Bun; Q41); `e2e_macos_real_claude_code_*` written, not yet run on a Mac                                                                  | Yes (Q33-Q37)                                                                        | E1 E3 E4 E5 E6 E13 E17 E23 E24 |
| `codex`                                                       | `api.openai.com`, `chatgpt.com`; token host `auth.openai.com`                                                                                                                                                                                                                                                | API key ✓; ChatGPT login (rotating) ✓ when the proxy host holds it, ✗ `remote_proxy_rotating_credential_unsupported` otherwise                                                                                                                                                                                                                                                                                                                                                    | Yes          | Yes                                                                                                                                                                                                             | Yes, real Codex CLI                                                                                                                                                                                                     | 🚧 Per-process trust (`CODEX_CA_CERTIFICATE` added to the native roots; Q41); `e2e_macos_real_codex_cli_*` written, not yet run on a Mac                                              | Yes (Q33-Q37)                                                                        | E3 E7 E8 E13 E17 E24           |
| `agy`                                                         | `cloudcode-pa`, `daily-cloudcode-pa`, `businessaicode` (`.googleapis.com`, Remote Control RPCs included); `aicode.googleapis.com` (Remote Agents, gRPC over HTTP/2; RLP-AREQ9, needs a CA rotated since); session-scoped `oauth2.googleapis.com`, `www.googleapis.com`; `antigravity-unleash.goog` tunnelled | Google login (`consumer`) ✓, refreshed by the proxy; `gcp` login ✗ `remote_proxy_unsupported_credential`; agy has no API-key mode                                                                                                                                                                                                                                                                                                                                                 | Yes on Linux | Not needed: the refresh token does not rotate, so the login is served without custody                                                                                                                           | Yes, real agy 1.4.5, 1.4.7                                                                                                                                                                                              | 🚧 Served once installation trusts the CA (RLP-AREQ2); refused naming `ah health fix-proxy-trust` otherwise                                                                           | Yes (Q33-Q37)                                                                        | E7 E9 E10 E17 E33              |
| `grok`                                                        | `api.x.ai`, `cli-chat-proxy.grok.com`; token host `auth.x.ai`                                                                                                                                                                                                                                                | xAI API key ✓; `grok login` OIDC (rotating) ✓ when held, ✗ otherwise                                                                                                                                                                                                                                                                                                                                                                                                              | Yes          | Yes                                                                                                                                                                                                             | Yes, real grok CLI                                                                                                                                                                                                      | 🚧 Per-process trust (grok's own extra-CA loader: `GROK_EXTRA_CA_BUNDLE`, which the launch sets, and `SSL_CERT_FILE`; Q41); `e2e_macos_real_grok_cli_*` written, not yet run on a Mac | Yes (Q33-Q37)                                                                        | E3 E7 E8 E13 E17 E24           |
| `opencode`                                                    | `opencode.ai` (Zen `/zen/v1`, Go `/zen/go/v1`), `api.openai.com`, `api.anthropic.com`, `chatgpt.com`, `api.x.ai`; session-scoped `api.githubcopilot.com`; token hosts `auth.openai.com`, `auth.x.ai`                                                                                                         | Zen and Go keys ✓ (in whichever of `Authorization: Bearer`, `x-api-key`, `x-goog-api-key` the request carries); OpenAI, Anthropic, Google API keys ✓; ChatGPT login (rotating) ✓ as a held Codex login, SuperGrok login (rotating) ✓ as a held grok login (Q39), ✗ `remote_proxy_rotating_credential_unsupported` when not held; Copilot `gho_` token (static) ✓ without custody, a GitHub Enterprise login is not imported; the Console login stays on the device (no inference) | Yes          | Yes: the ChatGPT and SuperGrok logins join the Codex and grok families (Q39)                                                                                                                                    | Yes, real OpenCode 1.19.0 (held ChatGPT login with a forced refresh; Zen key)                                                                                                                                           | Untested on macOS; not refused; Bun honours `NODE_EXTRA_CA_CERTS`                                                                                                                     | Yes (Q33-Q37; load and limits per account across `codex`/`grok` and `opencode`, Q39) | E1 E2 E3 E7 E11 E19 E21        |
| `amp`                                                         | session-scoped `ampcode.com` (HTTP API, `Authorization: Bearer`); session-scoped token host `authapi.ampcode.com` (WorkOS); the thread gateway WebSocket on `ampcode.com` (`/actors/gateway/...`, through the proxy, unverified); `static.ampcode.com` is not intercepted (E20, E22)                         | Amp API key (`sgamp_…`, static) ✓; Amp OAuth login (WorkOS, rotating) ✓ when the proxy host holds it, ✗ `remote_proxy_rotating_credential_unsupported` otherwise; ChatGPT, SuperGrok, Claude and Cursor subscriptions ride on the Amp account (linked on Amp's servers, E20); the device runs with the placeholder `AMP_API_KEY`                                                                                                                                                  | Yes          | Yes: the OAuth login is held on the proxy host; `import amp` retires that server's entries of `secrets.json`                                                                                                    | Yes, real Amp 0.0.1792022479-ge66e24 (API key; held OAuth login): its HTTP API requests carry the proxy host's credential up to the thread gateway WebSocket; no turn completes (the thread actor is not simulated, G6) | Untested on macOS; not refused; Bun honours `NODE_EXTRA_CA_CERTS`                                                                                                                     | Yes (Q33-Q37)                                                                        | E1 E2 E20 E22                  |
| `cursor-cli`                                                  | `api2.cursor.sh` (API-key exchange answered by the proxy for the device; `api3.cursor.sh`, `repo42.cursor.sh` not intercepted)                                                                                                                                                                               | Cursor user API key (static) ✓, exchanged for its access token on the proxy host (Q45); Cursor login ✓ without custody, its access token presented until it expires, then `remote_proxy_cursor_login_expired`, its refresh token never presented (Q46); the device runs with the placeholder key in the in-memory store and its exchange of it is answered by the proxy                                                                                                           | Yes          | Not needed: the API key is static, and a login is never refreshed (Q46)                                                                                                                                         | Yes, real `cursor-agent` 2026.10.14 and 2026.09.28 (API key; login), turn over HTTP/1.1 (Q45)                                                                                                                           | Untested on macOS; not refused; Node honours `NODE_EXTRA_CA_CERTS`, and the in-memory store keeps the Keychain untouched                                                              | Yes (Q33-Q37)                                                                        | E1 E3 E12 E13 E25 E26          |
| `gemini`                                                      | `generativelanguage.googleapis.com` (API key); `cloudcode-pa.googleapis.com` (Code Assist, Google login); session-scoped `oauth2.googleapis.com`, `www.googleapis.com` for a Google-login session; `play.googleapis.com` (telemetry) tunnelled                                                               | API key ✓, presented in `x-goog-api-key` on the Gemini API only; Google login (`oauth-personal`, `oauth_creds.json`) ✓, refreshed by the proxy with the client recorded from the installed Gemini CLI (Q48); a credential file of another `type` ✗ `remote_proxy_unsupported_credential`; Vertex AI and Cloud Shell credentials are not served (their variables are removed)                                                                                                      | Yes          | Not needed: the refresh token does not rotate, so the login is served without custody; the device runs on a placeholder `oauth_creds.json` in a session-scoped home                                             | Yes, real Gemini CLI 0.64.0 and 0.40.1 (Google login, with a forced refresh of the placeholder; API key)                                                                                                                | Untested on macOS; not refused; Node honours `NODE_EXTRA_CA_CERTS`                                                                                                                    | Yes (Q33-Q37)                                                                        | E1 E3 E7 E8 E9 E11 E27         |
| `goose`                                                       | `api.openai.com`, `api.anthropic.com`, `generativelanguage.googleapis.com`, `api.x.ai`, `chatgpt.com`; session-scoped `openrouter.ai`; token hosts `auth.openai.com`, `auth.x.ai`                                                                                                                            | API keys of Goose's `openai`, `anthropic`, `google`, `xai` and `openrouter` providers ✓ (Q53), each presented on its provider's host only; Goose's ChatGPT (`chatgpt_codex`) and SuperGrok (`xai_oauth`) logins (rotating) ✓ as held Codex and grok logins (Q57), served only when the proxy host holds them; `gemini_oauth`, `github_copilot`, Databricks, Vertex AI and self-hosted endpoints are not stored                                                                    | Yes          | Yes: Goose's ChatGPT and SuperGrok logins join the Codex and grok families (Q57); `import goose` on the proxy host retires Goose's `tokens.json`                                                                | Yes, real Goose 1.50.1 (OpenAI key; Anthropic key; held ChatGPT login with a forced placeholder refresh)                                                                                                                | Untested on macOS; not refused; `GOOSE_CA_CERT_PATH` is set to the CA                                                                                                                 | Yes (Q33-Q37); a provider-restricting repository policy refuses Goose accounts       | E1 E2 E32                      |
| `qwen`                                                        | session-scoped `dashscope.aliyuncs.com`, `dashscope-intl.aliyuncs.com`, `dashscope-us.aliyuncs.com`, `coding.dashscope.aliyuncs.com`, `coding-intl.dashscope.aliyuncs.com`; `api.openai.com`                                                                                                                 | API keys of six endpoints ✓ (Q54), each presented on its endpoint's host only; another endpoint ✗ `remote_proxy_unsupported_credential`; Qwen OAuth not stored (discontinued upstream on 2026-04-15, refused by Qwen Code itself)                                                                                                                                                                                                                                                 | Yes          | Not needed: API keys are static                                                                                                                                                                                 | Yes, real Qwen Code 0.23.4 (DashScope key)                                                                                                                                                                              | Untested on macOS; not refused; Node honours `NODE_EXTRA_CA_CERTS`                                                                                                                    | Yes (Q33-Q37); a provider-restricting repository policy refuses Qwen accounts        | E1 E2 E32                      |
| `copilot`                                                     | session-scoped `api.githubcopilot.com`                                                                                                                                                                                                                                                                       | GitHub token (`gho_`, `github_pat_`, static) ✓ (Q55), presented on `api.githubcopilot.com` only, the GitHub MCP server refused; `ghp_` and `ghu_` ✗ `remote_proxy_unsupported_credential`; a keychain login is stored with `add copilot`; GitHub Enterprise not served                                                                                                                                                                                                            | Yes          | Not needed: the tokens served are static                                                                                                                                                                        | Yes, real Copilot CLI 1.0.40                                                                                                                                                                                            | Untested on macOS; not refused; Copilot adds `NODE_EXTRA_CA_CERTS` to its CAs                                                                                                         | Yes (Q33-Q37)                                                                        | E1 E2 E32                      |
| `cursor` (GUI)                                                | `api2.cursor.sh` (never reached through the proxy)                                                                                                                                                                                                                                                           | Refused in remote mode (Q47): the running Cursor application owns the window's network, trust and login; `direct-agents` launches it directly                                                                                                                                                                                                                                                                                                                                     | No (G7)      | No                                                                                                                                                                                                              | Refused, or launches directly (Q31)                                                                                                                                                                                     | Refused                                                                                                                                                                               | No: GUI sessions share no `cursor-cli` account                                       | E10 E26                        |
| `antigravity` (GUI)                                           | as `agy` (never reached through the proxy)                                                                                                                                                                                                                                                                   | Refused in remote mode (Q56): the launch attaches to the running Antigravity application, whose language server holds the login, network and trust; `agy` serves the same login; `direct-agents` launches the GUI directly                                                                                                                                                                                                                                                        | No (G9)      | No                                                                                                                                                                                                              | Refused, or launches directly (Q31)                                                                                                                                                                                     | Refused                                                                                                                                                                               | No                                                                                   | E10 E32                        |
| `cloud-codex`, `cloud-copilot`, `cloud-cursor`, `cloud-jules` | none (browser automation)                                                                                                                                                                                                                                                                                    | Browser sessions; never reach the proxy                                                                                                                                                                                                                                                                                                                                                                                                                                           | **Refused**  | No                                                                                                                                                                                                              | Refused                                                                                                                                                                                                                 | Refused                                                                                                                                                                               | No                                                                                   | E10                            |

## Launch paths

| Launch path                                        | Behaviour in remote mode                                                                                                                                                                                                                   | Evidence |
| -------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------- |
| ACP client (`--agent acp`)                         | Served on Linux as the agent `--acp-agent-cmd` bridges to (Claude Code, Codex, OpenCode, grok; Q96): its capture session, account, placeholders and trust; other bridges and guests refused, naming the served set                         | E35      |
| Devcontainer executor                              | Served on the host's network (the default): a per-session guest relay on the host's loopback, the guest key in the guest's proxy URL, placeholders only (RLP-AREQ5, Q63-Q66); bridged networks refused; claude, codex, grok, opencode, amp | E14      |
| VM executors                                       | Served for a local QEMU guest (user-mode networking, `10.0.2.2`), as the devcontainer executor; Tart, remote and cloud VMs refused (no channel to the host's loopback)                                                                     | E14      |
| Sessions under a repository LLM policy             | Served: the capture session carries the portable policy and the proxy host selects, switches and waits out within it; refused only when no proxy-host account satisfies it (RLP-AREQ6, Q35-Q36)                                            | E15      |
| Native Windows devices                             | Implemented, not yet run on Windows (Q97): the token reaches the relay on an owner-only named pipe `ah` serves once; per-process trust; `agy` refused; no shim; sandbox refused without `--allow-network`                                  | E16, E36 |
| Linux namespace sandbox (the default `ah <agent>`) | Served: the relay runs inside the sandbox, its egress allowlist admits the proxy at the address `ah` resolved the proxy's host to on this host, for the proxy's port only (Q93); IPv4 only                                                 | E6, E34  |
| macOS Seatbelt sandbox (the default `ah <agent>`)  | **Refused** without `--allow-network`, naming it and `--no-sandbox` (G16); not yet run on a Mac                                                                                                                                            | E34      |
| Recorded launches                                  | Served: the recorder and the launch it records share one capture session (Q15)                                                                                                                                                             | E6       |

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
  accounts for, the G9 agents among them since Q53-Q57.
- **G2. `claude`: interactive subscription OAuth.** ✓ Closed on Linux
  (decision Q40, E23); macOS is G3. Before: Claude Code's own login rotates
  on refresh and holding was not defined for it, so it was refused (E4);
  only API keys and minted setup tokens were served (E5), and no test ran
  the real Claude Code through the proxy (E6). _Implemented_ as a held login
  ([Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions),
  Q40), on the research recorded there (Claude Code 2.1.300: JSON refresh
  grant to `platform.claude.com/v1/oauth/token` with its client id and the
  login's scopes, a single-use refresh token, refresh at `expiresAt` minus
  five minutes and after a `401`):
  - `HeldLoginShape::ClaudeAiOauth`: custody through `ah credentials add` /
    `import claude` on the proxy's store, which retires only the
    `claudeAiOauth` entry of Claude Code's `.credentials.json` (its MCP
    logins stay); refused on a macOS proxy host, where the login is in the
    Keychain, which Agent Harbor never modifies.
  - The device's Claude Code runs in subscription mode on a placeholder
    `claudeAiOauth` in `.credentials.json` of the
    `CLAUDE_SECURESTORAGE_CONFIG_DIR` of its placeholder shape (descriptor
    `claude-ai-oauth`: the login's scopes and plan; one directory per shape,
    so one macOS Keychain item, Q43); `CLAUDE_CODE_OAUTH_TOKEN` was rejected
    because Claude Code treats it as a setup token (no plan, no refresh, so
    no `401` recovery). The launch also removes the variables that would
    move Claude Code's login or its refresh, every remote Claude launch
    removes its provider, endpoint and transport variables, and a held-login
    launch disables a settings `apiKeyHelper` (Q44).
  - `platform.claude.com` is a session-scoped auth host and an optional CA
    host (Q26): the proxy answers the placeholder refresh with the login's
    `scope` and refuses everything else there.
  - Selection and rollover (Q33-Q37) apply unchanged; API keys and setup
    tokens are still served without custody, with the placeholder API key
    on the device.
- **G3. `codex`, `grok`, `claude`: macOS.** 🚧 Implemented, macOS
  verification pending (decision Q41, E24). Before: not refused, never run
  on macOS (E6, E7); grok's trust path on macOS was `SSL_CERT_FILE` only,
  which a Rust/native client need not honour (E13). The research of each
  agent's TLS stack (Q41) shows that all three trust the proxy's CA per
  process on macOS, so none needs the system trust that installation sets
  up (RLP-AREQ2): Claude Code (Bun) honours `NODE_EXTRA_CA_CERTS`, Codex
  adds `CODEX_CA_CERTIFICATE` to the native roots it reads with
  `rustls-native-certs`, and grok 1.0.52's own extra-CA loader adds
  `GROK_EXTRA_CA_BUNDLE` (which the remote-mode launch now sets to the
  verified CA) or `SSL_CERT_FILE` to its HTTP client. The real-binary
  checks of Codex, grok and Claude Code (held login, API key, setup token)
  have macOS counterparts, `e2e_macos_real_*` in
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`, which compile
  only on macOS and have not been run there yet. The macOS Claude checks
  never reach the login Keychain: Claude Code runs `security` from `PATH`,
  and the checks put a stand-in first there that answers every lookup "not
  found" and refuses every write, recording only the verb; each check
  fails if Claude Code attempted a Keychain write, and the held-login check
  also fails if Claude Code made no lookup through the stand-in (the
  isolation would then be unproven). `ah` reads no keyring there
  (`AH_DISABLE_KEYCHAIN_FALLBACK`). The held-login check forces no
  device-side refresh, which Claude Code would try to store in the
  Keychain. The gap closes when they pass on a Mac.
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
- **G5. `opencode`: no stored accounts.** ✓ Closed on Linux (E21);
  macOS is untested, as for Codex and grok (G3). Before: the registry
  refused OpenCode accounts and `ah credentials add`/`import` had no
  OpenCode kind (E2, E11), and `provider_headers::opencode_own_key` read
  `OPENCODE_API_KEY`, `api_key` or `apiKey` where OpenCode stores its key as
  `auth.json` `opencode.key` (Zen) or `opencode-go.key` (Go) (E19).
  _Implemented as designed below_, with these decisions of the
  implementation (E21):
  - `ah credentials add opencode` is refused (OpenCode's logins are made
    with `opencode auth login`); `import opencode` names the accounts
    `<name>-<kind>`. The rotating ChatGPT and SuperGrok logins are imported
    only on the proxy's credential store, which takes them into custody;
    elsewhere a second copy beside OpenCode's own would be revoked by reuse
    detection, so they are skipped with a note.
  - Custody retires only the entries it takes (`openai`, `xai`) from
    OpenCode's `auth.json`, which also holds OpenCode's other logins: the
    original is kept as `auth.json.retired-by-agent-harbor-<timestamp>` and
    the file is atomically rewritten without them (mode `0600`), after the
    per-file confirmation; without a terminal nothing changes. A Codex or
    grok import that finds the same login there retires the same way
    (`ah_credentials::custody::retire_entries`).
  - Every name is checked against the accounts of the other agents serving
    OpenCode sessions (`ah_credentials::held::family_name_conflict`): an
    `opencode` account and a held `codex` or `grok` login of one name would
    shadow each other, so such a name is refused before anything is written.
    The rotating logins are taken into custody before any static account is
    written, so a failed custody leaves no account of the import behind.
  - A capture session names its account by name only, so the accounts
    serving an OpenCode session are its own, then the held Codex logins,
    then the held grok logins, each name once
    (`ah_credentials::held::accounts_serving`). Live load is counted per
    account across the agents' sessions, and the limit book is keyed by the
    account's own agent.
  - Every OpenCode account sends the device a placeholder descriptor
    (`opencode-key`, naming the provider id OpenCode files the login under:
    `opencode`, `opencode-go`, `github-copilot`, or `openai`, `anthropic` or
    `google` for a provider API key), so the device's OpenCode runs with
    that provider's entry alone and its model policy knows the provider
    (decision Q106 of
    [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md#decisions));
    a provider-key account got no descriptor before 2026-11-02, so the
    device's OpenCode ran with the placeholder keys of every provider and an
    environment-keyed model choice. Every OpenCode placeholder
    reaches it in `OPENCODE_AUTH_CONTENT`, and a remote-mode launch removes
    an `OPENCODE_AUTH_CONTENT` the operator exported. A refresh OpenCode
    runs itself (on the stored `expires`, a year ahead) writes the
    placeholder answer to the `auth.json` of the home OpenCode runs in; it carries no
    secret, and `import opencode` never imports a placeholder.
  - `api.githubcopilot.com` is session-scoped
    (`REMOTE_PROXY_SESSION_SCOPED_HOSTS`): the relay forwards it only for a
    session whose placeholder is the Copilot login, so the `copilot` agent
    (G9) and other processes keep reaching it directly. It is an optional
    CA host, like the auth hosts (Q26): a CA from before it joined the
    intercepted set refuses a Copilot session with
    `remote_proxy_ca_rotation_required` until `serve-remote rotate-ca`.
  - The auth hosts already answered a placeholder refresh on any path, so
    OpenCode's SuperGrok refresh to `auth.x.ai/oauth2/token` without
    discovery needed no change.

  _Design direction_, one registry kind per login in OpenCode's
  `~/.local/share/opencode/auth.json` (E19):
  1. **Registry agent.** Add `Opencode` to `supports_credentials` and
     `credential_capable_variants`. Add an `opencode` `AgentKind` with
     `ah credentials import opencode`. The import reads `auth.json`, or
     `OPENCODE_AUTH_CONTENT` when set, and creates one account per entry
     it can serve.
  2. **Zen and Go keys** (`opencode`, `opencode-go`: `{type:"api",key}`):
     static, shareable, no custody. Normalize them to the
     `OpenCodeGateway` audience and record which gateway (`/zen/v1` or
     `/zen/go/v1`). Injection on `opencode.ai` replaces whichever header
     the request carries: `Authorization: Bearer` (`chat/completions`,
     `responses`), `x-api-key` (`messages`, Anthropic SDK) or
     `x-goog-api-key` (Gemini models).
  3. **ChatGPT login** (`openai`: `{type:"oauth",refresh,access,expires,accountId}`):
     rotating, with Codex's client id, token endpoint and reuse detection.
     It is a held login with **no new held-login machinery**. Import
     converts it to the Codex held shape: the holder's first refresh
     supplies the missing `id_token`, and OpenCode's local copy is retired
     as a Codex import's is. The device receives
     `PlaceholderDescriptor::CodexChatgpt` rendered in OpenCode's layout:
     `refresh` = `ah-proxy-managed`, a placeholder `access`, `expires` =
     now + `PLACEHOLDER_LIFETIME` in milliseconds (OpenCode refreshes on
     the stored `expires`, not the JWT `exp`), and `accountId`. Deliver it
     through `OPENCODE_AUTH_CONTENT`, so no file is written in the managed
     home. Add `chatgpt.com` (Prod) to OpenCode's `provider_model` and
     `auth.openai.com` as its session-scoped token host. Reuse Codex's
     `chatgpt.com` injection: `Authorization` plus `ChatGPT-Account-Id`
     (OpenCode sends that spelling; header names are case-insensitive).
     The held login is a provider-level family (decision Q39): one held
     ChatGPT account serves both `codex` and `opencode` sessions. The
     proxy's account-agent match, exact today (E3), treats the ChatGPT
     login kind as serving both agents, and importing an OpenCode login
     creates or joins that family. Rationale: one refresh family per
     login; a second family per subscription doubles the device-side
     retirement work and gains nothing, and selection and rollover count
     load and limits per account across both agents.
  4. **SuperGrok login** (`xai`: `{type:"oauth",refresh,access,expires}`):
     rotating, issued to the **grok CLI's client id** at `auth.x.ai`. It is
     held with the existing `HeldLoginShape::GrokOidc` refresh and, like
     the ChatGPT login, one held grok account serves both `grok` and
     `opencode` sessions (Q39). OpenCode's
     own refresh posts to `https://auth.x.ai/oauth2/token` directly, without
     discovery, so the proxy's `auth.x.ai` placeholder answer must cover
     that path. Route `api.x.ai` for OpenCode, which does not use
     `cli-chat-proxy.grok.com`.
  5. **GitHub Copilot** (`github-copilot`: a non-expiring `gho_` token
     with scope `read:user`, OpenCode's own OAuth app): static, served
     without custody. Route `api.githubcopilot.com` in production for
     OpenCode and inject `Authorization: Bearer`. The token is also a
     GitHub credential, so the proxy presents it only there.
  6. **Provider keys** (`openai`, `anthropic`, … `{type:"api",key}`): the
     existing provider audiences; `opencode_provider_key_info` already reads
     `openai.key`/`anthropic.key`.
  7. **Not served:** the OpenCode Console login (`opencode console login`,
     device grant, client `opencode-cli`, rotating, stored in
     `opencode.db`). It fetches organisation config, not inference, so it
     stays on the device. OpenCode has no Claude subscription login since
     1.3.0.
  8. **Tests:** a real-binary launch like
     `e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`
     for OpenCode on a held ChatGPT login and on a Zen key, and an
     injection test for each `opencode.ai` header shape.

- **G6. `amp`: no route and no accounts.** 🚧 Partially closed on Linux (E22):
  the credential path is implemented and verified with the real binary, but
  **Amp turn completion through the proxy is unverified: gateway WebSocket**
  (see the last bullet below). macOS is untested, as for the other agents
  (G3). Before: `ampcode.com` was not
  intercepted and Amp was not a registry agent (E1, E2). Amp's model calls
  are made by Amp's servers (thread actors), so every subscription Amp uses
  (Amp credits, and ChatGPT, SuperGrok, Claude or Cursor subscriptions
  linked on `ampcode.com`) rides on the **Amp account**. The proxy serves
  Amp by holding Amp's own credential; it never sees an OpenAI token (E20).
  _Design direction:_
  1. **Registry kind and import.** Add `amp` to the registry agents. Add
     `ah credentials add amp` for an Amp API key (`sgamp_user_…`,
     `sgamp_sa_…`; static, shareable, the recommended fleet credential).
     Add `ah credentials import amp`, which reads
     `~/.local/share/amp/secrets.json` (`apiKey@<server>`,
     `oauth-refresh-token@<server>`) and `accounts.json` for the server
     (`https://ampcode.com/` unless `AMP_URL`).
  2. **OAuth login: a held-login shape.** The login rotates: the WorkOS
     refresh at `authapi.ampcode.com/user_management/authenticate` answers
     a new refresh token each time. Add `HeldLoginShape::AmpWorkos { client_id, api_url }`,
     with both values taken from `GET ampcode.com/api/auth/oauth-config`
     at import. Its refresh is the form-encoded
     `grant_type=refresh_token&refresh_token=…&client_id=…`, and the access
     token's JWT `exp` is the refresh deadline. Add `authapi.ampcode.com` to
     `REMOTE_PROXY_AUTH_HOSTS`.
  3. **Placeholder.** The device's Amp runs with
     `AMP_API_KEY=<placeholder>`, which the launch already sets and which
     takes precedence over saved accounts. Amp then never refreshes on the
     device and needs no placeholder `secrets.json`. If a device-side
     refresh is ever observed, the proxy answers it on `authapi.ampcode.com`
     as it does for Codex and grok.
  4. **Routes** (`provider_model`): `ampcode.com` becomes `Production`,
     with injection of `Authorization: Bearer` on its HTTP API
     (`/api/internal`, `/api/thread-actors`, `/api/user-actor-credentials`,
     …). Forward `static.ampcode.com` with no credential. Tunnel the RivetKit
     gateway WebSocket without injection: the server returns its URL with a
     per-thread `wsToken` minted for the injected credential, so it carries
     no long-lived secret. Capture the gateway's production host before
     adding it. This needs no Rivet emulation, which the recording notes need
     only for hermetic replay.
  5. **Claude Code mode** runs the local Claude Code with Claude Code's own
     login, so it is served as `claude` (G2), not by this gap.
  6. **Tests:** a real-binary `amp -x` launch through the proxy on an API-key
     account and on a held OAuth login, against a simulated `ampcode.com`
     and `authapi.ampcode.com` (the fake server of E20 is the starting
     point).

  _Implemented as designed above_, with these decisions of the
  implementation (E22):
  - `ampcode.com` and `authapi.ampcode.com` are **session-scoped**
    (`REMOTE_PROXY_SESSION_SCOPED_HOSTS`) and optional CA hosts (Q26): only
    an `amp` session forwards them to the proxy (every Amp account carries
    the `amp` placeholder descriptor, `{"shape": "amp", "oauth": …}`, whose
    hosts the relay forwards), so an `amp` started from another agent's
    session keeps its own login, and a CA from before G6 refuses an Amp
    session with `remote_proxy_ca_rotation_required` until `serve-remote
rotate-ca`.
  - The device's Amp gets no placeholder file: the remote-mode placeholder
    in `AMP_API_KEY` outranks its saved accounts, so it never refreshes; an
    exported `AMP_API_KEY` is replaced and an exported `AMP_URL` removed (the
    proxy serves `ampcode.com` only). An Amp key or access token is
    presented on `ampcode.com` only (`ProviderKind::Amp`), never on
    `static.ampcode.com`; the thread gateway WebSocket is on `ampcode.com`
    as well (below), so its upgrade carries it too.
  - The WorkOS client id and API URL are the server's `oauth-config` answer
    at import, stored with the login; nothing is compiled in. The answer is
    fetched over TLS only, and its `apiURL` must be an `https` origin on the
    server's own host or a subdomain of it (production: `authapi.ampcode.com`
    under `ampcode.com`), checked again on every use of the stored login, so
    neither a tampered answer nor an edited login can send the refresh token
    to another host. Only accounts of the production server are presented
    on `ampcode.com`: a self-hosted server's key (`server_url` another
    server) is stored but never served. A self-hosted server's OAuth login
    is refused by `import amp` before anything is fetched or retired
    (review fix: custody would have retired Amp's working copy for a login
    the proxy never serves; `an_oauth_login_of_another_server_is_refused_before_custody`
    and `import_amp_takes_custody_of_the_oauth_login_and_retires_its_entries`). The access
    token's JWT `exp` minus five minutes is the refresh deadline.
  - `secrets.json` holds every server's login, so custody retires only the
    held login's `apiKey@<server>` and `oauth-refresh-token@<server>`
    entries (as for OpenCode's `auth.json`, G5).
  - Amp accounts have no limit source yet; selection and rollover apply by
    load, health and the per-account cap (Q33-Q37).
  - **Open: Amp turn completion through the proxy unverified: gateway
    WebSocket.** Design item 4 assumed a gateway on a host of its own,
    named by the server and tunnelled from the device. Observed against a
    local fake server (E22), Amp 0.0.1792022479-ge66e24 instead opens the
    thread gateway on its own server's origin, whatever `rivetEndpoint` the
    `POST /api/thread-actors` answer names (`threadId`, `wsToken`,
    `ownerUserId`, `threadVersion`, `poolName`, `rivetEndpoint`):
    `wss://ampcode.com/actors/gateway/threadActor/websocket/?rvt-namespace=default&rvt-method=get&rvt-key=<threadId>&rvt-skip-ready-wait=true`,
    through `HTTPS_PROXY` (a `CONNECT` to the server's host), with
    subprotocols `rivet`, `rivet_encoding.bare`, `rivet_skip_ready_wait`
    and `rivet_conn_params.<JSON: wsToken, clientApplication, transport
"json-rpc">` and no `Authorization` of its own. In remote mode it
    therefore goes through the relay and the proxy like the HTTP API, and
    the proxy adds the account's bearer to the upgrade. The socket carries
    JSON-RPC 2.0 text frames (`ping`/`pong` heartbeats, then the client's
    `executor_connect`). Two things are unverified: the WebSocket leg
    through the proxy to a simulated `ampcode.com` (the proxy's WebSocket
    upstream trusts the public web PKI only, and the simulator refuses
    upgrades), and the thread actor behind it, Amp's server-side agent
    loop, whose protocol (the `executor_connected` handshake,
    `message_added`, `agent_state`, …) is not recoverable from the binary,
    which embeds Bun bytecode without source. The real-binary runs
    therefore verify the credential up to the gateway: every `ampcode.com`
    request carries the proxy host's credential and the thread is created;
    Amp then exits non-zero with "WebSocket connection failed" and no turn
    completes.

- **G7. `cursor-cli` and the Cursor GUI.** ✓ `cursor-cli` closed on Linux (decisions
  Q45-Q46, [Remote-LLM-Proxy-Cursor.md](Remote-LLM-Proxy-Cursor.md), E26): a Cursor user
  API key is exchanged for its access token on the proxy host, which also answers the
  device's exchange of the placeholder key with a placeholder token, so no credential
  derived from the key reaches the device; a Cursor login is served without custody until
  its access token expires (`cursor-agent` never sends a refresh grant, so the proxy never
  presents the refresh token); the device's `cursor-agent` runs with the in-memory
  credential store and its agent turn over HTTP/1.1. The real `cursor-agent` completes a
  turn on both. Still open: macOS is untested; a Cursor server configuration that forces
  the HTTP/2 agent transport would stall the turn (it fails closed; serving it needs
  streaming request bodies in the proxy). **The Cursor GUI stays a gap** (Q47): `cursor -n`
  hands the window to the running Cursor application, whose network, trust and login a
  launch cannot scope, so remote mode refuses a `cursor-gui` launch (`direct-agents`
  launches it directly), and GUI sessions share no `cursor-cli` account. _Fix direction
  for the GUI:_ a Cursor instance per session (its own user-data directory, proxy flags and
  a placeholder login in its `state.vscdb`), unverified.
- **G8. `gemini`: Google login.** ✓ Closed on Linux (decision Q48, E27,
  [Remote-LLM-Proxy-Google-Logins.md § Gemini CLI](Remote-LLM-Proxy-Google-Logins.md#gemini-cli)).
  Before: Gemini CLI's Google login was refused by the rotation guard, it had
  no placeholder shape, `cloudcode-pa.googleapis.com` had no Gemini rule, and
  no test launched Gemini CLI through the proxy (E9, E11). Now the login is
  served without custody like agy's: the proxy refreshes it with Gemini CLI's
  client (the secret recorded at `add` / `import gemini` from the installation
  on the proxy host, never committed) and presents it on `cloudcode-pa` and for
  the user-info lookup only; the device's Gemini CLI runs on a placeholder
  `oauth_creds.json` whose token-info check and refresh the proxy answers; the
  real Gemini CLI completes a turn on a Google login and on an API key. Still
  open: macOS is untested; Vertex AI accounts are not storable.
- **G9. `goose`, `qwen`, `copilot`, the Antigravity GUI.** ✓ Closed on Linux for
  Goose's API-key providers, Qwen Code's API keys and Copilot CLI's GitHub tokens
  (decisions Q53-Q55 and Q57, [Remote-LLM-Proxy-Goose-Qwen-Copilot.md](Remote-LLM-Proxy-Goose-Qwen-Copilot.md),
  E32). Before: none was a registry agent (E2), and Qwen's DashScope hosts and Copilot's
  host were not intercepted (E1). Now each is a registry kind with `ah credentials add` and
  `import`; a Goose key and a Qwen Code key are stored with their provider or endpoint and
  presented on that host only (`openrouter.ai` and the DashScope hosts joined the
  intercepted set, session-scoped); the device's Goose and Qwen Code run that provider or
  endpoint with the placeholder key; the device's Copilot runs on its
  `openshell:resolve:env:` placeholder, which it sends to `api.githubcopilot.com` without
  contacting GitHub, and the proxy replaces it there. The real Goose, Qwen Code and Copilot
  CLI complete a turn through the proxy. Goose's rotating `chatgpt_codex` and `xai_oauth`
  logins join the Codex and grok families (Q57): held on the proxy host, served to Goose
  sessions, the device's Goose running on a placeholder `tokens.json` whose refresh the proxy
  answers; the real Goose completes a turn on a held ChatGPT login. Still open: Goose's
  `gemini_oauth` and `github_copilot` providers, Databricks and self-hosted Goose endpoints, Copilot
  logins in the OS keychain (stored with `add`, not imported), macOS untested. Qwen OAuth is
  not a gap: Qwen discontinued it and Qwen Code refuses it. **The Antigravity GUI stays a
  gap** (Q56): the launch attaches to the running application and would route only a poller
  of it, so remote mode refuses it (`agy` serves the same login; `direct-agents` launches the
  GUI directly). _Fix direction for the GUI:_ a separate application per session with its
  own `HOME`, wrapped in the relay, unverified.
- **G10. ACP client.** 🚧 Implemented on Linux for bridges to Claude Code, Codex,
  OpenCode and grok, verified end to end for Claude Code (a stand-in bridge) and grok
  (the real grok) (decision Q96,
  [Remote-LLM-Proxy-Launch.md § The ACP client](Remote-LLM-Proxy-Launch.md#the-acp-client-decision-q96),
  E35). Before: `--agent acp` was refused, because the relay could not tell whose
  provider traffic the bridge carried (E10). Now the bridged command
  (`--acp-agent-cmd`) is resolved to the agent it runs, by name or path
  (`claude-code-acp`, `claude-agent-acp`, `codex-acp`, `opencode acp`, `grok agent
stdio`) or through a package runner (`npx`, `bunx`, `pnpx`, `pnpm dlx`, `yarn dlx`,
  `npm exec`, `bun x`), and the launch is that agent's `ah <agent>` launch with the ACP
  client in its place: the capture session, the proxy host's account and the
  attribution are the bridged agent's, and the relay wraps the ACP client, whose
  bridged agent inherits that agent's placeholders, trust variables and removals.
  The credential shim follows the bridged agent's strategy at its version, asked only
  of the agent's own CLI (an adapter's version is not the agent's, so behind
  `codex-acp` and `claude-code-acp` the switches are substituted). Verified with a
  stand-in bridge to Claude and the real grok 1.0.52 behind the ACP client on a held
  login. _Still refused_, naming the command and the served bridges: an unknown
  command, a nested `ah`, the agents whose remote-mode launch needs their own adapter
  (Goose, Gemini CLI's `--experimental-acp`, Qwen Code, Copilot CLI, cursor-agent, agy),
  and the ACP client in a devcontainer or VM guest. _Still open:_ macOS (G16 applies
  as to every sandboxed launch); behind `claude-code-acp` a held claude.ai login needs
  the adapter's bundled Claude Code to honour `CLAUDE_SECURESTORAGE_CONFIG_DIR`
  (2.1.146+), and a project or local `apiKeyHelper` is not disabled (the empty
  `--settings` of Q44 is the adapter's to pass), so its key reaches the proxy, which
  replaces it; no real `claude-code-acp`, `codex-acp` or `opencode acp` has run through
  the proxy.
- **G11. Devcontainer and VM executors.** 🚧 Closed for a host-network
  devcontainer and a local QEMU VM
  ([RLP-AREQ5](Remote-LLM-Proxy.md#rlp-areq5-devcontainer-and-vm-guests-are-served-by-the-relay-on-the-host),
  decisions Q63-Q66, E14): the launch starts a guest relay on the host for
  the session, the guest reaches it over its executor's channel to the
  host's loopback with a per-session guest key in its proxy URL, and the
  guest receives the public CA and placeholders only; the host's
  credentials are not read. Verified in a real container and a real
  QEMU/KVM guest, and with the real Claude Code in a container. _Still
  open:_ guests without a channel to the host's loopback (a bridged
  devcontainer, Tart, remote and cloud VMs, whose fleet `OpenTunnel` runs
  from the access point into the executor), and in a guest the agents whose
  remote-mode launch needs adapter-built arguments or a session-scoped
  configuration directory (Copilot, Goose, Qwen Code, cursor-agent, Gemini
  CLI, agy); each is refused with a diagnostic. The guest-side expansion of
  `${AH_AGENT_HOME}` and the skipped in-guest capture proxy need the guest
  image's `ah` to carry this change. With an older one the agent is not
  served, and holds nothing real either way: the unexpanded trust variables
  name no file, so its TLS through the relay fails; and where the image
  enables its own capture proxy (`AH_IN_VM_MITM_ENABLE`), that proxy's
  `HTTPS_PROXY` takes the agent to the provider with placeholders only, which
  the provider rejects. A guest whose devcontainer network differs from the
  launching `ah`'s view (`AH_DEVCONTAINER_NETWORK` set for the daemon only,
  Docker Desktop's host network on macOS) likewise fails closed at its
  connection to the relay rather than being refused before boot; a guest
  started by a daemon on another host (`AH_VM_SESSION_LAUNCH_URL`) is
  refused. _Design:_ [Remote-LLM-Proxy-Launch.md § Devcontainer and VM guests](Remote-LLM-Proxy-Launch.md#-devcontainer-and-vm-guests).

- **G12. Sessions under a repository LLM policy.** ✓ Closed
  ([RLP-AREQ6](Remote-LLM-Proxy.md#rlp-areq6-sessions-under-a-repository-llm-policy-are-served-in-remote-mode),
  decisions Q35-Q36). The capture-session request carries the session's
  effective policy in portable form; the proxy host evaluates it against its
  own accounts and holds selection, runtime switching, wait-out and
  auxiliary calls to it, refusing with `disjoint-repository-llm-policy`
  only when no account of its own satisfies it (E15).
- **G13. Native Windows devices.** 🚧 Implemented, not yet run on Windows
  (decision Q97, E36). Before: every remote-mode launch was refused, because
  the device token reached the relay only on a Unix FIFO (E16). Now `ah`
  serves the credential (and a shim key, though none runs on Windows) once
  on a named pipe with a random name, `FILE_FLAG_FIRST_PIPE_INSTANCE`,
  `PIPE_REJECT_REMOTE_CLIENTS`, one instance and a protected owner-only
  DACL; the relay is given only the name, checks the pipe's owner and DACL,
  and reads the FIFO's payload before the agent starts. Agents trust the CA
  per process, as on Linux; `agy` (Go, Windows certificate store only) is
  refused naming `direct-agents`, because nothing trusts the proxy CA in the
  Windows store yet (RLP-AREQ2 is macOS-only; a gap of its own). The default
  Windows sandbox is refused without `--allow-network` (its `loopback_only`
  policy cannot reach the proxy), and no credential shim runs on Windows
  (shim Q2), so switches are substituted. A held login's session directory
  does not link the agent's other configuration on Windows (no symbolic
  links). The platform-neutral rules are tested on Linux; the Windows-only
  tests compile for `x86_64-pc-windows-gnu` from Linux but have not run.
  The gap closes when the operator's run on Windows (E36) passes.
- **G14. `cloud-*` agents.** Refused: browser automation has no provider
  traffic on the device (E10). Not a proxy gap: their sessions belong to
  browser-profile management.
- **G15. A rotating login `add` or `mint` sealed still fans out without a
  custodian (every agent with a rotating login: `codex`, `grok`, `claude`,
  `amp`).** Closed (Q59-Q61, 2026-10-26; see the end of this item). Q50
  closes `push --include-rotating`, but `add` and `mint` on a vault-enrolled
  device seal a rotating login under the UMK at once
  (the opt-in rule of
  [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md) § Minting
  or adding a rotating login). When the server names a proxy host of this
  vault, the next plain `push` hands that login over and tombstones the
  object (E29), so it ends with one holder. When it names none, the next
  plain `push` uploads the object and every device's `pull` materializes the
  login: two holders of one refresh token, the failure Q50 exists to
  prevent. The live M15 soft-credential gate
  (`crates/ah-cli/tests/e2e_live_soft_credentials_m15.rs`) relies on exactly
  this path to seed a CI executor with a minted rotating lineage.
  _Fix direction:_ a decision on that opt-in rule, not a proxy change:
  either a rotating login is never sealed under the UMK unless it is a
  handover to the custodian (then `add` / `mint` on a device seal nothing
  and the M15 gate needs another seeding path), or the opt-in stays and the
  single-holder rule is documented as the operator's responsibility for it.
  _Closed:_ the first direction (Q59). A rotating (single-holder) login is
  never sealed for every device, on any store: `add` and `mint` keep it on
  the device, and `push`, `sync` and the background sync never seal, re-seal
  or upload one, the proxy's own store included (the FC8 report: a `push` or
  `sync` there uploaded its sealed Codex logins). Copies sealed before are
  inert (Q60): never uploaded again, never materialized; the handover
  replaces them. The M15 gate now mints its rotating lineage on the target
  executor, its single holder, and asserts that none reaches the relay
  ([Remote-LLM-Proxy-Held-Login-Custody.md § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)).
  The same review closed three neighbouring routes: `ah credentials share`
  refuses a rotating login and a team-shared copy of one is withheld (Q61);
  `mint` on the proxy's store takes custody, as `add` and `import` do; and
  OpenCode OAuth logins Agent Harbor does not serve (`anthropic`, `gitlab`)
  count as rotating. Still open, recorded in that § Decisions: the planned
  `.ahc` `export --include-rotating` (H4, unimplemented) must move rather
  than copy a rotating login; a push from a locked vault withholds every
  agent login, shareable ones included (no plaintext metadata classifies
  them; browser profiles and factors still travel); and a device on a
  release from before Q60 still materializes a rotating copy already on the
  relay.
- **G16. The default macOS sandbox (every agent).** 🚧 Refused, not
  served. Without `--allow-network` the Seatbelt profile denies all network,
  the loopback included, so the relay (in the sandbox with the agent) can
  neither listen for the agent nor reach the proxy, and Seatbelt has no
  per-destination egress allowlist (`network-outbound` names a remote host
  only as `localhost` or `*`). Before Q93 the launch ran and the agent
  failed on the relay (the FC8 report's `ERR_PROXY_TUNNEL`, `Bad Gateway`);
  now `ah` refuses it before the relay is prepared, naming
  `--allow-network` and `--no-sandbox` (E34; not yet run on a Mac).
  _Fix direction:_ run the relay outside the Seatbelt sandbox and admit the
  agent to the relay's loopback port alone (`(allow network-outbound (remote
ip "localhost:PORT"))`), as the Linux sandbox admits its gateway port.

## Evidence

- **E1** Provider hosts: `AgentSoftware::provider_model`
  (`crates/ah-domain-types/src/agent.rs`; `HermeticTestOnly` hosts are not
  routed), `remote_proxy_provider_hosts`, `remote_proxy_intercept_hosts`,
  `REMOTE_PROXY_SESSION_SCOPED_HOSTS`; test
  `provider_model_hosted_subscription_host_sets`.
- **E2** Registry agents: `AgentSoftware::supports_credentials` and
  `credential_capable_variants` (`codex`, `claude`, `cursor-cli`, `cursor`,
  `gemini`, `grok`, `agy`, `opencode`, `amp`, and since G9 `goose`, `qwen`, `copilot`), enforced by
  `ah_credentials::validation::validate_agent_type`; `ah credentials`
  `AgentKind` (`crates/ah-cli/src/credentials/commands.rs`;
  `agent_kind_to_software` maps `cursor` to `cursor-cli`, and `antigravity`
  to the GUI, which `validate_agent_type` refuses); Copilot stays in
  `VAULT_OBJECT_ONLY_AGENTS` for the token `ah credentials login copilot` mints.
- **E3** Account resolution and refusals:
  `llm_api_proxy::remote::injection::RegistryCredentialSource::resolve_selection`
  (one account; `RegistryCredentialSource::select` chooses it, E17;
  `remote_proxy_no_account` when the agent has no active account;
  `CredentialKind::rotates_on_use` refuses every login with a refresh token
  unless this host holds it and `HeldLoginShape::of` defines it: Codex,
  grok, Amp and Claude (E22, E23); an OpenCode or Goose session is also served by the held Codex and grok
  logins, `ah_credentials::held::accounts_serving`, Q39 and Q57).
- **E4** Tests `remote_injection_refuses_rotating_token_account` (a Claude
  `claudeAiOauth` login this host does not hold) and `rotating_logins_not_held_here_are_still_refused`.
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
  (`#![cfg(unix)]`; these tests `#[cfg(target_os = "linux")]`):
  `e2e_real_codex_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`,
  `e2e_real_grok_cli_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`,
  `e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`,
  `e2e_real_gemini_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`,
  `e2e_real_gemini_runs_on_a_proxy_api_key_account`;
  `two_devices_share_held_logins_over_many_refresh_cycles_without_reuse`.
- **E8** Tests `remote_injection_replaces_placeholder_and_never_forwards_agent_credential`
  (Codex and Gemini API keys) and `injection_hosts_keep_each_provider_on_its_own_hosts`.
- **E9** `ah_credentials::google_login::GoogleLogin::of` (agy `consumer`
  logins and, since Q48, Gemini CLI's `oauth_creds.json`; agy `gcp` is
  `remote_proxy_unsupported_credential`); tests
  `agy_google_login_is_served_and_refreshed_on_the_proxy_host`,
  `gemini_google_login_and_api_key_are_served_on_their_own_hosts`.
- **E10** `ah-cli` `agent::remote_llm_proxy::unsupported_agent_reason` (agy
  on macOS, the ACP client until Q96 (E35), `cloud-*`, the Cursor GUI since Q47, the Antigravity GUI since Q56); tests
  `remote_mode_follows_q5_and_refuses_unsupported_agents` and
  `direct_agents_launch_directly_before_any_remote_refusal`.
- **E11** Test `remote_injection_refuses_hosts_without_injection_rule`
  (an OpenCode capture session with no OpenCode account and no held
  ChatGPT or grok login is `remote_proxy_no_account`; `opencode.ai` is
  `remote_proxy_host_not_served_by_account` for a Claude or Codex session;
  a Gemini key is not presented to `cloudcode-pa.googleapis.com`; since Q48
  `cloudcode-pa.googleapis.com` has the rule of Gemini CLI's Google login,
  `google_login_hosts`);
  `has_injection_rule`. Before G5, `opencode.ai` was
  `remote_proxy_no_injection_rule`.
- **E12** `ah_credentials::provider_headers::cursor_credential_info`;
  `ah_agents::cursor` stores the login with its `refreshToken`;
  `injection_hosts` maps Cursor to `api2.cursor.sh`; on the proxy a Cursor
  account is read by `ah_credentials::cursor_login::CursorCredential::of`
  before the rotation guard (E26).
- **E13** `llm_api_proxy::trust_env::TrustEnvFlags::for_agent`; the relay
  points the agent at itself with `HTTPS_PROXY` (`llm_api_proxy::remote::relay`);
  [Monitoring-Transport-Trust-and-Proxy-Research.md](3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md)
  § 3 (Go on macOS, Rust/native trust) and § 4 (Cursor CLI: "Low"). For
  `cursor-agent`, superseded by the research of
  [Remote-LLM-Proxy-Cursor.md § How cursor-agent authenticates](Remote-LLM-Proxy-Cursor.md#how-cursor-agent-authenticates)
  (Node 24, `HTTPS_PROXY` honoured, `NODE_EXTRA_CA_CERTS` trusted).
- **E14** `agent::remote_llm_proxy::resolve_for_launch` (the guest's
  `GuestNetwork`, from `AgentStartArgs::guest_network` and
  `start::guest_network_for` in the recorded launcher) refuses a guest
  without a channel to the host's loopback and an agent a guest is not
  served for, and (`guest::require_local_guest_executor`) a guest another
  host's daemon would start; `agent::remote_llm_proxy::guest::start_guest_relay` starts the
  guest relay (`llm_api_proxy::remote::relay::DeviceRelay::bind_for_guest`,
  `GuestAccessKey`, `guest_proxy_env`) and builds the payload that
  `AgentStartArgs::prepare_guest_launch` hands `run_vm_task` in place of
  `prepare_remote_launch_with`'s; `run_in_devcontainer_via_unified_launcher`
  and `run_in_vm` shut it down when the session ends. Guest side:
  `server::in_vm_local_services::scoped_credential_env` (the
  `${AH_AGENT_HOME}` expansion) and `is_remote_llm_proxy_guest_session` (no
  in-guest capture proxy). Guest channels: `agent::devcontainer_session_launcher`
  (`docker run --network host`, `AH_DEVCONTAINER_NETWORK`); QEMU user-mode
  networking at `10.0.2.2` (`guest::qemu_user_networking`). Tests:
  `a_guest_relay_serves_only_its_own_session_and_key` and
  `a_guest_relay_is_gone_after_its_session_ends`
  (`crates/llm-api-proxy/tests/guest_relay.rs`);
  `e2e_remote_proxy_serves_a_devcontainer_guest_through_the_guest_relay`,
  `e2e_remote_proxy_serves_a_qemu_guest_through_the_guest_relay`,
  `e2e_remote_proxy_serves_real_claude_code_in_a_devcontainer_guest` and
  `e2e_remote_proxy_refuses_a_guest_without_a_channel_to_the_relay`
  (`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`);
  unit tests `a_guest_must_be_started_by_a_daemon_on_this_host`
  (`guest.rs`) and
  `guest_login_file_is_the_placeholder_at_the_default_login_path`
  (`held_placeholder.rs`).
- **E15** `agent::repo_llm_policy::resolve_launch_remote_policy` and the
  capture-session request of `agent::remote_llm_proxy` (device);
  `ah_credentials::remote_policy::PortableRepoLlmPolicy::evaluate` and
  `RegistryCredentialSource::select` (proxy); tests
  `a_governed_session_gets_only_permitted_accounts` and
  `a_named_account_wins_but_not_outside_the_policy`
  (`crates/llm-api-proxy/tests/remote_account_selection.rs`),
  `portable_policy_evaluates_like_the_local_resolver`.
- **E16** Before Q97: `agent::remote_llm_proxy::wrap_in_relay` (`#[cfg(not(unix))]`
  refusal), no test. Since Q97 the refusal remains only for hosts that are
  neither Unix nor Windows; Windows is E36.
- **E17** `llm_api_proxy::remote::selection` (choice order, limit book),
  `RegistryCredentialSource::select`, the durable binding in
  `llm_api_proxy::remote::capture`, and `ConnectionInjection`'s replay
  decision; tests `twelve_sessions_spread_over_three_accounts_within_the_cap`,
  `a_session_keeps_its_account_across_requests_restart_and_continuations`,
  `a_limit_is_waited_out_or_switched_inside_the_policy`.
- **E18** Decision Q31: `open_capture_session`, `falls_back_when_unserved`;
  tests `e2e_remote_proxy_scopes_agents_and_falls_back_only_for_unserved_agents`
  and `only_an_unserved_agent_falls_back`.
- **E19** OpenCode 1.19.0 logins, researched from the source at tag
  `v1.19.0` of `anomalyco/opencode` and the Nix-store binary
  ([OpenCode.md § Credentials](3rd-Party-Agents/OpenCode.md#credentials)):
  `packages/opencode/src/auth/index.ts` (`auth.json`, `OPENCODE_AUTH_CONTENT`),
  `plugin/openai/codex.ts` (`CodexAuthPlugin`: Codex's client id,
  `chatgpt.com/backend-api/codex/responses`), `plugin/xai.ts`
  (`XaiAuthPlugin`: grok CLI's client id, rotating), `plugin/github-copilot/copilot.ts`,
  `account/account.ts` (Console device login), `packages/web/src/content/docs/providers.mdx`
  (Claude Pro/Max login removed in 1.3.0). Comparison with Codex:
  [Credential-Minting-and-Sync.md § ChatGPT Sign-In](Credential-Minting-and-Sync.md#chatgpt-sign-in-codex-opencode-and-amp-compared).
- **E20** Amp 0.0.1792022479-ge66e24, researched from the binary's strings and
  a run against a local fake server
  ([Amp.md § Credentials](3rd-Party-Agents/Amp.md#credentials)):
  `GET /api/auth/oauth-config` (production: WorkOS client, `apiURL`
  `https://authapi.ampcode.com`), the device and refresh grants at
  `{apiURL}/user_management/*` with a new refresh token on every refresh,
  `secrets.json` keys `apiKey@<server>` and `oauth-refresh-token@<server>`,
  `add-chatgpt-subscription` opening `ampcode.com/settings/model-routing?add=chatgpt`;
  the RivetKit wire in [Amp-Recording-Notes.md](3rd-Party-Agents/Amp-Recording-Notes.md).
- **E22** G6 implementation: `ah_credentials::amp_login` (`secrets.json`
  logins, stored payloads, the `oauth-config` client),
  `HeldLoginShape::AmpWorkos` (`ah_credentials::held`: WorkOS's form grant,
  JWT `exp` deadline), `PlaceholderDescriptor::Amp`, `ProviderKind::Amp`,
  `ah-cli` `credentials::amp` (`add amp`, `import amp`),
  `ah_credentials::custody::retire_entries`. Tests:
  `crates/llm-api-proxy/tests/remote_amp.rs`
  (`an_amp_api_key_is_presented_on_ampcode_com`,
  `a_held_amp_login_is_refreshed_on_the_proxy_for_two_devices_without_reuse`,
  `unnamed_amp_sessions_are_spread_over_the_amp_accounts`);
  `crates/ah-cli/tests/held_login_custody_e2e.rs`
  (`import_amp_takes_custody_of_the_oauth_login_and_retires_its_entries`,
  `amp_api_keys_are_added_and_imported_and_an_oauth_login_only_on_the_proxy_host`);
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs` with the real Amp
  0.0.1792022479-ge66e24 (`e2e_real_amp_api_key_account_credential_reaches_ampcode_up_to_the_gateway`,
  `e2e_real_amp_held_oauth_login_credential_reaches_ampcode_up_to_the_gateway`); unit tests of the parsing,
  the refresh, the descriptor and entry retirement.
- **E21** G5 implementation: `ah_credentials::opencode_login` (`auth.json`
  entries, their stored payloads), `ah-cli` `credentials::import_opencode`
  (`ah credentials import opencode`), `ah_credentials::held::accounts_serving`
  and `live_load` / the limit book keyed by the account's agent
  (`llm_api_proxy::remote::injection`), `PlaceholderDescriptor::OpencodeKey`
  and `opencode_auth_content_expiring`
  (`ah_credentials::held_placeholder`), the device's `OPENCODE_AUTH_CONTENT`
  (`agent::remote_llm_proxy::held_placeholder::opencode_placeholder_env`),
  `UpstreamCredential::apply` (the gateway key in the request's header
  shape). Tests: `crates/llm-api-proxy/tests/remote_opencode.rs`
  (`one_held_chatgpt_login_serves_codex_and_opencode_sessions_without_reuse`,
  `load_on_a_held_login_counts_across_codex_and_opencode`,
  `supergrok_refresh_straight_to_the_token_endpoint_is_answered_for_opencode`,
  `the_opencode_gateway_key_is_presented_in_the_header_the_request_carries`);
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs` with the real
  OpenCode 1.19.0
  (`e2e_real_opencode_runs_on_a_held_chatgpt_login_and_its_refresh_never_reaches_the_provider`,
  `e2e_real_opencode_runs_on_a_zen_key_account`); unit tests of the import
  parsing, the placeholders and the header shapes.
- **E23** G2 implementation: `HeldLoginShape::ClaudeAiOauth`
  (`ah_credentials::held`: Claude Code's JSON grant, `expiresAt` deadline,
  the merge of `scope` and `refresh_token_expires_in`),
  `PlaceholderDescriptor::ClaudeAiOauth` and its `refresh_answer` with the
  login's `scope` (`ah_credentials::held_placeholder`), Claude Code's native
  files and the `claudeAiOauth` entry retirement
  (`ah_credentials::custody`), `REMOTE_PROXY_CLAUDE_AUTH_HOST`
  (`ah-domain-types`), the device's `CLAUDE_SECURESTORAGE_CONFIG_DIR` and
  the Claude removals (`ah-cli` `agent::remote_llm_proxy::held_placeholder`),
  the macOS custody refusal (`ah-cli` `credentials::commands`,
  `refuse_keychain_custody`). Tests:
  `crates/llm-api-proxy/tests/remote_claude.rs`
  (`a_held_claude_login_is_refreshed_on_the_proxy_for_two_devices_without_reuse`,
  `held_claude_refresh_failures_are_diagnosed`,
  `claude_api_keys_and_setup_tokens_are_presented_without_custody`,
  `a_held_claude_login_needs_a_ca_that_permits_its_token_host`);
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs` with the real Claude
  Code 2.1.300
  (`e2e_real_claude_code_runs_on_a_held_login_and_its_refresh_never_reaches_the_provider`,
  `e2e_real_claude_code_runs_on_a_proxy_api_key_account`,
  `e2e_real_claude_code_runs_on_a_proxy_setup_token_account`); unit tests
  `claude_login_is_refreshed_with_its_json_grant_and_rotates`,
  `claude_descriptor_renders_claude_codes_own_login`,
  `the_held_claude_login_is_retired_from_credentials_json_by_entry`,
  `claude_custody_is_refused_on_macos_only`.
- **E24** G3: the TLS research of decision Q41
  ([Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions));
  `GROK_EXTRA_CA_BUNDLE` set by `ah-cli` `agent::remote_llm_proxy::wrap_in_relay`
  (checked by `e2e_held_login_launch_writes_the_placeholder_and_scrubs_credentials`);
  the macOS tests `e2e_macos_real_codex_cli_runs_on_a_held_login_trusting_the_proxy_ca_per_process`,
  `e2e_macos_real_grok_cli_runs_on_a_held_login_trusting_the_proxy_ca_per_process`,
  `e2e_macos_real_claude_code_runs_on_a_held_login_trusting_the_proxy_ca_per_process`,
  `e2e_macos_real_claude_code_runs_on_a_proxy_api_key_account` and
  `e2e_macos_real_claude_code_runs_on_a_proxy_setup_token_account`, not yet
  run on a Mac.
- **E25** Decision Q42: the per-host allowlists
  (`llm-api-proxy` `remote::path_policy`; their evidence is in
  [LLM-Request-Capture.md § Remote proxy service](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote),
  "Path allowlist"), enforced before any credential lookup by
  `remote::injection::ConnectionInjection` (`refuse_upstream_request` on the
  upstream URL's path, `answer_locally` for Amp's `/api/internal` methods).
  Tests: unit tests `observed_requests_are_allowed`,
  `known_minting_and_admin_requests_are_refused`,
  `amp_internal_methods_are_checked_in_query_and_body`,
  `every_injected_host_has_a_path_allowlist`;
  `crates/llm-api-proxy/tests/remote_path_allowlist.rs`
  (`minting_and_account_requests_are_refused_without_presenting_the_credential`:
  a held Claude login, a Claude API key, held Codex and grok logins, an Amp
  key and an OpenCode Zen key, each served for inference and refused, with
  nothing forwarded, on its provider's minting and account endpoints, dot
  segments, query/body method mismatches, duplicate body methods and
  method-override headers included; Cursor's API-key exchange is refused
  with a hint for a session not served a Cursor account,
  `refusal_body_carries_the_code`, and answered by the proxy for one that
  is, E26); the real-binary set
  of `held_login_remote_launch_e2e.rs`, which runs Claude Code, Codex, grok,
  OpenCode and Amp with the allowlists in place. Q43 and Q44:
  `claude_secure_storage_directory_is_stable_per_placeholder_shape`,
  `claude_secure_storage_directory_refuses_a_link_and_narrows_its_mode`,
  `environment_overrides_scrub_every_credential_and_set_the_placeholder`,
  `test_prepare_launch_disables_api_key_helpers_for_a_held_login`, and the
  real Claude Code held-login run with an `apiKeyHelper` and routing
  variables exported.
- **E26** G7 (decisions Q45-Q47): `ah_credentials::cursor_login` (the
  account shapes, `CursorExchanges`: the proxy's API-key exchange and its
  in-memory token, the expiry margin, the failure codes),
  `RefreshEndpoints::post_bearer_json`, `RegistryCredentialSource`'s Cursor
  resolution and `ConnectionInjection`'s answer to the device's exchange
  (`llm_api_proxy::remote::injection`, `remote_proxy_device_api_key_refused`),
  the `RunSSE` and `BidiAppend` allowlist entries, `serve-remote`'s
  `api2.cursor.sh` route override for the exchange; on the device the
  in-memory store, the removed endpoint variables and the session-scoped
  `CURSOR_CONFIG_DIR` (`ah-cli` `agent::remote_llm_proxy`), the adapter's
  placeholder launch (`ah_agents::cursor`), the GUI refusal
  (`unsupported_agent_reason`), `CURSOR_API_KEY=… ah credentials add cursor`.
  Tests: `crates/llm-api-proxy/tests/remote_cursor.rs`
  (`a_cursor_api_key_is_exchanged_on_the_proxy_for_two_devices`,
  `a_cursor_login_is_presented_without_custody`,
  `cursor_refusals_are_diagnosed_and_nothing_is_forwarded`,
  `unnamed_cursor_sessions_are_spread_over_the_cursor_accounts`);
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs` with the real
  `cursor-agent` 2026.10.14-941492e and 2026.09.28-64d2043
  (`e2e_real_cursor_agent_runs_on_a_proxy_api_key_account`,
  `e2e_real_cursor_agent_runs_on_a_proxy_login_account`);
  `crates/ah-cli/tests/held_login_custody_e2e.rs`
  (`cursor_api_keys_are_added_from_the_environment`); unit tests of the shapes,
  the placeholder recognition, the launch environment, the session
  configuration directory and the GUI refusal.
- **E27** Gemini CLI (Q48), researched from `google-gemini/gemini-cli` at
  0.65.0-nightly and the installed 0.64.0 and 0.40.1 packages:
  `ah_credentials::google_login` (`GEMINI_CLIENT_ID`, `GoogleLogin::of_gemini`),
  `ah_credentials::held_placeholder::PlaceholderDescriptor::GeminiGoogle` and
  `token_info`, `llm_api_proxy::remote::auth_host` (the token-info answer),
  `llm_api_proxy::remote::injection::google_login_hosts`,
  `ah_agents::gemini::gemini_google_oauth_client`, the session-scoped home of
  `ah-cli`'s `agent::remote_llm_proxy::held_placeholder`
  (`write_gemini_placeholder_home`) and `GEMINI_REMOTE_ROUTING_REMOVALS`;
  tests `gemini_google_login_and_api_key_are_served_on_their_own_hosts`
  and the two `e2e_real_gemini_*` tests (E7), run against the real 0.64.0
  and 0.40.1 inside a loopback-only network namespace.
- **E28** Q49 (a copied vault becomes the vault device):
  `ah_vault::Vault::join_with_grant` (a host that is initialized but not a
  device, `Vault::is_device`, joins only the vault of its copy) and
  `ah-cli` `credentials::device_enrollment` (`join_vault`, `run_enroll`).
  Tests: `crates/ah-cli/tests/fleet_credentials_m7.rs`,
  `test_host_with_a_copied_vault_enrolls_as_a_device` (the real `ah` against a
  real `ah-rest-server` relay; before Q49 `device enroll` refused the host);
  `crates/ah-vault/tests/join_and_projection.rs`,
  `a_host_holding_a_copied_vault_joins_that_vault`,
  `a_host_holding_a_copied_vault_refuses_a_grant_of_another_vault`.
- **E29** Q50 (no rotating login without a custodian): `ah-cli`
  `credentials::vault_bridge::reconcile_registry_into_vault_except`
  (`ROTATING_LOGIN_HAS_NO_CUSTODIAN`) after `credentials::sync`'s handover.
  Tests: `crates/ah-cli/tests/held_login_custody_e2e.rs`,
  `include_rotating_never_seals_a_rotating_login_without_a_custodian` (a
  registration of another vault's proxy); `crates/ah-cli/tests/vault_sync_e2e.rs`,
  `e2e_imported_rotating_logins_never_fan_out_without_a_custodian` (no
  registration); `crates/ah-cli/tests/credentials_sync_policy_m21.rs`; the
  unit tests `reconcile_never_fans_out_a_rotating_credential_that_was_not_opted_in` and
  `a_tombstone_does_not_opt_a_rotating_login_into_sync`.
  Each asserted, or would have observed, the login sealed for every device
  before Q50.
- **E30** Q51 (a Google login carries its OAuth client): `ah-cli`
  `credentials::commands::record_google_oauth_client` (every store) and
  `record_missing_google_oauth_clients` (run by `pull` on the proxy store),
  `ah_credentials::google_login::GoogleFailure::message` and the refresher's
  handling of a missing client. Tests:
  `crates/ah-cli/tests/held_login_custody_e2e.rs`,
  `an_agy_login_pushed_from_a_device_is_served_by_the_proxy_host`;
  `crates/ah-credentials/src/google_login.rs`,
  `a_login_without_an_oauth_client_is_not_reported_as_a_google_rejection`;
  the message checks in `crates/llm-api-proxy/tests/remote_google_login.rs`
  (`google_login_failures_and_the_per_host_ca_rule`).
- **E31** Q52 (the Linux secret store of proxy CA keys): `nix/packages.nix`
  (`linuxSecretServiceFeatures` on `ah-binary` and `ah-binary-unwrapped`),
  `ah_vault::install_native_keystore` (the Secret Service under the
  `native_keystore` cfg), `llm_api_proxy::remote::state` (the fallback and its
  warning) and `ah-cli` `health::proxy_trust` (the cause in the problem
  text). Test: `health_reports_a_file_key_on_linux_without_a_secret_service`
  (`crates/ah-cli/src/health/proxy_trust/tests.rs`). The headless-host
  question stays open ([Remote-LLM-Proxy.md § Open Questions](Remote-LLM-Proxy.md#open-questions)).
- **E32** G9 (decisions Q53-Q57), researched from Goose's source at tag `v1.50.1` and the
  installed Goose 1.50.1, Qwen Code 0.23.4 and Copilot CLI 1.0.40
  ([Remote-LLM-Proxy-Goose-Qwen-Copilot.md § How the agents authenticate](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#how-the-agents-authenticate)):
  `ah_credentials::endpoint_keys` (`GooseKey`, `QwenKey`, the served endpoints),
  `ah_credentials::copilot_login` (the served tokens, the `openshell:resolve:env:`
  placeholder), `ah_credentials::goose_login` and `held::serves_held_families` (Goose's
  held logins, Q57), Goose's session-scoped `GOOSE_PATH_ROOT`
  (`agent::remote_llm_proxy::held_placeholder`), `PlaceholderDescriptor::GooseKey`, `QwenKey`, `Copilot`,
  `llm_api_proxy::remote::injection::endpoint_key_credential`, the `openrouter.ai`,
  DashScope and Copilot allowlists of `remote::path_policy`, `REMOTE_PROXY_OPENROUTER_HOST`
  and `REMOTE_PROXY_DASHSCOPE_HOSTS` (`ah-domain-types`), `ah-cli`
  `credentials::endpoint_accounts` (`add` / `import goose|qwen|copilot`) and
  `agent::remote_llm_proxy` (`endpoint_key_config`, the Goose, Qwen and Copilot variables,
  `--disable-builtin-mcps`, the Antigravity GUI refusal). Tests:
  `crates/llm-api-proxy/tests/remote_goose_qwen_copilot.rs`
  (`goose_keys_are_presented_on_their_providers_host_only`,
  `qwen_keys_are_presented_on_their_endpoint_only`,
  `copilot_tokens_replace_the_placeholder_on_copilots_api_only`,
  `unnamed_goose_sessions_are_given_goose_accounts`,
  `held_chatgpt_and_grok_logins_serve_goose_sessions`);
  `crates/ah-cli/tests/held_login_custody_e2e.rs`
  (`import_goose_takes_custody_of_its_chatgpt_login_and_retires_tokens_json`);
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs` with the real agents
  (`e2e_real_goose_runs_on_a_proxy_openai_key_account`,
  `e2e_real_goose_runs_on_a_proxy_anthropic_key_account`,
  `e2e_real_qwen_code_runs_on_a_proxy_dashscope_key_account`,
  `e2e_real_copilot_cli_runs_on_a_proxy_github_token_account`,
  `e2e_real_goose_runs_on_a_held_chatgpt_login_and_its_refresh_never_reaches_the_provider`),
  run inside a
  loopback-only network namespace; unit tests of the account shapes, the add and import
  paths, the descriptors, the launch environment and the refusal.
- **E33** Q58 (agy's app data directory, FC8), traced with agy 1.2.3, 1.3.5, 1.4.5 and
  1.4.7 ([AntiGravity.md § Where the app data directory is](3rd-Party-Agents/AntiGravity.md#where-the-app-data-directory-is)):
  `ah_agents::antigravity::app_data_dir_values` and `app_data_dir_under_home` (agy's
  option parsing and path cleaning), `agent::remote_llm_proxy::held_placeholder`
  (`agy_login_dirs`, `agy_rebuilt_dirs`, the refusal of a directory out of `HOME`). Tests:
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
  (`e2e_agy_placeholder_is_written_where_its_app_data_dir_reads_it`, a stand-in agy that
  fails as agy does when its login is missing, and the `--app_data_dir=antigravity` launch
  of `e2e_real_agy_runs_on_a_proxy_google_login_and_its_refresh_never_reaches_google`, run
  with agy 1.4.5 and 1.4.7 in a loopback-only network namespace); unit tests of the
  argument forms, the path cleaning, the session home and the refusal. Each fails with the
  placeholder written only to `antigravity-cli` (the real agy printed its sign-in prompt).
  `held_placeholder`'s
  `agy_placeholder_for_the_gemini_home_the_home_and_a_linked_dir_stays_in_the_session`
  covers `--app_data_dir=`, `.`, `..` and an app data directory that is a link in the
  managed home. The agy adapter's seed settings (`ah_agents::antigravity`,
  `agy_launch_in_the_callers_own_home_leaves_its_settings_unchanged`,
  `agy_session_settings_never_write_through_a_link`) are no longer written into the
  caller's own home or through a link
  ([AntiGravity.md](3rd-Party-Agents/AntiGravity.md)). Open after Q58: a stored account
  outside remote mode is projected into `antigravity-cli`, `antigravity` and
  `antigravity-ide` only (HL13), session discovery
  still honours `GEMINI_DIR`, a host-home launch's native log goes into the caller's agy
  directory
  ([AntiGravity.md § Where the app data directory is](3rd-Party-Agents/AntiGravity.md#where-the-app-data-directory-is)),
  and what agy creates in a rebuilt directory stays in the session home
  ([Remote-LLM-Proxy-Google-Logins.md § What the device's agy sees](Remote-LLM-Proxy-Google-Logins.md#what-the-devices-agy-sees)).
- **E34** Q93 (the sandboxed relay's route to the proxy, the FC8 report): `ah-cli`
  `agent::remote_llm_proxy::RemoteLlmProxyLaunch::resolve_linux_sandbox_route` (the proxy's
  host resolved on this host, once per launch, for both the relay's `--remote-proxy-dial`
  and the egress allowlist `agent::start` builds). Tests:
  `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
  (`e2e_remote_proxy_named_by_this_hosts_name_service_works_under_default_linux_sandbox`:
  the real `ah claude` with its default sandbox and the stand-in agent, the proxy known by
  a name only `ah`'s private name service resolves, `tests/common/host_names.rs`; the
  request reaches the provider, the relay dials the resolved address, and the sandboxed
  agent connects to the proxy's port only, not to the provider or the server on the host's
  loopback) and `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
  (`e2e_real_claude_code_runs_in_the_default_sandbox_on_a_proxy_named_by_this_hosts_name_service`,
  `e2e_real_agy_runs_in_the_default_sandbox_on_a_proxy_named_by_this_hosts_name_service`,
  the real Claude Code and agy); unit tests `linux_sandbox_route_admits_only_the_proxy` and
  `linux_sandbox_route_dials_the_address_this_host_resolved`. Each end-to-end test fails
  without Q93: the relay answers `502 Bad Gateway`.
  `e2e_remote_proxy_named_by_this_hosts_name_service_at_a_non_loopback_address_works_under_default_linux_sandbox`
  resolves the name to a non-loopback address of this host, as on a fleet device, and
  proves another service on that address unreachable from the sandbox; `sandbox-core`
  `test_egress_port_restrictions_narrow_an_admitted_address_to_its_ports` and
  `egress_port_restriction_tests` prove the port restriction itself. macOS (G16):
  `macos_seatbelt_refusal`, unit test `macos_seatbelt_refuses_only_a_sandboxed_launch_without_network`.
- **E35** Q96 (G10, the ACP client): `ah-cli` `agent::remote_llm_proxy::acp_bridge::resolve`
  (the bridged command to the served agent; `SERVED_BRIDGED_AGENTS`), `resolve_with` (the
  bridge resolved once remote mode is on, `direct-agents` applied to `acp` and to the bridged
  agent, the refusals), `RemoteLlmProxyLaunch::served_agent` (the capture session's agent
  and the session's recorded account), `prepare_agent_command` (the bridged agent's
  placeholders and trust variables on the relay that wraps `ah tui acp-client`, its
  configuration located with the session home as `HOME`, `bridged_agent_view`, and its
  version asked of its own CLI only), and `agent::start` (the socket-forwarding path not
  taken in remote mode). Tests: unit tests `acp_bridge::tests` (every served form, package
  runners, unknown and nested-`ah` commands, the agents refused behind the ACP client),
  `the_acp_client_is_served_as_its_bridged_agent`,
  `the_acp_client_without_a_served_bridge_is_refused`,
  `direct_agents_apply_to_the_bridged_agent`, `the_acp_client_is_refused_in_a_guest`,
  `the_bridged_agent_view_has_the_session_home`;
  `crates/ah-cli/tests/remote_llm_proxy_e2e.rs`
  `e2e_remote_proxy_serves_the_acp_client_as_its_bridged_agent` (the real `ah agent start
--agent acp`, relay, `serve-remote` and server, a stand-in `claude-code-acp` that sends one
  request and speaks ACP: the provider sees the proxy host's key, the bridged agent holds
  only the placeholder and the verified CA, and no secret is in its environment, argv,
  ancestors or the device's files) and
  `e2e_remote_proxy_refuses_an_acp_client_without_a_served_bridge` (an unknown command and
  `goose acp`: refused before any capture session or provider connection);
  `crates/ah-cli/tests/held_login_remote_launch_e2e.rs`
  `e2e_real_grok_behind_the_acp_client_runs_on_a_held_login` (the real grok 1.0.52 in its
  ACP mode on the proxy host's held SuperGrok login; `AH_TEST_REQUIRE_REAL_AGENTS=1` turns a
  missing grok into a failure).
- **E36** Q97 (G13, native Windows devices): `llm-api-proxy`
  `remote::credential_pipe` (the pipe's name and its validation, the owner-only security
  descriptor `owner_only_sddl` and the relay's check of it `check_owner_only_sddl`, and
  under `#[cfg(windows)]` `create_credential_pipe`, which `ah` serves from a thread of its
  own, and `read_credential_pipe`, which the relay calls from `raw-tls-mitm-launch`);
  `remote::relay::credential_payload_line` and `credential_line` (the payload and framing the
  Unix FIFO and the Windows pipe share); `ah-cli` `agent::remote_llm_proxy::wrap_in_relay`
  (the pipe's name in `--remote-proxy-credential-fifo`), `windows_agent_refusal` (called by
  `resolve_for_launch` for the served agent on a Windows host), `windows_job_object_refusal`
  (called by the Windows sandbox arm of `agent::start`) and `RelayPlacement::for_launch`
  (`WindowsHost`: no credential shim). Tests run on Linux: `credential_pipe::tests` (5),
  `relay::tests` `credential_payload_line_round_trips`,
  `credential_payload_line_refuses_invalid_credentials`,
  `credential_line_frames_the_first_line`, and in `ah-cli`
  `windows_job_object_refuses_only_a_sandboxed_launch_without_network`,
  `windows_refuses_only_the_agents_that_trust_only_the_system_store`,
  `relay_placement_runs_no_shim_on_windows`, `a_windows_host_falls_back_to_substitution`.
  Windows-only tests, `credential_pipe::windows_impl::tests` (7: a round trip with the shim
  key after which the pipe is gone; a second server instance refused; a second client
  refused while the first is connected; neither end inheritable and the created pipe
  owner-only; `cmd.exe` unable to read the pipe after the relay; a pipe granting Everyone
  refused; non-credential names refused before opening), compile for
  `x86_64-pc-windows-gnu` from Linux (`cargo check --target x86_64-pc-windows-gnu -p
llm-api-proxy -p ah-cli --lib --bins --profile test`, with a Rust toolchain carrying that
  target's standard library and a MinGW-w64 C compiler) but have **not run**: no Windows
  machine was available. Verification the operator runs on a native Windows device, in this
  repository and then on an enrolled device whose `[llm-proxy]` names a working proxy and
  server:
  1. `just test-rust-package-focused llm-api-proxy credential_pipe`: 12 tests pass (5
     platform-neutral, 7 Windows-only), and
     `just test-rust-package-focused llm-api-proxy credential_` passes the three payload
     tests too.
  2. `just test-rust-package-focused ah-cli windows_` and
     `just test-rust-package-focused ah-cli relay_placement_runs_no_shim_on_windows`: all
     pass.
  3. `ah claude --no-sandbox --non-interactive "say hi"`: the turn completes; the proxy host's capture log
     records it under the launch's capture session. While it runs,
     `Get-CimInstance Win32_Process -Filter "Name like 'llm-api-proxy%'" | Select-Object CommandLine`
     shows `--remote-proxy-credential-fifo \\.\pipe\agent-harbor-relay-credential-` and 32
     hex digits, and no `ahpx_` token; the agent's environment (Process Explorer,
     Environment tab) holds `HTTPS_PROXY` at the loopback relay and no device token.
  4. `ah claude --non-interactive hi` (the default sandbox, no `--allow-network`): fails before the agent
     starts with `remote mode cannot run in the default Windows sandbox`, naming
     `--allow-network` and `--no-sandbox`.
  5. `ah claude --allow-network true --non-interactive hi`: the turn completes with the relay inside the
     job object (the owner-only pipe admits it).
  6. One turn each of `ah codex --no-sandbox --non-interactive hi` and `ah grok --no-sandbox --non-interactive hi`: both complete on
     the proxy host's accounts.
  7. `ah agy --no-sandbox --non-interactive hi`: fails before anything is opened with `` `agy` verifies TLS only against the
Windows certificate store``, naming `llm-proxy.direct-agents`.
