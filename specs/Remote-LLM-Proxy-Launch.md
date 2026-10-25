# Remote LLM Proxy: Launching Agents in Remote Mode

> Part of the [Remote LLM Proxy](Remote-LLM-Proxy.md) specification: what `ah <agent>` does on a device in remote mode,
> which agents it applies to, and which launches it refuses.

## Client side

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

## Which agents remote mode applies to (decision Q31)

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
  `--account` was named and the proxy host has no active account of the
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
agents have an active account there), so devices need no list that must be
kept in step with it. The fallback keys on the proxy's answer about the
**agent**, not about an account or the connection, because only that answer
says the operator did not ask for this agent to be proxied.

## Failure behaviour

An unreachable proxy, a fingerprint mismatch, or a rejected token fails the
launch with a diagnostic. There is no silent fallback to direct provider
access. A fallback would send traffic around the user's chosen controls.
The only direct launches in remote mode are the configured ones of
§ Which agents remote mode applies to (Q31), each announced on stderr.

Remote mode applies with or without `--no-monitoring`. It refuses, with a
diagnostic, the launches it cannot route: devcontainer and VM executors
(☐ to be served by the relay on the host, RLP-AREQ5,
[§ Devcontainer and VM guests](#-devcontainer-and-vm-guests)), the ACP
client, browser-automation agents and the Cursor GUI, whose window belongs to
the running Cursor application (Q47,
[Remote-LLM-Proxy-Cursor.md § The Cursor GUI](Remote-LLM-Proxy-Cursor.md#the-cursor-gui-decision-q47)),
and the Antigravity GUI, whose launch attaches to the running Antigravity
application (Q56,
[Remote-LLM-Proxy-Goose-Qwen-Copilot.md § The Antigravity GUI](Remote-LLM-Proxy-Goose-Qwen-Copilot.md#the-antigravity-gui-decision-q56)). A Go-based agent on macOS (agy, Q11 as
amended by RLP-AREQ2) is launched only when the system trust settings trust
the verified proxy CA, which installation sets up; otherwise the launch fails
naming `ah health fix-proxy-trust`, and never changes the trust itself (🚧
implemented, macOS verification pending,
[Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)).
A session under a repository LLM policy is served: the capture session
carries the policy and the proxy host holds its account choice to it; the
launch fails before the agent starts only when no proxy-host account
satisfies it (`disjoint-repository-llm-policy`, never a direct launch;
RLP-AREQ6,
[Credentials-Management.md § Repository LLM policy in remote mode](Credentials-Management.md#-repository-llm-policy-in-remote-mode)).

## ☐ Devcontainer and VM guests

_Serves: [RLP-AREQ5](Remote-LLM-Proxy.md#rlp-areq5-devcontainer-and-vm-guests-are-served-by-the-relay-on-the-host)._
☐ Planned (gap G11 of
[Remote-LLM-Proxy-Coverage.md](Remote-LLM-Proxy-Coverage.md#gaps)); today
these launches are refused (evidence E14 in [Remote-LLM-Proxy-Coverage.md § Evidence](Remote-LLM-Proxy-Coverage.md#evidence)).

The proxy on the host serves the guest; the relay does not move into it.
The device relay stays on the host with a per-session listener, and the
executor exposes that listener to the guest over the channel it already
sets up for the guest's enrollment daemon, or one it adds. It sets the guest
agent's `HTTPS_PROXY` (or base URL) and CA bundle to point at it, through
the credential files and environment the launch already ships to the guest
(E14). The device token and every real credential stay on the host; the
guest receives only placeholders in place of the credentials that launch
ships today. The guest agent's traffic is attributed to the capture session
by the per-session listener it reaches, not by a host process. The channels
that exist today (E14):

- **Devcontainer:** `--network host` by default, so the guest dials the
  host's loopback listener directly. With `AH_DEVCONTAINER_NETWORK=bridge`,
  the operator's own port forwarding must cover the listener.
- **Local QEMU VM:** user-mode networking reaches the host's loopback as
  `10.0.2.2`. The launch already rewrites the guest's callback URLs to it.
- **Other local VMs (Tart and others):** the guest dials the host on the
  bridge address it is given (`AH_VM_SESSION_LAUNCH_URL`); the listener must
  be bound where the guest can reach it.
- **Remote and cloud VMs:** these work only through a forwarded channel. The
  guest reaches only the fleet gateway, and the fleet QUIC `OpenTunnel`
  stream runs from the access point **into** the executor, not from the
  guest to the host. Until a guest-to-host stream exists, remote mode stays
  refused there.

Required tests: a devcontainer launch and a VM launch through the proxy,
each asserting that no device token or real credential is present in the
guest. Add the refusal test now.

## Decisions

Resolved open questions of this part. The index of every decision
(Q1-Q32) is in [Remote-LLM-Proxy.md § Decisions](Remote-LLM-Proxy.md#decisions).

- **Agents the proxy cannot serve.** With `[llm-proxy] url` set fleet-wide,
  every agent the proxy has no account for failed its launch, so remote mode
  could not be enabled for a fleet that also runs such agents.

  _Resolved (Q31, 2026-10-22):_ remote mode is scoped per agent by two keys
  of `[llm-proxy]` (the configuration has no per-agent section):
  `direct-agents`, agents that always launch directly, and
  `unserved-agents = "direct"`, which turns the proxy's
  `remote_proxy_no_account` answer (no `--account` named, no active account
  for the agent on the proxy host) into a direct launch. Both print a line
  on stderr naming the agent and the reason. No other refusal falls back:
  the refusals that say something is broken (token, CA, reachability,
  an account the proxy has but cannot present, a named account it lacks,
  `remote_proxy_ca_rotation_required`) still fail the launch
  ([§ Which agents remote mode applies to](#which-agents-remote-mode-applies-to-decision-q31)).
  No flag is added.
