# Remote LLM Proxy

> **Status:** ✓ Implemented — milestones M0-M5 of
> [2026-10-16-Remote-LLM-Proxy.milestones.org](../milestones/2026-10-16-Remote-LLM-Proxy.milestones.org).
> The open points below were resolved conservatively there (decisions Q1-Q16),
> pending confirmation by the spec owner.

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

## Design

### The proxy service

`llm-api-proxy serve-remote` runs the MITM proxy as a service:

- **Listener:** HTTPS-proxy style (`CONNECT` plus TLS interception for the
  routed provider hosts), and base-URL style for agents configured with a base
  URL (`ANTHROPIC_BASE_URL`). TLS on the listener itself, so device-to-proxy
  traffic is encrypted even on an untrusted network.
- **CA:** generated on first start, stored with mode `0600` on the proxy host,
  and rotated on request. The CA is **name-constrained** (RFC 5280 §4.2.1.10)
  to the provider hosts the proxy intercepts (`api.anthropic.com`,
  `chatgpt.com`, `api.openai.com`, `generativelanguage.googleapis.com`,
  `api.x.ai`, …). A leaked key then cannot impersonate other sites to the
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

### Failure behaviour

An unreachable proxy, a fingerprint mismatch, or a rejected token fails the
launch with a diagnostic. There is no silent fallback to direct provider
access. A fallback would send traffic around the user's chosen controls.

Remote mode applies with or without `--no-monitoring`. It refuses, with a
diagnostic, the launches it cannot route: devcontainer and VM executors, the
ACP client, browser-automation agents and Go-based agents on macOS (Q11). It
also refuses a session whose repository LLM policy restricts providers or
accounts, because the device cannot check an account of the proxy host
against that policy.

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
