# Remote LLM Proxy

> **Status:** ✓ Implemented — milestones M0-M5 of
> [2026-10-16-Remote-LLM-Proxy.milestones.org](../milestones/2026-10-16-Remote-LLM-Proxy.milestones.org).
> The open points were resolved conservatively there (decisions Q1-Q16),
> pending confirmation by the spec owner. ✓ Single-holder ownership of
> rotating subscription logins (Codex ChatGPT, `grok login`) is implemented,
> see [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md) (decisions Q17-Q27): the proxy side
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
> itself, while the device's agy runs with a placeholder. ✓ The proxy host
> selects the account of an unnamed capture session with the multi-account
> selection policy, keeps it durably per session, waits limits out and
> switches accounts at runtime, and enforces a session's repository LLM
> policy (decisions Q33-Q38,
> [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md);
> gaps G1 and G12 closed). ✗ Coverage is
> incomplete: [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md) lists, per agent and launch path, what
> the proxy serves, and the gaps against the requirement that credential
> management, account selection and rollover work for every agent `ah`
> launches ([RLP-AREQ1](#rlp-areq1-every-agent-ah-launches-is-covered)). 🚧 The
> requirements RLP-AREQ2 to RLP-AREQ4 of 2026-10-23 are implemented and await
> their verification on a Mac; ⚠ RLP-AREQ6 is implemented except for provider
> restrictions on Goose and Qwen Code accounts; 🚧 RLP-AREQ5 is
> implemented for host-network devcontainers and local QEMU VMs through a
> per-session guest relay on the host (decisions Q63-Q66), verified in a real
> container and a real QEMU/KVM guest. ✓ Four gaps found deploying the proxy to a fleet are closed
> (decisions Q49-Q52): a host whose vault is a copied `umk.json` becomes the
> vault device by `device enroll`, `push --include-rotating` never seals a
> rotating login for every device, an agy or Gemini CLI login pushed from
> another device carries its OAuth client, and the Linux packages link the
> Secret Service for proxy CA keys. ✓ No rotating login is sealed for every
> device on any store, by `add`, `mint`, `push` or `sync`, and copies sealed
> before are never uploaded or materialized again; `share` refuses one
> (decisions Q59-Q61, gap G15). ✓ A headless Linux proxy host keeps its CA
> key as an encrypted systemd credential that other users cannot read and
> that still lets the proxy start after a reboot (decision Q62).
> ✓ A rotating login already stored in the proxy's store without custody (the
> FC8 case) is adopted in place by `push --include-rotating` run there, narrowed
> by `--account` (decision Q80).
> ✓ Goose's API-key providers and its ChatGPT and SuperGrok logins (held), Qwen
> Code's API keys and Copilot CLI's GitHub tokens are served, and the
> Antigravity GUI is refused in remote mode (decisions Q53-Q57, gap G9;
> Goose's Gemini and Copilot providers stay open). ☐ Approved 2026-10-26, not
> yet implemented: the vault becomes the one registry of every account, held
> logins included, so every enrolled device lists and manages them
> ([Vault-Account-Registry.md](Vault-Account-Registry.md), VAR-AREQ1,
> decisions Q67-Q79). ☐ Revision approved 2026-10-27, being implemented: each account
> is listed with the credentials minted in it, so several devices, the proxy
> host among them, use one account at once with a credential each
> ([Vault-Account-Credentials.md](Vault-Account-Credentials.md), VAR-AREQ2,
> decisions Q81-Q92). ✓ Both `serve-remote` and `proxy` expose their inner
> state (`/status`) and Prometheus metrics (`/metrics`) on an admin surface
> whose authentication is disjoint from every session credential, disabled
> unless configured (decision Q110,
> [§ Observability: the admin surface](#observability-the-admin-surface)).
> Every decision is indexed
> in [§ Decisions](#decisions).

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

## Authoritative Requirements

Decisions of the operator, 2026-10-23. They change only by the operator's
decision ([Spec-Driven-Development.md § Authoritative Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).

### RLP-AREQ1: Every agent `ah` launches is covered

✗ Not met; the open gaps are G3-G11 and G13 of
[Remote-LLM-Proxy-Coverage.md § Gaps](Remote-LLM-Proxy-Coverage.md#gaps)
(account selection and rollover through the proxy, G1, is closed for every
agent the proxy has accounts for; Claude Code's subscription login, G2, is
closed on Linux and its macOS run is part of G3; G11 is closed for
host-network devcontainers and local QEMU VMs, and stays open for the guests
and agents it refuses).

Credential management, account selection and account rollover work for every
provider and every agent that `ah` launches, including when remote mode is
on. An agent that is served only through `llm-proxy.direct-agents` or
`llm-proxy.unserved-agents = "direct"` counts as **not covered**.

- _Rationale:_ an agent outside this machinery runs on whatever login the
  device has, with no fleet-wide custody, selection or rollover.
- _Observed:_ every agent row of
  [Remote-LLM-Proxy-Coverage.md § Agents](Remote-LLM-Proxy-Coverage.md#agents)
  is served, with selection and rollover, by launch tests that set neither
  key.

### RLP-AREQ2: On macOS, installing Agent Harbor makes the proxy CA trusted

🚧 Implemented; the macOS tests and the installer hook await a run on a Mac,
and the DMG drag-install and Nix paths have no installer step yet. Design:
[Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody).

On macOS, once Agent Harbor is installed, the agents `ah` launches trust the
local proxy's CA, and on an enrolled device the remote proxy's CA, including
agents that verify only against the system's trust settings. Installation
establishes this trust (the repair command of RLP-AREQ4 restores it); a
launch never modifies the trust settings.

- _Rationale:_ Go-based agents ignore per-process trust on macOS (Q11), so
  without system trust the proxy cannot serve them; a launch that changed
  trust would be an unannounced privileged change.
- _Observed:_ on a freshly installed macOS device, a client that verifies
  only against the system trust settings completes TLS through the local
  proxy and through an enrolled remote proxy; the trust settings are
  identical before and after a launch.

### RLP-AREQ3: No other application can obtain a proxy CA private key

🚧 Implemented; the macOS Keychain tests await a run on a Mac. Design:
[Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody).

The private key of every proxy CA Agent Harbor creates (the local proxy's,
and the remote proxy's on the proxy host) is usable only by Agent Harbor's
own binaries, so a trusted proxy CA cannot be used to impersonate websites.
The CA stays name-constrained to the hosts the proxy intercepts and its own
public names.

- _Non-negotiable constraint:_ the key is protected like Agent Harbor's
  other secrets, by the mechanism that holds the chat-history master key
  ([Encrypted-Chat-History-Database.md § Key storage](Encrypted-Chat-History-Database.md#key-storage)):
  on macOS the Keychain, with access limited to the Agent Harbor binaries;
  on Linux the same OS-store-first policy, which keeps the key in the
  Secret Service (`keyring_core` with `dbus-secret-service-keyring-store`).
  The name constraints are kept.
- _Rationale:_ a trusted root whose key another program can read lets that
  program intercept the user's traffic; name constraints bound what a
  leaked key impersonates, custody keeps it from leaking.
- _Observed:_ on macOS a same-user binary that is not Agent Harbor cannot
  read the key without a visible prompt, and no CA key file remains on disk
  after installation or repair; every proxy CA carries a critical
  name-constraints extension.
- _Known limit:_ the Linux Secret Service does not bind an item to an
  application, so on Linux the outcome holds only as far as KC-AREQ1 does
  ([Sensitive-Store-Key-Custody.md § Local custody](Sensitive-Store-Key-Custody.md#local-custody-per-os-app-binding)).
  Where no Secret Service exists (typically a headless proxy host), or the
  build does not link it, the OS-store-first policy falls back to an
  owner-only key file (`ca-key.pem`, `0600`) that any process of the same
  user can read; there the outcome does not hold, and `ah health` reports
  the file with the cause (RLP-AREQ4). The Nix packages for Linux link the
  Secret Service (Q52). A headless Linux proxy host meets this requirement
  with an encrypted systemd credential of a `serve-remote` unit running
  under a user of its own (Q62,
  [Remote-LLM-Proxy-Trust.md § A headless Linux proxy host](Remote-LLM-Proxy-Trust.md#a-headless-linux-proxy-host)):
  there no process of another user except root can read the key, and the
  service still starts unattended after a reboot; the boundary is that user
  id, not the binary.

### RLP-AREQ4: A privileged repair command, named by `ah health`

🚧 Implemented; the privileged macOS steps await a run on a Mac. Interface:
[CLI/repo.md § ah health fix-proxy-trust](CLI/repo.md#ah-health-fix-proxy-trust).

A privileged repair command under `ah health` installs or repairs
RLP-AREQ2 and RLP-AREQ3 on the device it runs on, including moving a CA key
stored in a file into the OS secret store and deleting the file copy after
the operator confirms. It explains each change before making it, and obtains
the administrator authorization a trust change needs through the OS's own
authorization dialog, shown to the user at the device's screen (on macOS
without root, decision Q107). Plain
`ah health` reports a broken or incomplete setup and names that command.

- _Rationale:_ trust and custody can break after installation (a CA
  rotation, a device enrolled later, an older installation that stored the
  key in a file), and the launch may not repair them (RLP-AREQ2).
- _Observed:_ on a device with an untrusted CA or a file-stored CA key,
  `ah health` names the command; after running it and confirming, both
  checks pass and the key file is gone.

### RLP-AREQ5: Devcontainer and VM guests are served by the relay on the host

🚧 Implemented for a host-network devcontainer and a local QEMU VM
(decisions Q63-Q66); other guest channels and the agents listed there are
refused. Design:
[Remote-LLM-Proxy-Launch.md § Devcontainer and VM guests](Remote-LLM-Proxy-Launch.md#-devcontainer-and-vm-guests).

An agent that `ah` runs in a devcontainer or VM guest is served by the remote
proxy through the device relay on the host. No device proxy token and no
real provider credential enters the guest.

- _Rationale:_ the guest is a separate, less trusted environment; keeping
  the token and the credentials on the host keeps them out of its reach.
- _Observed:_ a devcontainer launch and a VM launch through the proxy
  complete a request, and the guest's files, environment and process
  arguments contain neither the device token nor a real credential.

### RLP-AREQ6: Sessions under a repository LLM policy are served in remote mode

⚠ Partial: a policy that restricts providers refuses every Goose and Qwen
Code account, whose provider is per account
([Remote-LLM-Proxy-Goose-Qwen-Copilot.md § Not served](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#not-served));
every other agent is served (G12 closed). Design:
[Credentials-Management.md § Repository LLM policy in remote mode](Credentials-Management.md#-repository-llm-policy-in-remote-mode)
and [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md#the-portable-policy)
(decisions Q35-Q36).

A session whose repository LLM policy restricts providers or accounts runs in
remote mode. The policy holds for the proxy host's accounts as
[RAR-AREQ2, RAR-AREQ3, RAR-AREQ4, RAR-AREQ6 and RAR-AREQ8](Credentials-Management.md#authoritative-requirements-rar-areq1rar-areq8)
(with RAR-AREQ1 for provider restrictions) define it for a device's own
accounts: at account selection, on runtime switching and wait-out, and in
auxiliary calls. The session is refused only when no account of the proxy
host satisfies the policy.

- _Rationale:_ refusing such sessions would keep exactly the governed
  (proprietary) work away from the fleet's shared accounts.
- _Observed:_ a remote-mode launch under a restricting policy is served by
  a permitted proxy-host account, never switches to a forbidden one, and is
  refused with the policy error when the proxy host has no permitted
  account.

### RLP-AREQ7: An account its organization refuses is tracked until its access returns

✗ Not met. Design:
[Remote-LLM-Proxy-Account-Selection.md § The organization refusal](Remote-LLM-Proxy-Account-Selection.md#the-organization-refusal)
and [§ Tracking a refusal to its resolution](Remote-LLM-Proxy-Account-Selection.md#tracking-a-refusal-to-its-resolution).

Operator, 2026-11-07: "simeon paunov has an unpaid invoice and its
subscription has been paused. We should be able to somehow detect this
state and track the resolution"; 2026-11-08, approving the proposal that a
successful re-check ends the mark by itself.

An account whose provider refuses it for a reason outside the fleet (its
organization turned subscription access off, or the subscription is paused)
stops being given to sessions from its first refusal, and the operator can
see, without asking any session, which accounts are refused, since when,
when they were last re-checked and what the operator noted about the cause.
When the access returns, the account serves again without operator action,
and the episode's start, end and how it ended stay visible for a month.

- _Rationale:_ on 2026-11-07 two refused accounts kept being handed out and
  stalled at least four launches, and nothing showed the operator that they
  were refused or told anyone when they were fixed.
- _Observed:_ against a fixture provider that refuses an account and later
  serves it, the account leaves selection at the first refusal, the
  re-check finds the return within one interval and the account is selected
  again; the refusal and its resolution appear in `ah credentials status`,
  the metrics and the Grafana table, and the alert fires while it is
  refused.

### RLP-AREQ8: Luna fallback is a user setting the proxy applies only at exhaustion

✗ Not met. Not designed yet; the decision came out of
[Credentials-Management.md § Operator decisions](Credentials-Management.md#mas-operator-decisions) (OD-30).
`[status:proposed]` until the operator confirms the wording.

Operator, 2026-11-14: "this feature sounds like something that the user of agent harbor should control with a
separate knob (whether they want to be switched to luna when all OpenAI accounts are exhausted). In the proxy, we
should remove it until all accounts are really exhausted and add it back then if the user configuration asks for
it. The user configuration should obviously be consulted as well when launching codex in the first place. This
makes the enabled case a bit tricky to handle as codex will think the feature is enabled while our proxy will
actively drop it from the requests until it's really necessary."

Whether a Codex session falls back to OpenAI's Luna Reserve once its ordinary usage is blocked is a setting of the
user of Agent Harbor. When the setting is off, no Codex request reaches the provider with the Luna Reserve opt-in
(`x-openai-codex-luna-reserve: 1`). When it is on, Codex is launched with the feature enabled, and the proxy
withholds the opt-in from every Codex request while any OpenAI account of the fleet can still serve, and passes it
only once every OpenAI account is really exhausted.

- _Rationale:_ the opt-in makes the provider record an experiment exposure for the account and moves a session onto
  a different model, which the user should choose; an account's own limit is not "every account exhausted", so
  sending the opt-in while another account could serve spends the fallback early and records the exposure for
  nothing. The selection and reset-credit mechanisms of Credentials-Management.md never send it from a passive read.
- _Observed:_ against a fixture provider, with the setting on, a Codex session on a fleet with one serving account
  carries no opt-in header on any request, the same session carries it on the first request after the last
  account is exhausted, and with the setting off it never carries it; Codex's own state shows the feature enabled in
  the first two cases; the decision to pass or strip is an audit event and a metric.

### RLP-AREQ9: `agy`'s cloud Remote Agents (`aicode.googleapis.com`) and Remote Control RPCs are served by the remote proxy

🚧 Implemented and verified hermetically for unary, server-streaming and
bidirectional gRPC, agy's voice RPCs included (approved 2026-12-14 and
2026-12-15, operator decisions; M1–M3). The live
observation below awaits the rotation of the proxy CA on
the fleet's proxy host, because a CA generated before RLP-AREQ9 does not
permit `aicode.googleapis.com` (it then refuses that host with
`remote_proxy_ca_rotation_required` and keeps serving `agy`'s Cloud Code
hosts). Plan: [2026-12-14-Agy-Remote-Proxy-Aicode.milestones.org](../milestones/2026-12-14-Agy-Remote-Proxy-Aicode.milestones.org).
Design: [Remote-LLM-Proxy-Google-Logins.md § Serving without custody](Remote-LLM-Proxy-Google-Logins.md#serving-without-custody);
the paths admitted on `aicode.googleapis.com`:
[LLM-Request-Capture.md § Remote proxy service](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote), "Path allowlist".

`aicode.googleapis.com` (used by `agy --remote-agent`,
`/google.gca.aicode.v1main.JetskiRemoteAgentProxyService/*`) is included in
`agy`'s intercepted provider hosts and receives the same proxy-side Google
OAuth credential injection as `agy`'s Cloud Code hosts, and Antigravity's
Remote Control RPCs (`/v1internal:listInstances`,
`/v1internal:connectInstance`, `/v1internal:proxyCommand`) are admitted on
`agy`'s Cloud Code hosts rather than denied in `CLOUD_CODE_DENIED`, so
launching and managing Antigravity cloud and Remote Control sessions works
under remote-proxy / held-login mode without opting `agy` out via
`llm-proxy.direct-agents` or bypassing `ah`. Credential-minting,
device-revocation, web-push, and global user-settings-write methods remain
denied, on `aicode.googleapis.com` as on the Cloud Code hosts. gRPC
responses reach the agent with their trailers (`grpc-status`,
`grpc-message`), and a gRPC client's `te: trailers` reaches the upstream.
`aicode.googleapis.com` is an optional CA host, like the auth hosts
(decision Q26): a CA from before RLP-AREQ9 keeps serving every other host.
Bidirectional gRPC streaming over HTTP/2 is part of this requirement, so
`agy`'s voice RPCs on `aicode.googleapis.com` (`StreamVoice`,
`StreamAudioTranscription`, `PredictionService/BidiGenerateContent`) work
too (operator, 2026-12-15): the MITM streams a gRPC request's DATA frames
upstream as they arrive, so the answer to a voice call's first message
reaches `agy` while its request stream is still open. Credential-minting
methods and a login without the `aicode` scope are refused on the request
head, before anything is forwarded, as for every other call.

- _Rationale:_ `agy --remote-agent` and `agy --remote-control` are built-in
  Antigravity CLI workflows; leaving `aicode.googleapis.com` outside the
  proxy's intercepted set tunnels the held-login placeholder Bearer token
  straight to Google (`401 UNAUTHENTICATED`), and denying Remote Control
  RPCs forces the operator off the proxy to manage remote sessions.
- _Verified:_ `e2e_remote_proxy_aicode_grpc_http2_injection` and
  `a_ca_from_before_aicode_keeps_serving_cloud_code_and_names_the_rotation`
  (`crates/llm-api-proxy/tests/remote_google_login.rs`): unary and
  server-streaming gRPC over HTTP/2 through the real device relay and
  `serve-remote`, the real access token upstream, trailers intact, the
  refusals, and the per-host CA rule.
- _Observed:_ an `agy --remote-agent` launch through the remote proxy
  (without `llm-proxy.direct-agents`) connects to `aicode.googleapis.com`
  through the relay, receives the proxy-injected Google OAuth access token
  over HTTP/2 gRPC, and creates and runs a cloud conversation without
  `401 UNAUTHENTICATED`; Remote Control RPCs (`listInstances`,
  `connectInstance`, `proxyCommand`) pass the Cloud Code path policy while
  minting/revocation/settings-write methods stay refused `403`.

## Documents

| Document                                                                           | Holds                                                                                                                                                      |
| ---------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| This file                                                                          | Requirements, the proxy service, the decision index, the key integration tests                                                                             |
| [Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md)                       | Per agent and launch path, what the proxy serves; the gaps G1-G14 against RLP-AREQ1; the evidence E1-E18                                                   |
| [Remote-LLM-Proxy-Usage-Metrics.md](Remote-LLM-Proxy-Usage-Metrics.md)             | Token counts by type, list-price dollars and rate-limit headroom as Prometheus series (RUM-AREQ1-5); proposed                                              |
| [Remote-LLM-Proxy-Trust.md](Remote-LLM-Proxy-Trust.md)                             | Device proxy tokens, CA distribution and the name constraints a device accepts, CA trust and key custody (RLP-AREQ2-4); decisions Q11, Q26, Q28-Q30, Q62   |
| [Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md)                           | `ah <agent>` in remote mode: the device relay, per-agent scope, refusals, guests (RLP-AREQ5); Q31, Q63-Q66                                                 |
| [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)                 | Single-holder ownership of rotating logins: the holder record, the proxy's refresh and journal, failure codes; decisions Q10, Q17, Q21, Q23, Q24           |
| [Remote-LLM-Proxy-Held-Login-Custody.md](Remote-LLM-Proxy-Held-Login-Custody.md)   | How a login reaches the proxy host, retiring the other copies, sync of held logins, adoption; decisions Q18, Q19, Q22, Q25, Q80                            |
| [Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md)   | What the device's agent runs with for a held login, the auth-host interception, how the agents refresh; decisions Q20, Q27                                 |
| [Remote-LLM-Proxy-Google-Logins.md](Remote-LLM-Proxy-Google-Logins.md)             | agy's and Gemini CLI's Google logins, served without custody; decisions Q32, Q48                                                                           |
| [Remote-LLM-Proxy-Cursor.md](Remote-LLM-Proxy-Cursor.md)                           | Cursor API keys exchanged on the proxy host, Cursor logins without custody, the device's placeholder exchange, the Cursor GUI; decisions Q45-Q47           |
| [Remote-LLM-Proxy-Goose-Qwen-Copilot.md](Remote-LLM-Proxy-Goose-Qwen-Copilot.md)   | Goose and Qwen Code keys bound to their provider or endpoint, Copilot CLI's GitHub tokens, the Antigravity GUI; decisions Q53-Q56                          |
| [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)     | Proxy-side account selection, session affinity, runtime switching and wait-out, the portable repository LLM policy (RLP-AREQ6); decisions Q33-Q38, Q94-Q95 |
| [Vault-Account-Registry.md](Vault-Account-Registry.md)                             | ☐ Approved: the vault as the one account registry (VAR-AREQ1), held entries, holder status, the custodian store, migration; decisions Q67-Q79              |
| [Vault-Account-Credentials.md](Vault-Account-Credentials.md)                       | ☐ Approved revision: accounts and the credentials minted in them (VAR-AREQ2), identity, objects, status, merge, custody; Q81-Q84, Q87, Q88, Q92            |
| [Vault-Account-Credentials-Operations.md](Vault-Account-Credentials-Operations.md) | ☐ Approved: minting a credential in an account, limits and selection per account, retire and remove at both levels, CLI; Q85, Q86, Q89, Q90                |
| [Vault-Account-Credentials-Migration.md](Vault-Account-Credentials-Migration.md)   | ☐ Approved: migration of the current deployment into accounts with credentials, and the verification of the two-level model; Q91                           |
| [Unified-Capture-Path.md](Unified-Capture-Path.md)                                 | ☐ Planned: one transparent capture path for local and remote mode (UCP-AREQ1, UCP-AREQ2); open UCP-Q1-Q3                                                   |

Related: [LLM-Request-Capture.md](LLM-Request-Capture.md) (the `serve-remote`
and device-relay interfaces), [Credentials-Management.md § Remote proxy accounts](Credentials-Management.md#remote-proxy-accounts)
(which account the proxy presents), [CLI/server.md](CLI/server.md)
(`ah servers proxy`), [Configuration.md § `[llm-proxy]`](Configuration.md#llm-proxy-section).

## The proxy service

`llm-api-proxy serve-remote` runs the MITM proxy as a service:

- **Listener:** HTTPS-proxy style (`CONNECT` plus TLS interception for the
  routed provider hosts), and base-URL style for agents configured with a base
  URL (`ANTHROPIC_BASE_URL`). TLS on the listener itself, so device-to-proxy
  traffic is encrypted even on an untrusted network.
- **CA:** generated on first start, kept on the proxy host (its key in the
  OS secret store, RLP-AREQ3), and rotated on request. The CA is
  **name-constrained** (RFC 5280 §4.2.1.10)
  to the hosts the proxy intercepts (`api.anthropic.com`,
  `chatgpt.com`, `api.openai.com`, `generativelanguage.googleapis.com`,
  `api.x.ai`, …, the token endpoint hosts of the logins the proxy
  refreshes, `auth.openai.com`, `auth.x.ai` and `oauth2.googleapis.com`,
  and agy's identity host `www.googleapis.com`). A leaked key then cannot impersonate other sites to the
  devices that trust it. The route table and the constraint list are generated
  from one source, so they cannot drift.
- **Upstream credentials:** resolved from the proxy host's credential
  registry per request, for the account the proxy host selected for the
  capture session (or the device named) within the session's repository LLM
  policy ([Credentials-Management.md](Credentials-Management.md#remote-proxy-accounts),
  [Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).
  Placeholder credentials sent by the agent are replaced, never forwarded.
  The credential is presented only for the requests on its host's
  allowlist (inference and the normal operation of a session); every other
  request, a credential-minting or account endpoint among them, is refused
  `remote_proxy_path_refused` and not forwarded (Q42,
  [LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote)).

How devices authenticate and trust the CA is in
[Remote-LLM-Proxy-Trust.md](Remote-LLM-Proxy-Trust.md); how a launch uses the
proxy, and what it refuses, is in
[Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md).

## Client authentication of the forwarding proxy

`llm-api-proxy proxy`, the plain-HTTP forwarding proxy (base-URL clients,
`/prepare-session` sessions, `--backends` local inference), spends its
provider key (`--api-key`, the provider's environment variable) and its
backends for whoever it serves. Who that may be is `--client-auth <MODE>`:

| Mode                  | Meaning                                                                                                                                               |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| (not given)           | No authentication, on a loopback `--host` only. A non-loopback `--host` (`0.0.0.0`, `::`, a LAN address) is a start failure naming the token modes.   |
| `token-file:<PATH>`   | One bearer token in a file owned by this user with no group or other permission bit, as `--admin-auth token-file` (a `0644` file is a start failure). |
| `token-hashes:<PATH>` | `<sha256-hex> <label>` per line, the format of the admin and device token files, read into a table of its own.                                        |
| `none`                | No authentication, said by name, on a loopback `--host` only: on a non-loopback `--host` it is the same start failure as not giving the flag.         |

A non-loopback `--host` therefore always needs `token-file` or `token-hashes`:
the proxy never serves its provider key or backends to a network without
authentication, and there is no flag that makes it.

`--host` is an IP address; whether it is loopback is decided on the address
(`127.0.0.0/8`, `::1`), so a wildcard or an IPv4-mapped address counts as
non-loopback. A token file that does not load is a start failure, never an
open proxy.

Under a token mode every route of the proxy's port except liveness
(`/health`) and the admin routes (which keep `--admin-auth`) needs a client
credential, checked before any handler, so a refused request reaches neither
a provider nor a backend:

- **Client token.** `Proxy-Authorization: Bearer <token>`,
  `Authorization: Bearer <token>` or `x-api-key: <token>` (what base-URL
  OpenAI and Anthropic clients send as their API key). When
  `Proxy-Authorization` is present it alone decides, so an agent's own key
  in `Authorization` beside it is left alone. Two `Proxy-Authorization`
  headers, another scheme, or an empty, over-long or non-printable token are
  refused. Tokens are compared by SHA-256 digest in constant time and never
  logged.
- **Prepared session key.** A key that names a session an authenticated
  client prepared through `/prepare-session` (and has not ended or expired)
  authenticates that session's requests, so an agent configured with only its
  session key keeps working. It is not a client token: `/prepare-session` and
  `/end-session` need a client token, and an unknown, ended or expired key is
  refused rather than served with the proxy's provider key.

Because a session key is then a credential, `/prepare-session` under a token
mode refuses a key estimated below 128 bits `400` `session_key_too_weak`:
a key whose groups (split at `-`, `_`, `.`, `:`, `/`) are hexadecimal
digits in any case after any leading letters-only groups
(`sk-session-<32 hex digits>`, `SK_SESSION_<HEX>`, a dashed UUID) counts 4
bits a digit and nothing for the prefix or the separators; any other key counts its length
times the bits of the alphabet its characters come from (lowercase,
uppercase, digits, other); a key (or body) of fewer than 10 distinct
characters counts zero. It refuses short, small-alphabet and repetitive
keys; it cannot prove randomness, so a key must come from a secure random
source (the launcher's `sk-session-<32 hex digits>` does). A Responses
WebSocket (`GET /v1/responses`) opened with a session's key belongs to that
session: each turn re-checks it, and once the session has ended or expired
the turn is refused with an `error` frame of code `session_ended` and the
connection closes, never falling back to the proxy's provider key.

A prepared session expires once unused for `--session-idle-timeout <SECONDS>`
(default three days), each session by its own idle clock, and at the latest
`--session-max-lifetime <SECONDS>` (default thirty days) after it was
prepared, however busy; `/prepare-session` answers with that upper bound as
`expires_at`. Its next lookup finds it expired, and a sweep every half of the
shorter limit (at most hourly) removes it even when nobody asks for it again
(INFO `llm_proxy_sessions_expired`). Either limit is at most a hundred years
(3,155,760,000 seconds); a larger value on the command line is a start
failure naming the flag, and one in a configuration file is taken as that
bound, so `expires_at` is always a date.

A request the gate admitted by a prepared session's key carries that
session with it into routing, also into the task of its WebSocket
connection or Cursor stream: it is refused once that session is gone, even
when the proxy no longer remembers its key as ended.

The proxy remembers the keys of ended and expired sessions (by SHA-256
digest, for the maximum lifetime, or until the key is prepared again; at
most 65,536 of them, the oldest given up first). A request routed by such a
key is refused, wherever it is in its life: a body that finishes arriving
after its session ended, each round of a multi-round Cursor `RunSSE` turn,
and each WebSocket turn. A Responses WebSocket upgrade or a Cursor `RunSSE`
turn that names such a key is refused `401` (`session_ended`) before the
protocol switch or the stream. Such a request reaches no local backend and no
provider: it is never served with the proxy's own provider key.

This holds on every listener, an open loopback proxy without
`--client-auth` included. At a provider, a session's requests use only the
provider and key of that session. The session manager takes its locks in one
documented order, so concurrent prepares, lookups, ends and sweeps cannot
deadlock.

Every header value carrying a client token the request presented is removed
before the request is routed, in whatever header and however many times it
appears, and `Proxy-Authorization` is never forwarded: the client token
reaches no provider and no backend. Other values, a prepared session key
included, are kept.
A refusal is `401` with `WWW-Authenticate: Bearer realm="agent-harbor-llm-proxy"`
and the JSON code `client_auth_required` (no credential) or
`client_token_invalid` (anything else). An admin token presented on a client
route stays `403` `admin_token_not_a_session_credential`, decided before the
client check; a client token never opens the admin surface.

<a id="forwarding-proxy-listener-bounds"></a>**Listener bounds.** The
proxy's port limits what connections can hold of it, in every mode, with the
values of the `serve-remote` listener
([LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-listener-bounds))
where both have the bound. A request is admitted when it passes the client
check (without `--client-auth`, when it is for any route but the admin ones
and `/health`). Each request is judged on its own: a connection stays open for
its admitted requests, whatever else it carried.

- Until its first admitted request a connection holds one of 256 slots. It
  must send its first request head within 10 seconds, and is closed at the
  latest 30 seconds after that head.
- After that, a connection is closed once it has had no admitted request open
  for 120 seconds. While one is open, from its admission to the end of its
  answer, its connection has no deadline, so a streamed answer lasts as long as
  it needs; a WebSocket, offered over HTTP/1.1 only, keeps its connection open
  until it closes.
- A request that is not admitted (a refusal, `/health`, an admin route) moves
  no deadline. Over HTTP/1.1 it is answered `connection: close`, on any
  connection.
- A request's body must arrive within 120 seconds of its head, or the request
  is answered `408`.
- All connections together, WebSockets included, hold at most 4096 slots.

Both numbers of slots are the listener's, shared by all its clients, and count
connections: the requests that one HTTP/2 connection carries at once share its
slot. At start the proxy raises its soft descriptor limit (`RLIMIT_NOFILE`)
to two descriptors for each slot and 128 more, as far as the hard limit
allows. Where that is too low, it keeps the 128 and holds as many slots as
fit in the rest, at most half of them for connections without an admitted
request, and logs WARN `llm_proxy_slots_lowered` once.

The caps hold for the proxy as a whole, not for each client.

A connection over either number of slots is closed at accept, and a deadline
that passes with no request to answer closes the connection without one. The
bounds have no option of their own. They do not cover the separate
`--admin-listen` socket. A client that stops reading its answer keeps that
request open, and with it the connection and its slot, until it reads on or
disconnects.

Client tokens are read once, at start: adding or removing one takes a restart
of the proxy, which also ends every prepared session. A prepared session can
be ended at any time (`/end-session`).

The listener is plain HTTP, so on a non-loopback `--host` a token mode logs a
WARN that tokens cross the network in clear; use it on a trusted network or
behind TLS termination. Within the listener bounds, a loopback proxy without
`--client-auth` serves every local client without a token, which is what `ah`
and the in-repository launchers rely on.

## Observability: the admin surface

An operator needs to see what a running proxy holds — its CA, its capture
sessions and their load, every account's health and limits, the switching
state, the server ingest — and to scrape it into Prometheus. That view is the
**admin surface**: a fixed set of read-only routes with an authentication of
their own (decision Q110). It is implemented by `crate::admin` (the
authentication and the exposition writer), `crate::remote::observability`
(`serve-remote`'s document) and `crate::proxy_admin` (`proxy`'s).

### Routes

| Route                                                   | Who may read it           | `serve-remote` main listener | `proxy` port, any `--admin-listen` |
| ------------------------------------------------------- | ------------------------- | ---------------------------- | ---------------------------------- |
| `GET /.well-known/agent-harbor/health`, `GET /health`   | anyone                    | well-known form only         | both forms                         |
| `GET /.well-known/agent-harbor/status`, `GET /status`   | as `--admin-auth` decides | well-known form only         | both forms                         |
| `GET /.well-known/agent-harbor/metrics`, `GET /metrics` | as `--admin-auth` decides | well-known form only         | both forms                         |

- **Liveness** answers `{"status":"ok", ...}`; on `serve-remote` it also
  carries the CA's `sha256` and `not_after` (as `ca.sha256` and
  `ca.not_after`, the names `proxy-ca.json` already publishes them under).
  Nothing else is public.
- **Status** answers the inner state as JSON (below).
- **Metrics** answers the same state in the Prometheus text exposition format
  0.0.4 (`Content-Type: text/plain; version=0.0.4; charset=utf-8`,
  <https://prometheus.io/docs/instrumenting/exposition_formats/#text-based-format>),
  rendered from the status document so the two cannot disagree.
- Only `GET` is answered (`405` otherwise); a request body is never read; a
  query string is ignored.
- On `serve-remote` the routes are answered **before** the device-token check
  and instead of it, inside the listener's TLS. On `proxy` they are merged
  outside the session routes' CORS layer and traffic capture, so an admin
  answer is never recorded in a session's AHR file.

### Authentication, separate from session credentials

The credentials that launch and run agent sessions never open the admin
surface, and an admin credential never launches or carries a session:

- **Device tokens** (`Proxy-Authorization`, the `DeviceTokenVerifier`),
  **session API keys** (`/prepare-session`'s `api_key`) and the forwarding
  proxy's **client tokens** (`--client-auth`) are for sessions only.
  The admin check never consults the device verifier (so an admin token never
  reaches the server's introspection endpoint either); a device token or a
  session key presented on an admin route is an unknown token: `401` with a
  `Bearer realm="agent-harbor-llm-proxy-admin"` challenge.
- **Admin tokens** are refused on every session endpoint with `403`
  `admin_token_not_a_session_credential`, before the device verifier or the
  session lookup sees them: `CONNECT`, base-URL requests,
  `/capture-sessions` and the credential-shim link on `serve-remote`;
  `/prepare-session` (its `api_key`) and every LLM route (`Authorization`,
  `Proxy-Authorization`, `x-api-key`) on `proxy`. This holds even when an
  operator lists the same value in the device token file.

`--admin-auth <MODE>` (on `proxy` also the `admin` section of the proxy
configuration, `admin: { mode: token-hashes, path: ... }`) selects the mode:

| Mode                  | Meaning                                                                                                                                                                                                                   |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `disabled` (default)  | The status and metrics routes answer `404` `admin_surface_disabled` everywhere (fail closed). Liveness stays public.                                                                                                      |
| `token-file:<PATH>`   | One bearer token in a file owned by this user with no group or other permission bit, as the server service token (a `0644` file is a start failure). Alias: `--admin-token-file <PATH>`.                                  |
| `token-hashes:<PATH>` | `<sha256-hex> <label>` per line — the device token file's format, read into a separate table — so the host holds no usable admin token.                                                                                   |
| `none`                | No authentication, on the `--admin-listen` socket only, which must be a loopback address. Only when asked for by name, and only with a loopback `--admin-listen` (without one, or with another address, a start failure). |

The token is presented as `Authorization: Bearer <token>`, or as
`Proxy-Authorization: Bearer <token>` on the proxy port. Two credential
headers, another scheme, or an empty, over-long or non-printable token are
refused `401`. A file that does not load is a start failure, never a disabled
or open surface; tokens are compared by SHA-256 digest and never logged.
A refusal is logged with the device id the presented credential resolved to,
or, for a credential the proxy does not know, the first 8 hex characters of
its SHA-256 digest, so repeated attempts with one credential can be grouped
(operator decision of 2026-11-04,
[Fleet-Observability.md](Fleet-Observability.md) FOBS-AREQ13; ☐ planned). The
status documents and the metrics still carry neither.

`--admin-listen <ADDR:PORT>` (`server.admin_listen` in the proxy
configuration) adds a plain-HTTP socket serving the admin routes, in both
spellings, and nothing else (`404` for every other path). It needs an enabled
mode: `--admin-listen` with the surface disabled is a start failure. Under a
token mode the routes are served on the main listener too; under `none` they
are served on the `--admin-listen` socket only, and the main listener answers
them `404` `admin_surface_disabled`, so an unauthenticated scrape target never
opens the device-facing listener.

The admin socket is plain HTTP, so a token mode refuses a non-loopback
`--admin-listen` at start: the admin token is never sent in clear over a
network. A collector on another host reaches the routes on `serve-remote`'s
main listener (TLS) with its token. The `proxy` subcommand's own listener is
plain HTTP, so there a token mode refuses a non-loopback `--host` at start,
and `none` is served on its loopback `--admin-listen` only; its own port
answers the admin routes `404` `admin_surface_disabled` under `none`.

`--admin-listen` with `--admin-auth none` is the unauthenticated scrape
target that a Prometheus server scraping plain HTTP without credentials
needs: `GET /metrics` and `GET /health` on that socket answer without a
token. There is no separate metrics-only listener flag; a scraper that can
present a bearer token uses `token-file` or `token-hashes` on the same
socket instead.

### The `serve-remote` status document

| Field       | Holds                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `build`     | The running build: `version` (the package version) and `commit` (the source commit, a short hash with `-dirty` for an uncommitted tree, from the build's `GIT_SHA`/`GIT_DIRTY`; `unknown` when the build was given none), decision Q114                                                                                                                                                                                                                                                                                                                       |
| `ca`        | `sha256`, `not_after`, `rotated_at`, `key_source` (`systemd-credential`, `os-store`, `file`), `permitted_optional_hosts`                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| `traffic`   | Completed upstream exchanges (`requests_total`, by outcome), authenticated listener requests in flight (an open tunnel counts while open), summed latency, credential-rotation and rate-limit wait (ms)                                                                                                                                                                                                                                                                                                                                                       |
| `sessions`  | Open, unexpired capture sessions; the live load per (session agent, account) within `LIVE_SESSION_WINDOW`; distinct live device tokens and the authenticated connections holding them (counted, never listed); attached credential shims                                                                                                                                                                                                                                                                                                                      |
| `accounts`  | Per account the proxy holds state about: health (`healthy`/`suspect`/`unhealthy`, decision Q95) with the latest episode's `failure_class`, `failures` and `second_channel`; `limited_until_ms` from the `LimitBook`; ☐ for an agy account `limited_groups`, its held model groups ([Model groups](Remote-LLM-Proxy-Account-Selection.md#model-groups)); live sessions (mapped to the account itself, Q39); the latest reading of each limit window (`window_kind`, `scope`, `status`, `utilization` = used share as a ratio, `reset_at_ms`, `observed_at_ms`) |
| `switching` | Attached shims; the `(agent, version)` pairs demoted to substitution (`not_adopted`); `switches`, the sessions moved to another account, per (session agent, `reason`); `shim_outcomes`, how the switch coordinator answered those switches and what it saw after, per (session agent, `outcome`, `reason`); `passed_on`, the provider `429`s passed on to the agent, per (session agent, `cause`) ([§ Switching counters](#switching-counters))                                                                                                              |
| `ingest`    | With a server link, the limit reporter's buffer: `buffered`, `capacity`, `dropped`, `rejected`; `null` otherwise                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `verifier`  | With the server verifier (decision Q117): `last_good_tokens`, the tokens whose last good answer is held (counted, never listed); `stale_acceptances`, the admissions and token rechecks answered from a last good answer because the server did not answer; `unanswered_since`, when the first unanswered introspection of the current outage was sent (`null` once the server answers again); `null` with a file verifier                                                                                                                                    |

`llm-api-proxy --version` prints the same build as
`llm-api-proxy <version> (commit <commit>)`, and `ah --version` names the
commit of its own build from the same `GIT_SHA`/`GIT_DIRTY` variables
(`crates/ah-cli/src/version.rs`); no git command runs at build time. The Nix
packages set neither and report the commit `unknown`: by the operator's
decision of 2026-11-04 a packaged build embeds no commit, and every fleet
build bumps the version instead, so `version` is what tells a proxy host and
a device running different builds apart
([issue](../issues/2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart.org)).

### Switching counters

Runtime switching (`crate::remote::injection`) decides when a session moves
to another account; the switch coordinator
(`crate::remote::switch_coordinator`,
[Credential-Switching-Shim.md](3rd-Party-Agents/Credential-Switching-Shim.md))
decides how the new account reaches the agent. The coordinator counts both,
in memory, from the start of the process (a restart resets them, which
Prometheus' `rate()` absorbs):

- **Switches**, one per `account_switched` event a session records, by the
  session's agent and the event's `reason`: `rate_limit` (a request met a
  time-bounded limit), `known_limited` (moved before sending, decision Q94),
  `account_unhealthy` (decision Q95, before sending or on a `401`),
  `auth_failure` (another account fault), or `account_removed` and
  `account_inactive` (decision Q118: the session's account left the pool).
- **Shim outcomes**, by the session's agent, an `outcome` and a `reason`:

  | `outcome`     | Counted when                                                                                                                                     | `reason`                        |
  | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------- |
  | `ordered`     | the shim acknowledged an M1 or M1′ order, and the pending request was answered with the agent's retryable status or the `401`                    | `""`                            |
  | `answered`    | another request pending on the old account met the same acknowledged switch and was answered the same way, with no new order (`switch_answered`) | `""`                            |
  | `substituted` | the request was served by substitution; a switched session without a shim is counted here too                                                    | the substitution reason (below) |
  | `adopted`     | the first request judged after an order carried the new account's identity (`switch_adopted`)                                                    | `""`                            |
  | `not_adopted` | it carried another identity, and the agent version was demoted (`switch_not_adopted`)                                                            | `""`                            |

  The substitution reasons are those of the session's `switch_substituted`
  events: `no_shim`, `shim_agent_mismatch`, `strategy_substitution`,
  `switch_not_adopted_before`, `no_native_login`, `no_distinct_identity`,
  `no_credential_error_shape`, `next_turn` (M2: the order was acknowledged,
  the next turn carries the login), `shim_failed`, `shim_deadline` and
  `shim_channel_failed`. `ordered` and `next_turn` less `adopted` and
  `not_adopted` bound the switches still awaiting a verdict from above, not
  exactly: an order replaced by a later one, or whose shim detached first,
  is never judged, and a second request meeting an acknowledged M2 order is
  counted `next_turn` again without a new order. A switch made
  before anything was sent (`known_limited`, and `account_unhealthy` before
  sending, and `account_removed` and `account_inactive`) sends the request
  with the new account directly and asks the
  coordinator nothing, so it has no shim outcome; only a switch on a
  request's fault (`rate_limit`, `auth_failure`, `account_unhealthy` on a
  `401`) has exactly one of `ordered`, `answered` and `substituted` (and,
  once an order is judged, `adopted` or `not_adopted`). The agent version is not a label: the demoted
  versions are listed in `switching.not_adopted`, and a version label would
  grow with every release.

- **Limits passed on** (decision Q114), one per provider `429` that runtime
  switching passed on to the agent instead of holding the request or
  switching the session, by the session's agent and a `cause`:

  | `cause`                  | Counted when                                                                                                                                                                                      |
  | ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
  | `no_permitted_alternate` | an unnamed session's limit could not be held within the agent's hold limit and no permitted account was left untried and unlimited (every account limited, or the policy or health excludes them) |
  | `named`                  | a named session's limit could not be held within the agent's hold limit (a named session never switches, Q37)                                                                                     |
  | `replay_bound`           | the request had reached its safety bound of upstream attempts (Q94)                                                                                                                               |
  | `not_classified`         | the `429` was not classified as a limit (an overload, or neither a rejected window nor a usage-limit body) and was passed on untouched                                                            |

  Each is also logged at `info` ("passed a 429 on to the agent", with the
  capture session, the bound account and the cause), and so is the
  selection's "no permitted alternate account" with its code. A `429`
  passed on untouched because its body exceeds 64 KiB never reaches the
  decision and is not counted. An operator reads a session that met a limit
  without a switch here first: a `passed_on` count names why, and its
  absence while `switches` stays flat means the limit never reached the
  decision (or the build predates it: see `build`).

Every label value comes from a closed set (agent names and the reasons,
outcomes and causes above), so the number of series is bounded. No account
name, capture session id or device id labels these counters. The status
document lists the same counts (`switching.switches`: `agent`, `reason`,
`count`; `switching.shim_outcomes`: `agent`, `outcome`, `reason`, `count`;
`switching.passed_on`: `agent`, `cause`, `count`; only the keys counted at
least once).

### The `proxy` status document

`metrics` (the request counters: totals by outcome, active requests, summed
response time, tokens, credential and rate-limit wait), `backends` (per
`--backends` entry: `name`, `url` without user information or query,
`healthy`, `available`, `circuit_state`, `active_requests`, `models`) and
`sessions.prepared`.

### Metrics

Every metric is prefixed `ah_llm_proxy_`. Labels are agent names, account
names, window kinds and scopes, request outcomes, health states, switch
reasons, shim outcomes, pass-on causes, backend names, cold-cache causes
and turn classes, and the closed selection, admission and limit-event sets below; no token, token
digest, credential, device id or capture session id is exported.

| Metric                                                                                                                                                                                                                                                        | Type           | Served by    |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------- | ------------ |
| `requests_total{outcome}`                                                                                                                                                                                                                                     | counter        | both         |
| `active_requests`                                                                                                                                                                                                                                             | gauge          | both         |
| `request_duration_seconds` (`_sum`, `_count`)                                                                                                                                                                                                                 | summary        | both         |
| `credential_wait_seconds_total`, `rate_limit_wait_seconds_total`                                                                                                                                                                                              | counter        | both         |
| `account_healthy{agent,account}`, `account_health_state{agent,account,state}`                                                                                                                                                                                 | gauge          | serve-remote |
| `account_health_cause{agent,account,cause}`, `account_refused_since_timestamp_seconds{agent,account}`, `account_refusal_last_recheck_timestamp_seconds{agent,account,outcome}`, `account_refusal_resolved_timestamp_seconds{agent,account,cause}` (RLP-AREQ7) | gauge          | serve-remote |
| `account_refusal_rechecks_total{agent,account,outcome}` (RLP-AREQ7)                                                                                                                                                                                           | counter        | serve-remote |
| `account_limited{agent,account}`                                                                                                                                                                                                                              | gauge          | serve-remote |
| `account_window_utilization_ratio{agent,account,window,scope}`                                                                                                                                                                                                | gauge          | serve-remote |
| `account_window_reset_timestamp_seconds{agent,account,window,scope}`                                                                                                                                                                                          | gauge          | serve-remote |
| `capture_sessions_active`, `account_live_sessions{agent,account}`                                                                                                                                                                                             | gauge          | serve-remote |
| `account_live_sessions_by_idle{agent,account,idle}` (EWS14 D4; `idle` is `lt_5m`, `lt_30m`, `lt_3h`, CUMULATIVE: see below)                                                                                                                                   | gauge          | serve-remote |
| `live_tokens_active`, `live_connections`, `attached_shims`, `switch_not_adopted_versions`                                                                                                                                                                     | gauge          | serve-remote |
| `account_switches_total{agent,reason}`, `switch_shim_outcomes_total{agent,outcome,reason}`                                                                                                                                                                    | counter        | serve-remote |
| `account_bindings_total{agent,account,reason,days_to_reset,reset_ordering_decided}` (MAS-AREQ7)                                                                                                                                                               | counter        | serve-remote |
| `account_reset_order_bindings_total{agent,outcome}`, `admission_decisions_total{agent,decision,cause,window}`, `account_over_cap_bindings_total{agent,reason}` (OBS-AREQ17; `window`: MAS-AREQ9)                                                              | counter        | serve-remote |
| `account_max_concurrent_sessions{agent,account}` (OBS-AREQ17)                                                                                                                                                                                                 | gauge          | serve-remote |
| `account_weekly_limit_interrupted_sessions_total{agent,account,five_hour_state}`, `account_limit_events_total{agent,window,cause}` (OBS-AREQ17)                                                                                                               | counter        | serve-remote |
| `limits_passed_on_total{agent,cause}`                                                                                                                                                                                                                         | counter        | serve-remote |
| `account_unspent_limit_loss_ratio_total{agent,account,window,cause}`, `account_windows_ended_total{agent,account,window,outcome}` (LOSS-AREQ1)                                                                                                                | counter        | serve-remote |
| `loss_last_refresh_timestamp_seconds` (LOSS-AREQ6; absent until a refresh read a history)                                                                                                                                                                     | gauge          | serve-remote |
| `loss_history_reads_total{result}` (LOSS-AREQ6; `ok`, `timeout`, `failed`)                                                                                                                                                                                    | counter        | serve-remote |
| `account_unspent_ratio{agent,account,window}`, `account_hours_to_reset{agent,account,window}` (LOSS-AREQ2)                                                                                                                                                    | gauge          | serve-remote |
| `cold_cache_turns_total{agent,account,cause}`, `cold_cache_write_tokens_total{agent,account,cause}`, `cold_cache_loss_input_token_equivalents_total{agent,account,cause}` (LOSS-AREQ3; the served accounts at 0 for every cause from the first scrape)        | counter        | serve-remote |
| `cold_cache_classified_turns_total{class}` (LOSS-AREQ4; the seven classes from the first scrape)                                                                                                                                                              | counter        | serve-remote |
| `account_tokens_total{agent,account,plan,direction}` (M6c; every served account's four series from the first scrape)                                                                                                                                          | counter        | serve-remote |
| `ingest_buffer_entries`; `ingest_dropped_total{reason}` (`full_plain`, `full_transition`; the sum is every dropped observation, LSM8-D14), `ingest_rejected_total`                                                                                            | gauge; counter | serve-remote |
| `usage_feed_dropped_total{reason}` (LRC-AREQ1 "Record numbers"; `queue_full`, `backlog_full`, `refused`, `backlog_file`, each at 0 once the usage feed exists)                                                                                                | counter        | serve-remote |
| `token_verifier_last_good_tokens`; `token_verifier_stale_acceptances_total` (decision Q117)                                                                                                                                                                   | gauge; counter | serve-remote |
| `http_requests_total{method,route,status_class,credential_kind}`, `http_requests_in_flight{route,credential_kind}` (OBS-AREQ19)                                                                                                                               | counter; gauge | serve-remote |
| `http_request_duration_seconds{method,route,credential_kind}` (`_bucket`, `_sum`, `_count`; OBS-AREQ19)                                                                                                                                                       | histogram      | serve-remote |
| `ca_not_after_timestamp_seconds`                                                                                                                                                                                                                              | gauge          | serve-remote |
| `prepared_sessions`, `prompt_tokens_total`, `completion_tokens_total`                                                                                                                                                                                         | gauge; counter | proxy        |
| `backend_healthy{backend}`, `backend_circuit_open{backend}`, `backend_active_requests{backend}`                                                                                                                                                               | gauge          | proxy        |

<a id="every-account-on-every-series"></a>

Every account the proxy's vault holds is on every per-account family (the
families with an `account` label) from the first scrape after it is added
until it is removed, used or not: a count or a state reads its idle value
(0; `account_healthy` 1), and a reading reads its latest value, or NaN while
it has none; `account_unspent_ratio` is also NaN once the window its reading
was taken in has passed ([LOSS-AREQ2](Loss-Metrics.md#loss-areq2)). The
readings are `account_window_utilization_ratio` and
`account_window_reset_timestamp_seconds` (every account has its account-wide
`weekly` and `rolling_5h` windows; other kinds and scoped windows once read),
`account_unspent_ratio` and `account_hours_to_reset`. A family whose labels
name an event (`account_bindings_total`, `account_health_cause`,
`account_refused_since_timestamp_seconds` and the `account_refusal_*`
families) has a series per event. A query that sums, counts
or computes on a reading drops the NaN first (`>= 0`); a comparison drops it
on its own. _(Operator, 2026-12-19; q-20261219T122751-c001fe.)_

`account_live_sessions{agent,account}` counts the open capture sessions bound
to the account that are live load (Credentials-Management.md `MAS-AREQ10`):
the last answered inference is less than 3 hours old, or, with none yet, the
session was issued less than 30 minutes ago.
`account_live_sessions_by_idle{agent,account,idle}` splits them by the time
since the last answered inference, in **cumulative** buckets: `lt_5m` (less
than 5 minutes), `lt_30m` (less than 30 minutes) and `lt_3h` (less than 3
hours), so `lt_5m <= lt_30m <= lt_3h` and the buckets are never summed. A
session live only by the 30-minute grace (no inference yet) is in no bucket,
so `account_live_sessions - lt_3h` is the sessions live by the grace. The
three values are the only `idle` values; the labels are `agent` and the raw
`account` label of the other `account_*` families, never a session, request
or device id. A pair is written exactly when `account_live_sessions` writes
it (every served account, and every other agent's live sessions on it), with
all three buckets (zeros included): 3 series per pair, 120 for 40 accounts.

#### Request accounting

<a id="request-accounting"></a>

Every HTTP request `serve-remote` answers, on its listener and on its
`--admin-listen` socket, is counted, timed and attributed (OBS-AREQ19, the
fleet-observability requirement "Every request to the hub and the LLM proxy is
counted, timed and attributed"), in the shape of the hub's own request
families (`ah_hub_http_*`), so one dashboard covers both services:

- `http_requests_total{method,route,status_class,credential_kind}` counts a
  request when it ends: a `CONNECT` tunnel or a credential-shim link when it
  closes. As on the hub, it counts answered requests: one that ends with no
  response head (the client went away) leaves the in-flight gauge only.
- `http_request_duration_seconds{method,route,credential_kind}` is a
  histogram of the time from the request's head to its response head, not to
  the end of a tunnel or a stream, in the hub's buckets (1 ms to 60 s).
- `http_requests_in_flight{route,credential_kind}` is the number of requests
  whose response has not finished, open tunnels and shim links included.

Every label value comes from a closed set, so the number of series is bounded
whatever the traffic:

- `route` is the template of what answers the request, never the target:
  `{authority}` for every `CONNECT`, `/p/{host}/{path}` for every base-URL
  request, `/.well-known/agent-harbor/capture-sessions/{id}/requests`, the
  fixed well-known paths, the admin socket's `/health`, `/status` and
  `/metrics`, and `unmatched` for anything else (a head that could not be
  read included).
- `method` is a standard method name, or `other`.
- `status_class` is `1xx`, `2xx`, `3xx`, `404`, `409`, `4xx` (the other
  client errors) or `5xx`.
- `credential_kind` is the hub's set (`webui`, `sdk`, `recording`, `api_key`,
  `service`, `share`, `bearer`, `none`, `other`), read from the form of the
  credential as presented, never verified: a device token in either
  `Proxy-Authorization` form and an admin token on the admin surface are
  `bearer`, no credential is `none`, and a credential of another scheme, or
  more than one, is `other`. The route tells the device relay's requests (a
  tunnel, a base-URL request, the shim link) from the device side's (a
  capture session). A device route reads `Proxy-Authorization` only, since
  `Authorization` is the provider's header the proxy forwards.

No label carries a device, a token or its digest, a capture session, an
account or a provider host. The accounting is atomic counters and histograms
on the request path, and the response status is read from the first bytes the
listener writes, so it adds no per-request log line, no verification and no
change to how a request is answered.

The usage families (`usage_tokens_total`, `usage_reasoning_tokens_total`, `usage_exchanges_total`,
`usage_list_price_cost_usd_total`, `usage_unpriced_exchanges_total`, `account_ratelimit_*`) are specified in
[Remote-LLM-Proxy-Usage-Metrics.md](Remote-LLM-Proxy-Usage-Metrics.md) and exported since EWS12
([Usage metrics](#usage-metrics) below).

`account_tokens_total{agent,account,plan,direction}` (operator decisions of 2026-11-23 and 2026-11-29,
milestone M6c) counts the tokens of each request the proxy served, once per request, from the
request's usage record ([LLM-Request-Capture.md § LRC-AREQ1](LLM-Request-Capture.md#lrc-areq1)): the
same figures the plan-cost oracle prices, under the account the record names (the one the request's
last attempt was sent on). `direction` is the window meter's token kind: `input` (neither read from
nor written to a cache), `output`, `cache_read`, and `cache_creation` (every cache lifetime
together). `plan` is the priced plan the account's recorded plan tier maps to, by the mapping the
plan-worth listing uses ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost),
"Claude plan rows ..., and plan tiers mapped by evidence": `claude-pro`, `claude-max`, `claude-ultra`, `chatgpt-plus`, …), or
`unmapped` for a tier that maps to no priced plan (an API-key account's among them) and for an account
with no recorded tier; no raw tier string is a label. The proxy reads each account's tier from its
own registry when it starts and again at every scrape (the registry telemetry's tier, else the one
the stored credential names), and a request counts under the plan its account had then. An account
whose credential file cannot be read keeps the plan it had, so a passing read error does not start
new series; one the proxy has not resolved yet (added to the registry since the last scrape) counts
as `unmapped`. It is counted where the record is made, not where it is
posted, so a record the hub is sent again counts once, and a fault the proxy replayed on another
account adds nothing (the request counts once, under the account that served it); a proxy-made answer
serves no tokens. Its labels are bounded by the accounts the proxy serves: the plan is a function of
the account, so each account has four series (exported at 0 from the first scrape for every
configured account, so `increase()` sees the first request), and four more only for a plan it
changed to while the proxy ran, which start at 0 while the old plan's keep their last value. No
model, session or request is a label. Unlike `usage_tokens_total`, which counts every upstream
exchange by the provider's wire figures, it counts the served requests the session's cost and the
plan-cost estimate are built from. Its consumer is the fit of the window meter's weight per token
kind under each hypothesis ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost),
"Mix rescale"), which reads it against `account_window_utilization_ratio`: the per-account series
fit the hypotheses with a scale or weights per account, and `plan` those that share them by plan.

The names follow the Prometheus naming practice
(<https://prometheus.io/docs/practices/naming/>): base units (seconds, not
milliseconds), the unit before the suffix, `_total` on counters. The names
the operator's request used and the names first implemented were reconciled
as follows; nothing scraped the first names, so they were replaced rather
than kept beside the new ones:

| Requested                                                    | First implemented                                                          | Exported                                                         | Why                                                                                                                                                                                                                                                                                                 |
| ------------------------------------------------------------ | -------------------------------------------------------------------------- | ---------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `request_duration_seconds`                                   | `request_duration_milliseconds_total`                                      | `request_duration_seconds` summary: `_sum` (seconds), `_count`   | The requested name, in base units. A summary without quantiles is the conventional form of a summed duration with its count (`rate(_sum) / rate(_count)` is the mean latency); `_count` counts the completed requests of `requests_total`. The proxy keeps no latency distribution for a histogram. |
| `credential_wait_ms_total`, `rate_limit_wait_ms_total`       | `credential_wait_milliseconds_total`, `rate_limit_wait_milliseconds_total` | `credential_wait_seconds_total`, `rate_limit_wait_seconds_total` | Base units. The status documents keep their integer millisecond fields.                                                                                                                                                                                                                             |
| `live_connections`                                           | `open_connections`                                                         | `live_connections`                                               | The requested name: the connections that hold the live tokens. The status document keeps `sessions.open_connections`.                                                                                                                                                                               |
| `ingest_buffer_entries`, `…dropped_total`, `…rejected_total` | `ingest_buffer_entries`, `ingest_dropped_total`, `ingest_rejected_total`   | unchanged                                                        | What is dropped or refused is an observation, not a buffer entry.                                                                                                                                                                                                                                   |
| `account_switches_total`                                     | none                                                                       | `account_switches_total{agent,reason}`                           | Added together with `switch_shim_outcomes_total` ([§ Switching counters](#switching-counters)).                                                                                                                                                                                                     |

`account_healthy` is `1` only while the account is healthy (a suspect account
is `0`; `account_health_state` tells suspect from unhealthy). A family with no
sample (no server link, no window observed yet) is still described by its
`# HELP` and `# TYPE` lines.

`account_bindings_total` (MAS-AREQ7, `specs/Credentials-Management.md`
§ Expiry-weighted ordering) counts the capture-session bindings made since the
proxy started, one increment per binding, so that an operator can ask whether the
weekly reset ordering is spending the accounts that expire first. `reason` is the
decision reason of the 201 answer's `selection_reason` (`policy`, `load_fallback`,
`only_account`, `named`, …). `days_to_reset` is the bucket of the account's
account-wide WEEKLY window's reset when the binding was made (`0-1`, `1-2`, `2-4`,
`4-7` days, or `unknown` when the window has no reset or one not ahead); it is
never derived from the 5-hour window. `reset_ordering_decided` is `true` when the
ordering by weekly reset changed which account was chosen and `false` otherwise
(a binding by a named account is `false`). The `account` label is the account
name every other family carries; the family adds no other free text. Counters
start again at zero with a restart. The latest binding of each account is also
kept in the proxy host's store file `account-bindings.json`, which
`ah credentials status` reads on that host and from which the host uploads each
account's latest record to the hub with its limit batches (EWS10,
`specs/Account-Limits-Dashboard.md` § "Push: every collection point to the hub").

The RLP-AREQ7 series exist only while they say something. `account_health_cause`
has one sample, `1`, for the cause of an account's current unhealthy mark
(`persisted`, `second_channel_confirmed`, `organization_refused`), and none once
the mark ends, so an alert on `{cause="organization_refused"} == 1` resolves when
the refusal does. `account_refused_since_timestamp_seconds` and
`account_refusal_last_recheck_timestamp_seconds` exist while the organization's
refusal stands (the second once a re-check has run). The second carries the
outcome of the latest re-check as its `outcome` label (`refused` or
`inconclusive`; a `restored` re-check ends the refusal and with it the series),
so a refused account has exactly one such series (an outcome this build does not know, written by a later one, has none; the status document still carries it), its value is the re-check's
time, and its label changes with the next re-check whose outcome differs (the
old series goes stale); a table of refused accounts reads the last re-check
and its outcome from it without comparing counters, which tie after a scrape
gap. `account_refusal_resolved_timestamp_seconds` (`cause` is what ended it,
`recheck` or `verified`) exists for the 30 days the ended record is kept.
`account_refusal_rechecks_total` counts since the proxy started, per outcome
(`refused`, `restored`, `inconclusive`), and starts again at zero with a
restart, as any counter does; the record's own `rechecks` is the episode's count.
No label holds free text: an operator's note, the provider's message and the
HTTP status of a re-check are in the status document and the record only.

#### Selection and admission counters

The families below measure whether account selection meets its objectives
(`MAS-AREQ7` (a), `MAS-AREQ2`, `MAS-AREQ9` in `specs/Credentials-Management.md`);
their names, labels and semantics come from the operator-approved requirement
OBS-AREQ17 (metacraft-pm `infrastructure/fleet-observability.md` § 4.9, "New
proxy counters"), which also defines the recording rules and the dashboard
built on them in infra. They report the selection and never change it. Every
counter is exported at `0` for its whole closed label set from the first scrape,
for every agent (and, per account, every account) the proxy serves, so that
`increase()` sees the first event and an absent series means "not exported";
a series, once exported, is never removed while the process runs, and the
counters start again at zero with a restart. The `account` label is written
exactly as every other `account_*` family writes it, so the families join on
`(agent, account)`. `agent` is the bound account's agent for the binding
families (the agent `account_bindings_total` carries), the opening's agent for
`admission_decisions_total` (a deferred opening binds no account), and the
account's agent for the per-account families and `account_limit_events_total`. No label carries a
session id, prompt, model or path.

- `account_reset_order_bindings_total{agent,outcome}` counts each new binding
  once, at the point `account_bindings_total` counts it, so the four outcomes add
  up to that family's count per agent. A binding is applicable when its reason is
  `policy`, `load_fallback`, `five_hour_override`, `weekly_override` or
  `cap_override` (scored selection, the load fallback or an override the library
  chose, never a named account, a session or native-session affinity, an
  associated account, an only account or a switch) and at least two candidates
  that passed the hard exclusions (limited, unhealthy, refused, inactive,
  expired, outside the repository policy) each hold at least 10% unspent weekly
  quota with weekly resets at least 6 hours apart: the population of `MAS-AREQ7`
  measure (a). Of those, `earliest` is bound to the candidate with the earliest
  weekly reset, `blocked` bound elsewhere because admission denied that candidate
  or it was at its concurrency bound (the spill the spec allows), and `other`
  bound elsewhere with no such refusal (a miss). Every other binding is
  `not_applicable`. Candidates whose resets fall within 6 hours of the earliest
  are not told apart from it: binding any of them is `earliest`, and a binding
  outside that group is `blocked` only when every one of them was refused. A
  share read from a percentage holds exactly 10% at 90% used (the comparison
  allows for the floating-point rounding of `1 - 0.90`).
- `admission_decisions_total{agent,decision,cause,window}` counts one decision per
  capture-session opening that reaches the admission stage; runtime switches are
  not openings, and named, affinity and associated bindings are bound without
  admission (`MAS-INV5`) and not counted. `deferred` is the
  `409 remote_proxy_admission_deferred` answer, with `cause` `five_hour` or
  `weekly` from its wait, or `max_concurrent` for the `concurrency_cap` wait of an
  opening whose every account is at its bound. `overridden` is a binding as
  `five_hour_override` or `weekly_override` (`cause` the override's window), a
  binding as `cap_override` (`cause` `max_concurrent`, the fail-safe cap it goes
  above), or a `load_fallback` binding of an account at or above its cap, with
  `cause` `max_concurrent`.
  `unavailable` is a binding whose account's gate could not decide (`cause` its
  window), `admitted` one the gate admitted (`cause` `none`), and `denied` an
  unnamed opening refused with no account and no wait (`cause` `max_concurrent`
  when every candidate past the hard exclusions was at its bound, `other`
  otherwise). A `load_fallback` binding below the cap (every candidate limited or
  backed off) is `overridden` with `cause` `other`. Two pairs belong to the closed
  set and are exported at `0` although no code path produces them yet:
  `entitlement_unknown` (no entitlement check refuses an account today), and
  `denied` with `max_concurrent` (an opening whose candidates are all at their cap
  is bound as `cap_override` or waits, so the cap never refuses one).
  `window` (`MAS-AREQ9`'s Observation: admissions and refusals by gating window)
  is the window that gated the account the decision is about, `five_hour` or
  `weekly` (`gating_window` of the admission library, `MAS-INV31`). _Proposed:_
  when both windows gate the account, it is the window of the gate that
  refused, when both admit or both refuse, of the gate with the larger load
  (`five_hour` on a tie), and `five_hour` when the 5-hour gate is unavailable
  and the weekly one does not refuse. A `deferred` decision uses its cause's
  window instead, as below. For a binding the admission stage ranked, the
  account is the bound one, whatever the decision (`admitted`, `unavailable`, an
  override, `cap_override` included); for `deferred` with `five_hour` or
  `weekly`, that cause's window (the gate that refused the account the wait's
  eta belongs to). A decision about no one account's gate is `none`: `denied`,
  the `max_concurrent` wait, and a `load_fallback` binding (the stage did not
  rank it). Every window is exported at `0` with every `decision` and `cause`
  pair, 90 series per agent.
- `account_max_concurrent_sessions{agent,account}` is the per-account cap in
  force: the bound the admission stage applied at the account's latest selection,
  else the configured `max-concurrent-per-account`, for every account the proxy
  host serves, so
  `account_live_sessions > on (agent, account) account_max_concurrent_sessions`
  finds accounts over their cap.
  `account_over_cap_bindings_total{agent,reason}` counts a new binding made while
  the account's live sessions on this proxy host (the sessions
  `account_live_sessions` counts) were already at or above that cap, by the
  binding's `reason` (the `account_bindings_total` spelling, every reason exported
  at `0`), which shows how an account goes over its cap.
- `account_limit_events_total{agent,window,cause}` counts one event when an
  account's window goes from not limited to limited (a provider `429` that marks
  it, or a header reading whose status becomes `limited`; the repeats while it
  stays limited count nothing). `window` is `weekly`, `rolling_5h` or `other` (a
  `429` that names no window). `cause` is the split `MAS-AREQ2` asks for, read
  from the sessions live on the account at that instant: `placed` when at least
  one of them was bound by Agent Harbor's choice (`policy`, `only_account`,
  `load_fallback`, `switched`, `session_affinity`, `native_session_affinity`,
  `associated_account`), `forced` when all of them are bound as `named` or as an
  override, `five_hour_override`, `weekly_override` or `cap_override` (the named
  account and the explicit override after a warning that `MAS-AREQ2`'s measure
  lists; the two later overrides are launched with a warning as the first is),
  `outside` when none is live (spending outside Agent Harbor). Affinity and
  associated bindings count as placed because they continue a placement Agent
  Harbor made or follow its repository policy; counting them as forced would make
  the selection look better in the measure that audits it. A request detoured to
  the account (decision Q95) counts as one placed session on it. Only account-wide
  windows count (a scoped window, one model's, does not hold the account back),
  and the overage window never does: a successful response to an account without
  extra usage carries `-overage-status: rejected`, which says extra usage is not
  available, not that the account is limited. The sessions are mapped to accounts as `account_live_sessions` maps them.
  The proxy sees a limit only in the answer to a request, whose session is then
  live, so `outside` is exported at `0` and stays there while the proxy is the
  only observer; spending outside Agent Harbor is measured elsewhere.
- `account_weekly_limit_interrupted_sessions_total{agent,account,five_hour_state}`
  adds, when an account's account-wide weekly window enters a limit, the number of
  sessions live on the account at that instant. `five_hour_state` (`present`,
  `absent`, `unknown`; AL48-SEL) is read at the same instant from the limit
  snapshot the selection reads. `five_hour_state="absent"` selects the accounts
  with no 5-hour limit; the weekly gate also decides an `unknown` account that
  reports no window of 24 hours or less (`MAS-INV31`), which this label does not
  tell apart from the other `unknown` accounts (per decision, the `window` label
  of `admission_decisions_total` does).

#### Usage metrics

The tokens, list-price dollars and coverage of the traffic the proxy relays are
specified in [Remote-LLM-Proxy-Usage-Metrics.md](Remote-LLM-Proxy-Usage-Metrics.md)
(RUM-AREQ1 to RUM-AREQ5); the families exported so far (milestone EWS12) are:

- `usage_tokens_total{agent,provider,account,model,type}` (RUM-AREQ1, EWS12 S1);
- `usage_reasoning_tokens_total{agent,provider,account,model}` (RUM-AREQ1, EWS12 S1);
- `usage_exchanges_total{agent,provider,account,model,usage}` (RUM-AREQ2, EWS12 S1),
  which also counts, as `absent`, each fault answer the proxy replays or detours,
  under the account that attempt was sent on.
- `usage_list_price_cost_usd_total{agent,provider,account,model,source}` (RUM-AREQ3,
  EWS12 S2): the API-equivalent list price, `source` `provider_reported` (the
  provider's own `usage.cost`) or `price_table`, computed by the function the session
  viewer's `request_cost` uses;
- `usage_unpriced_exchanges_total{agent,provider,account,model}` (RUM-AREQ3, EWS12 S2):
  exchanges with usage that cannot be priced, which add no dollar.
- `account_ratelimit_limit`, `account_ratelimit_remaining` and
  `account_ratelimit_reset_timestamp_seconds{agent,account,resource}` (RUM-AREQ4,
  EWS12 S3): gauges of the headroom an API-key account's provider reports
  (`anthropic-ratelimit-<resource>-*`, `x-ratelimit-*-<resource>`), `resource` in
  `requests`, `tokens`, `input_tokens`, `output_tokens`, from its latest response; a
  subscription account's unified windows set none (they are
  `account_window_*`), so the family is empty on a fleet of subscription accounts.

The two rare series (`usage_unpriced_exchanges_total` and the `provider_reported`
dollars) are exported at `0` for every account served and every allow-listed model
of its provider from the first scrape; the others are created at their first
increment.

`agent` and `account` are written as every `account_*` family writes them, and
`model` is an id of the price table's section of the exchange's provider, else
`other` (RUM-AREQ5).

## Decisions

Every decision taken for this specification, with the section that holds its
full text. Q1-Q16 were taken during milestones M0-M5 and are recorded in the
milestone file's Decisions; the sections linked here are their normative
form. Q10 onwards keep their full record (question, resolution, amendments)
in the file named.

| Q    | Decision                                                                                                                                                    | Where                                                                                            |
| ---- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Q1   | Device tokens are validated by server introspection; positive answers cached briefly, negative never; a server outage is Q117                               | [LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote) |
| Q2   | Upstream credentials come from the proxy host's own registry                                                                                                | [Credentials-Management.md](Credentials-Management.md#remote-proxy-accounts)                     |
| Q3   | The proxy authenticates to the server with a scoped service token                                                                                           | [LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote) |
| Q4   | The proxy pushes its CA fingerprint report to the server; devices read it                                                                                   | [Trust § Certificate distribution](Remote-LLM-Proxy-Trust.md#certificate-distribution)           |
| Q5   | Remote mode is on when `[llm-proxy] url` is set; `--llm-api-proxy-url` overrides it only when the section names anchors                                     | [Launch § Client side](Remote-LLM-Proxy-Launch.md#client-side)                                   |
| Q6   | The agent talks to a loopback device relay; only the relay holds the device token                                                                           | [Launch § Client side](Remote-LLM-Proxy-Launch.md#client-side)                                   |
| Q7   | Base-URL clients select the upstream by the path prefix `/p/<provider-host>/`                                                                               | [LLM-Request-Capture.md](LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote) |
| Q8   | The proxy refuses non-provider `CONNECT`; the relay tunnels such targets from the device                                                                    | [Launch § Client side](Remote-LLM-Proxy-Launch.md#client-side)                                   |
| Q9   | The intercepted host set and the CA's name constraints come from one source                                                                                 | [§ The proxy service](#the-proxy-service)                                                        |
| Q10  | Rotating credentials are refused unless the proxy host holds them                                                                                           | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q11  | Go agents on macOS are served once installation trusts the CA; a launch never modifies trust (amended by RLP-AREQ2)                                         | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q12  | Remote mode scrubs exported provider credentials; the proxy replaces every account-bound header                                                             | [Credentials-Management.md](Credentials-Management.md#remote-proxy-accounts)                     |
| Q13  | Revocation is per device and per token                                                                                                                      | [Trust § Device authentication](Remote-LLM-Proxy-Trust.md#device-authentication)                 |
| Q14  | A CA rotation takes effect at once; a pin that disagrees with the report fails closed                                                                       | [Trust § Certificate distribution](Remote-LLM-Proxy-Trust.md#certificate-distribution)           |
| Q15  | The proxy issues capture sessions; the relay names one in `Proxy-Authorization`                                                                             | [Launch § Client side](Remote-LLM-Proxy-Launch.md#client-side)                                   |
| Q16  | Integration tests run the processes on separate loopback ports                                                                                              | [§ Key Integration Tests](#key-integration-tests)                                                |
| Q17  | The proxy host refreshes a held login itself, single-flight, under a lock, with a write-ahead journal                                                       | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q18  | Custody is taken by the existing `add`, `import`, `push` and `pull` on the proxy's store                                                                    | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q19  | Other copies are retired, never silently deleted                                                                                                            | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q20  | The device's agent runs with a placeholder login whose refresh the proxy answers                                                                            | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q21  | On an upstream `401` the proxy refreshes and passes the `401` on                                                                                            | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q22  | `push` never seals a held login; its vault object is a holder tombstone                                                                                     | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q23  | The held-login failure codes                                                                                                                                | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q24  | An interrupted refresh is retried once                                                                                                                      | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q25  | A held login is never used locally on the proxy host                                                                                                        | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q26  | The auth hosts join the CA's name constraints; an older CA needs `rotate-ca`, checked per host                                                              | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q27  | The grok placeholder carries a placeholder `user_id`                                                                                                        | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q28  | One device token per device and vouching server                                                                                                             | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q29  | Device and service tokens never cross a network in plain HTTP                                                                                               | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q30  | A proxy may have several public names                                                                                                                       | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q31  | Remote mode is scoped per agent (`direct-agents`, `unserved-agents`)                                                                                        | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q32  | The proxy serves agy's Google login without custody                                                                                                         | [Google logins § Decisions](Remote-LLM-Proxy-Google-Logins.md#decisions)                         |
| Q33  | Proxy-side scored selection replaces the configured default, which becomes a preference                                                                     | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q34  | Affinity: named account, then the proxy's record per AH session id, then the device's hint, then selection                                                  | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q35  | The repository LLM policy travels in portable form and is evaluated against the proxy host's accounts                                                       | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q36  | The device's policy only narrows; an empty intersection is `disjoint-repository-llm-policy`                                                                 | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q37  | Runtime switching and wait-out replay on the proxy; a park passes the `429` on; named sessions never switch                                                 | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q38  | Limit telemetry is kept in memory on the proxy until AL17                                                                                                   | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q39  | A held ChatGPT or grok login is a provider-level family serving Codex or grok and OpenCode alike                                                            | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q40  | Claude Code's claude.ai login is held; its placeholder is a `.credentials.json` in a session-scoped secure-storage directory                                | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q41  | Codex, grok and Claude Code trust the proxy CA per process on macOS; only agy needs the system trust                                                        | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q42  | An injected credential is presented only for the requests on its host's allowlist; minting and account endpoints are refused                                | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q43  | Claude Code's secure-storage directory is stable per placeholder shape, so macOS keeps one Keychain item, not one per session                               | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q44  | Remote Claude Code launches remove its routing variables; held-login launches disable `apiKeyHelper`                                                        | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q45  | A Cursor API key is exchanged on the proxy host; the device's exchange of the placeholder is answered by the proxy                                          | [Cursor § Decisions](Remote-LLM-Proxy-Cursor.md#decisions)                                       |
| Q46  | A Cursor login is served without custody until its access token expires; its refresh token is never presented                                               | [Cursor § Decisions](Remote-LLM-Proxy-Cursor.md#decisions)                                       |
| Q47  | Remote mode refuses the Cursor GUI; `cursor-gui` sessions do not share `cursor-cli` accounts                                                                | [Cursor § Decisions](Remote-LLM-Proxy-Cursor.md#decisions)                                       |
| Q48  | The proxy serves Gemini CLI's Google login without custody, answering its token-info check and refresh of the placeholder                                   | [Google logins § Decisions](Remote-LLM-Proxy-Google-Logins.md#decisions)                         |
| Q49  | A host holding a copied `umk.json` becomes the vault device by `device enroll`, approved by an enrolled device                                              | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q50  | `push` never seals a rotating login for every device; without a custodian `--include-rotating` refuses it                                                   | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q51  | A Google login carries its OAuth client when pushed; a missing client is named as such, never as a rejection                                                | [Google logins § Decisions](Remote-LLM-Proxy-Google-Logins.md#decisions)                         |
| Q52  | Linux packages link the Secret Service for proxy CA keys; the file fallback and its cause are reported                                                      | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q53  | A Goose account is one API-key provider's key, presented on that provider's host only; the device's Goose runs that provider                                | [Goose, Qwen, Copilot § Decisions](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#decisions)             |
| Q54  | A Qwen Code account is a key and one of six endpoints, presented on that host only; Qwen OAuth (discontinued) is not stored                                 | [Goose, Qwen, Copilot § Decisions](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#decisions)             |
| Q55  | A Copilot account is a `gho_` or `github_pat_` token; the device runs on the `openshell:resolve:env:` placeholder; MCP is refused                           | [Goose, Qwen, Copilot § Decisions](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#decisions)             |
| Q56  | Remote mode refuses the Antigravity GUI; `agy` serves the same login                                                                                        | [Goose, Qwen, Copilot § Decisions](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#decisions)             |
| Q57  | Goose's ChatGPT and SuperGrok logins join the Codex and grok families; Goose runs on a placeholder `tokens.json`                                            | [Goose, Qwen, Copilot § Decisions](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#decisions)             |
| Q58  | agy reads its login from its `--app_data_dir`; the placeholder is written to every app data directory the arguments name                                    | [Google logins § Decisions](Remote-LLM-Proxy-Google-Logins.md#decisions)                         |
| Q59  | No rotating login is sealed for every device, on any store; `add`/`mint` keep it local, the handover is its only movement                                   | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q60  | Rotating logins sealed for every device before Q59 are inert: never uploaded again, never materialized                                                      | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q61  | `ah credentials share` refuses a rotating login; a team-shared copy of one is never uploaded                                                                | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q62  | A headless Linux proxy host keeps the CA key as an encrypted systemd credential of a unit under its own user; the file stays the fallback                   | [Trust § Decisions](Remote-LLM-Proxy-Trust.md#decisions)                                         |
| Q63  | A guest is served by a per-session guest relay on the host's loopback, reached over its executor's channel; other channels are refused                      | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q64  | A guest presents a per-session guest key in its proxy URL; the relay refuses every request without it and never forwards it                                 | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q65  | A guest receives only the proxy URL, the public CA and placeholders; the host's credentials are not read; some agents are refused                           | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q66  | A compromised guest can use its own session's scope while it lives; it cannot obtain the token or a credential, or widen its scope                          | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q67  | ☐ The vault is the account registry; a device's `accounts.toml` is its view plus the secrets it holds                                                       | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q68  | ☐ A single-holder login's entry is a held entry (the holder tombstone, extended), listed everywhere without a secret; revised by Q83                        | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q69  | ☐ Any device can hold a login; a workstation's rotating login gets a held entry (`serves = "device"`); revised by Q84                                       | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q70  | ☐ Holder state, plan and limits are an account status object written only by the holder, on change and hourly; revised by Q87                               | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q71  | ☐ Concurrent entry edits merge per field group under a sealed revision; the relay cannot roll an entry back                                                 | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q72  | ☐ A handover moves the entry in two steps with journals on both ends; a retired copy is kept while it is pending                                            | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q73  | ☐ Retire (new `ah credentials retire`) and remove work from any device; the holder applies them at its next sync; revised by Q89                            | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q74  | ☐ The separate registry is gone; the custodian stays a store of its own under the proxy's user (Q62)                                                        | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q75  | ☐ The custodian syncs unattended (passphrase as a systemd credential); the proxy never opens the vault                                                      | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q76  | ☐ Mismatches between the vault's view and the local secrets either serve from one holder or stop serving                                                    | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q77  | ☐ Adoption is `push --include-rotating` on the custodian, narrowed by the new `--account`                                                                   | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q78  | ☐ Holder tombstones are held entries; copies sealed before Q59 are listed as unclaimed                                                                      | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q79  | ☐ `list` and `status` show holder, state, plan, limits and secret location on every device; JSON gains fields; revised in part by Q90                       | [Vault account registry § Decisions](Vault-Account-Registry.md#decisions)                        |
| Q80  | Adoption on the custodian: `push --include-rotating [--account]` takes custody in place, with today's holder record and tombstone                           | [Custody § Decisions](Remote-LLM-Proxy-Held-Login-Custody.md#decisions)                          |
| Q81  | ☐ Approved: an account and the credentials minted in it are separate records                                                                                | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q82  | ☐ Approved: identity is the hash of the account id in the credential's claims; a shared identity is reported, merged only by the operator                   | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q83  | ☐ Approved: the account entry keeps the approved wire shape; credential entries beside it; no shared object holds a non-reusable secret                     | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q84  | ☐ Approved: several credentials per account, one holder per non-reusable credential, none a copy of another                                                 | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q85  | ☐ Approved: a credential is minted in an account by sign-in, device code or an allowed unattended login, never by copying                                   | [Operations § Decisions](Vault-Account-Credentials-Operations.md#decisions)                      |
| Q86  | ☐ Approved: limits, caps, affinity and switching are per account, across its credentials                                                                    | [Operations § Decisions](Vault-Account-Credentials-Operations.md#decisions)                      |
| Q87  | ☐ Approved: one status object per non-reusable credential; plan and limits per account are computed by the reader (revises Q70)                             | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q88  | ☐ Approved: Q71's merge applies per object; account state dominates its credentials                                                                         | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q89  | ☐ Approved: retire and remove work on an account or on one credential (`<agent>:<name>/<credential>`)                                                       | [Operations § Decisions](Vault-Account-Credentials-Operations.md#decisions)                      |
| Q90  | ☐ Approved: `list` and `status` show each account with its credentials (revises Q79)                                                                        | [Operations § Decisions](Vault-Account-Credentials-Operations.md#decisions)                      |
| Q91  | ☐ Approved: migration makes every current login a credential of the account of its identity, without a sign-in                                              | [Migration](Vault-Account-Credentials-Migration.md#migration-of-the-current-deployment-q91)      |
| Q92  | ☐ Approved: claim, handover, adoption and holder tombstones act on credentials                                                                              | [Vault accounts and credentials § Decisions](Vault-Account-Credentials.md#decisions)             |
| Q93  | A sandboxed relay dials the proxy at the address this host resolves its name to; the allowlist admits that address (FC8)                                    | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q94  | Roll-over tries each free permitted account once; known-limited ones cost no attempt; the agent's `429` names the earliest reset                            | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q95  | A `401` marks an account unhealthy only when it persists (3m, two or more) or a second channel confirms it; shown in `status`                               | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q96  | The ACP client is served as the agent `--acp-agent-cmd` bridges to (Claude, Codex, OpenCode, grok); other bridges are refused                               | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q97  | Windows relays take the token on an owner-only named pipe `ah` serves once; `agy`, sandbox without `--allow-network` refused                                | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q98  | A chosen account is never one at a limit while another is free (`--account` overrides); a one-shot launch moves on a limit at start                         | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q99  | A Claude setup-token account is presented to the device's Claude Code as a placeholder `CLAUDE_CODE_OAUTH_TOKEN` (subscription mode)                        | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q100 | grok's session reports (`cli-chat-proxy`) and `api.x.ai/v1/tokenize-text` carry the held login; a refusal names its request                                 | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q101 | Codex's session-scoped directory carries the user's hook trust, re-keyed with hashes unchanged, as `-c` state (no hooks review)                             | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q102 | A macOS trust change nobody can approve the prompt for is refused up front, naming the Mac's screen; a failed change exits `1`                              | [Trust](Remote-LLM-Proxy-Trust.md#a-session-that-cannot-answer-the-authorization-prompt)         |
| Q103 | A call that fails while connecting is retried after 250 ms, 500 ms, 1 s, 2 s, one budget per launch; TLS failures and answers are not                       | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q104 | The relay logs every request it answers (`relay-tunnels.jsonl`); Claude Code 2.1.312's connectors allowed; no auto-update                                   | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q105 | A remote CA is stale only on a valid server CA report naming another; an unavailable one keeps its trust; hub misses JSON 404                               | [Trust](Remote-LLM-Proxy-Trust.md#the-servers-ca-report-is-unavailable)                          |
| Q106 | A remote OpenCode on a placeholder login runs a model of its provider unless an explicit or same-provider one is set                                        | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q107 | macOS trust changes run `security` as the user (admin domain, login keychain), so macOS shows its own dialog; no root, no `osascript`                       | [Trust](Remote-LLM-Proxy-Trust.md#trusting-a-ca-without-root)                                    |
| Q108 | The device CA key is read by `ah` alone and piped to the proxy; an unreadable one refuses `agy`, warns others; one approval per upgrade                     | [Trust](Remote-LLM-Proxy-Trust.md#keychain-access-after-an-upgrade)                              |
| Q109 | A host-home `--account` Codex links the caller's `~/.codex` but `auth.json`; the user's hook trust is carried (Q101)                                        | [Credentials](Credentials-Management.md#stored-accounts-with-the-host-home)                      |
| Q110 | `/status` and `/metrics` form an admin surface, disabled by default, whose tokens are disjoint from device tokens and session keys                          | [§ Observability: the admin surface](#observability-the-admin-surface)                           |
| Q111 | A refusal the proxy decides from its own registry (no account, not served host, inactive, locked, …) is a final `403`; `502` only relays a provider verdict | [Held logins § Decisions](Remote-LLM-Proxy-Held-Logins.md#decisions)                             |
| Q112 | The relay dials the proxy's last working address when a lookup fails, and retries a transient dial per tunnel (Q103's schedule)                             | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q113 | Operator decision, 2026-10-30: a second, narrowly-scoped CA (not a widened fleet CA) signs for agy's Unleash host, selected per connection by SNI           | [Trust § Per-host CA selection](Remote-LLM-Proxy-Trust.md#per-host-ca-selection)                 |
| Q114 | A wait-out the agent's hold limit cannot serve switches to a permitted alternate; a `429` passed on is counted by cause; the build is in `/status`          | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q115 | The relay also dials its proven address when a lookup answers without it; refusals name their cause; capture directories are `0700`                         | [Launch § Decisions](Remote-LLM-Proxy-Launch.md#decisions)                                       |
| Q116 | A fault body is classified on its decoded content (gzip, deflate, br, zstd, stacked); the agent gets the bytes unchanged                                    | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q117 | Operator decisions, 2026-11-10: an unanswered introspection keeps a token's last good answer (kept across restarts); only a server answer ends it           | [LLM-Request-Capture.md § Hub outages](LLM-Request-Capture.md#device-token-hub-outages)          |
| Q118 | An unnamed session whose account is removed or inactive is moved to another; the relay passes on its re-registration refusal, backing off to 5 min          | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |
| Q127 | An ACP client's `codex-acp` (Q96) carries the user's hook trust as Q101 does, in the bridge's `CODEX_CONFIG` object; not the deprecated bridge              | [Placeholder logins § Decisions](Remote-LLM-Proxy-Placeholder-Logins.md#decisions)               |
| Q128 | An agy quota refusal holds its model group on the account until the reset Google states; the other group stays usable                                       | [Account selection § Decisions](Remote-LLM-Proxy-Account-Selection.md#decisions)                 |

## Open Questions

None. The seven questions of the vault account registry (Q67-Q79) were
resolved on 2026-10-26, each with its recommended option
([Vault-Account-Registry.md § Open Questions](Vault-Account-Registry.md#open-questions)),
and its revision (Q81-Q92, approved 2026-10-27) raises none. Every earlier question is
resolved; the resolutions are indexed
in [§ Decisions](#decisions) and kept, with their rationale, in the file each
row names. The last one, RLP-AREQ3 on a headless Linux proxy host, is
answered by Q62; RLP-AREQ5's guest channel and guest authentication by Q63
and Q64.

## Key Integration Tests

Implemented (the processes run on separate `127.0.0.1` ports rather than in
separate network namespaces, decision Q16):

- **Client authentication of the forwarding proxy**
  (`crates/llm-api-proxy/tests/proxy_client_auth.rs`, the real `proxy`
  binary in front of a recording local backend): under a token mode, every
  client route refuses a missing, unknown or malformed credential `401` with
  the client realm's challenge and nothing reaches the backend; a valid token
  in `Authorization`, `Proxy-Authorization` or `x-api-key` is served and the
  backend sees neither the token, nor any copy of it in another header, nor
  `Proxy-Authorization`; `/prepare-session` refuses weak session keys
  `400`; a session idle past `--session-idle-timeout` is removed unasked and
  its key refused, while one in use beside it stays; a busy session ends at
  `--session-max-lifetime`, which `/prepare-session` reports as `expires_at`;
  a group-readable
  token file is a start failure; a prepared session key authenticates only a
  session an authenticated client prepared and has not ended; `--host 0.0.0.0`
  and `--host ::` without `--client-auth` refuse to start, and so do
  `0.0.0.0`, `::`, a LAN address and an IPv4-mapped address with
  `--client-auth none`, which serves local callers on `127.0.0.1`; a loopback
  proxy without the flag serves local callers as before. A Responses
  WebSocket opened with a session's key has its next turn refused
  `session_ended` once the session ends, with nothing sent upstream
  (`responses_ws_turns_stop_when_their_session_ends` in
  `crates/llm-api-proxy/src/main.rs`); the same file shows that a Cursor
  round, a slowly arriving request body and a WebSocket upgraded after its
  session ended are refused with nothing sent upstream, and the session
  manager's unit tests drive concurrent prepares, lookups, ends and sweeps. Unit tests cover the
  mode parsing, the credential decision and the listener check
  (`crates/llm-api-proxy/src/client_auth.rs`).
- **Listener bounds of the forwarding proxy**: the real `proxy` binary closes
  a silent connection at its head deadline, caps connections that are not
  admitted while an admitted client is served, closes a connection on a
  refused request, and fits its slots to a low descriptor limit
  (`crates/llm-api-proxy/tests/proxy_listener_bounds_cli.rs`). With short
  limits, a slow head, an idle connection, a stalled body and connections over
  each cap are ended, while a streamed answer, a slow handler, a WebSocket
  and an HTTP/2 tunnel stay open for longer than the idle time; an HTTP/2
  connection carries refused and admitted requests side by side, and one whose
  session has ended is closed after its idle time like any other
  (`crates/llm-api-proxy/tests/proxy_listener_bounds.rs`). The command's own
  `/v1/responses` route opens its WebSocket over HTTP/1.1 only
  (`crates/llm-api-proxy/src/main.rs`).
- **The admin surface** (Q110, `crates/llm-api-proxy/tests/admin_surface.rs`,
  the real binary on both commands): with no `--admin-auth` the status and
  metrics routes answer `404` while liveness is public; a device token (every
  form a device sends) and a prepared session's API key are refused `401` on
  them; an admin token is refused `403` on `/capture-sessions`, `CONNECT`,
  base-URL requests, `/prepare-session` and `/v1/messages`, even when it is
  also listed as a device token, and nothing reaches the provider; a valid
  admin token reads a status and an exposition that report the capture
  session, its live load, the exchange, the account's health and the
  provider's limit window; `--admin-auth none --admin-listen` serves only the
  admin routes on its socket, and the main listener answers them `404`; `--admin-listen` without a mode and a
  group-readable admin token file refuse to start. A session switched off a
  limited account, through the real device relay's shim link and without a
  shim, is counted in `switching.switches` and `switching.shim_outcomes` and
  in `account_switches_total` and `switch_shim_outcomes_total` with its
  agent, reason and outcome; every exposition parses (each family has
  `# HELP` and `# TYPE`, each sample line is well formed), and neither
  document carries a token, a token digest, a device id or a capture session
  id of the test. Unit tests cover the
  parsing, the modes and the exposition format (`crates/llm-api-proxy/src/admin.rs`,
  `remote/observability.rs`, `proxy_admin.rs`).

- **No test reaches a real provider from the proxy.** `serve-remote` calls
  providers itself (held-login and Google refreshes, issuer discovery,
  Cursor's API-key exchange) besides forwarding devices' requests. Every
  `--route HOST=URL` applies to all of those calls, and every test harness
  that starts `serve-remote` sets `AH_TEST_PROXY_OUTBOUND_LOOPBACK_ONLY=1`
  (`ah_credentials::outbound_guard`): each of the proxy's outbound clients
  then resolves only `localhost` and refuses every other host name before a
  connection is made, so a host a test did not route (or a route a client
  ignored) fails the test instead of presenting a fake credential to the
  real provider. The switch only refuses, so it is honoured in every build
  (`a_guarded_client_reaches_only_loopback`;
  `an_unrouted_exchange_is_refused_by_the_outbound_guard`,
  `crates/llm-api-proxy/tests/remote_cursor.rs`). It was added after a
  `serve-remote` that applied `--route` only to the token-endpoint hosts sent
  a fake Cursor test key to the real `api2.cursor.sh` exchange.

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
  rejected by every TLS verifier an agent checks the proxy CA with
  (`remote_proxy_ca_out_of_scope_leaf_rejected_by_agent_tls_stacks`,
  `crates/llm-api-proxy/tests/remote_proxy_ca.rs`): rustls, curl, Node.js, Bun, and
  Go's verifier on Linux and, on macOS, through the system trust settings the
  launch installs the CA into (`agy`).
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
- Proxy-side account selection and repository policy (Q33-Q38,
  `crates/llm-api-proxy/tests/remote_account_selection.rs`): twelve
  sessions spread four per account over three accounts under a cap of four;
  a session keeps its account across requests, a proxy restart, a new
  capture session of the same AH session and a fork's hint; a named account
  wins but not outside the policy; a governed session gets only permitted
  accounts and the policy error when none is; a near limit is held and
  replayed on the same account and a far one switches inside the policy;
  a single `401` moves no session while `401`s persisting past the window
  mark the account unhealthy and switch it (Q95)
  ([Account selection § Key Integration Tests](Remote-LLM-Proxy-Account-Selection.md#key-integration-tests)).
- agy's Google login is served through the proxy and refreshed there; agy's
  own refresh never reaches Google (Q32,
  [Remote-LLM-Proxy-Google-Logins.md § Verification](Remote-LLM-Proxy-Google-Logins.md#verification)).
- Fleet deployment (Q49-Q51): a host holding a copied `umk.json` enrolls as
  a vault device and refuses another vault's grant; `push
--include-rotating` with no custodian seals and uploads no rotating login;
  an agy login pushed from a device is served on the proxy host with the
  OAuth client recorded on the device, and one without a client is named
  so and served once `pull` records it
  ([Custody § Verification](Remote-LLM-Proxy-Held-Login-Custody.md#verification),
  [Google logins § Verification](Remote-LLM-Proxy-Google-Logins.md#verification)).
- No rotating login is distributed (Q59, Q60): `push` and `sync` on the
  proxy's store upload no copy of its Codex and grok logins, `add` and
  `mint` on a device keep the login there, and a copy an older release
  uploaded is never materialized or uploaded again, and `share` refuses one
  ([Custody § Verification](Remote-LLM-Proxy-Held-Login-Custody.md#verification)).
- Gemini CLI's Google login is served and refreshed the same way, its
  token-info check and placeholder refresh answered by the proxy; a Gemini
  API key is presented on the Gemini API only; the real Gemini CLI completes
  a turn on both (Q48, same section).
- A Cursor API key is exchanged on the proxy host and serves two devices;
  each device's exchange of the placeholder is answered by the proxy and
  never forwarded; a Cursor login is presented without custody; the real
  `cursor-agent` completes a turn on both (Q45-Q46,
  [Remote-LLM-Proxy-Cursor.md § Verification](Remote-LLM-Proxy-Cursor.md#verification)).
- A Goose key and a Qwen Code key are presented on their provider's or endpoint's host
  only, a Copilot GitHub token replaces Copilot's `openshell:resolve:env:` placeholder on
  `api.githubcopilot.com` only, a held ChatGPT or grok login serves Goose sessions too, and
  the real Goose (on keys and a held ChatGPT login), Qwen Code and Copilot CLI complete a
  turn on them (Q53-Q55, Q57,
  [Remote-LLM-Proxy-Goose-Qwen-Copilot.md § Verification](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#verification)).
- CA key custody and trust (RLP-AREQ2-4): a CA state directory with an OS
  store writes no key file, falls back to `ca-key.pem` only where the store
  does not exist and the platform allows it, moves a file key into the store
  and deletes the file only once the store holds the identical key, and a
  rotation retires the old key everywhere
  (`crates/llm-api-proxy/src/remote/state.rs`, tests after "Key custody");
  the device CA keeps its key only in the store and covers the intercepted
  hosts (`crates/llm-api-proxy/src/device_ca.rs`); a `raw-tls-mitm-launch`
  writes `ca.pem` and never `ca-key.pem`
  (`crates/llm-api-proxy/tests/session_trust_launch_gate.rs`). `ah health`
  reports a missing device CA, an untrusted or mismatched CA, a key in a
  file, a missing key and a wrong access list, and `fix-proxy-trust`
  repairs each after confirmation, keeps a file whose deletion was declined,
  changes nothing in explain mode and never trusts an unconstrained or
  unverified CA (`crates/ah-cli/src/health/proxy_trust/tests.rs`, fakes on
  every host); agy on macOS launches only with the CA trusted
  (`agy_on_macos_requires_the_system_trust_of_the_proxy_ca`). On macOS only,
  against a throwaway keychain: the access list names exactly the trusted
  binaries, another binary is refused without a dialog, and a foreign access
  list is reported (`crates/ah-macos-keychain/src/imp.rs`,
  `crates/ah-proxy-ca-custody/src/macos.rs`). ☐ Not yet run on a Mac.
- The CA key as a systemd credential (Q62): a credential that is a symlink,
  readable by others or writable by group or others is refused
  (`crates/ah-proxy-ca-custody/src/systemd_credential.rs`); the credential
  takes precedence over a store and a key file that would fail, a stale one
  is skipped after a rotation, a directory without a CA is refused, and a key
  file is deleted only once this process reads the credential holding the
  key, never on serve-remote's record alone
  (`crates/llm-api-proxy/src/remote/state.rs`, tests after "The systemd
  credential"); the real `serve-remote` serves from the credential with the
  key file gone, records `systemd-credential`, writes the key nowhere, refuses
  a world-readable credential, and serves a key encrypted and decrypted by the
  real `systemd-creds` where the host key already exists or
  `AH_TEST_REQUIRE_SYSTEMD_CREDS=1` asks for it, a recorded skip otherwise
  (`crates/llm-api-proxy/tests/serve_remote_systemd_credential.rs`);
  `ah health` reports `systemd-credential` and `fix-proxy-trust` names the
  migration steps and deletes the file after confirmation
  (`crates/ah-cli/src/health/proxy_trust/tests.rs`,
  `crates/ah-cli/tests/health_proxy_trust_e2e.rs`).
- Devcontainer and VM guests (RLP-AREQ5, Q63-Q66): a guest relay serves a
  connection only under its own capture session and with its own guest key,
  refuses another session's key, no key and the device token, and is gone
  with its open tunnels once its session ends
  (`crates/llm-api-proxy/tests/guest_relay.rs`); the real `ah agent start`
  serves a `--network host` container and a QEMU/KVM guest (user-mode
  networking, `10.0.2.2`) through a guest relay, each guest's request served
  under one capture session, and nothing the guest held, nor the launch
  request, carries the device token, the capture session id, a real
  credential or the CA's key; the real Claude Code in the container reaches
  the provider through the relay; a bridged devcontainer and a Tart VM are
  refused (`crates/ah-cli/tests/remote_llm_proxy_e2e.rs`, gated by
  `AH_TEST_REQUIRE_DEVCONTAINER`, `AH_TEST_REQUIRE_KVM` and
  `AH_TEST_REQUIRE_REAL_AGENTS`).
