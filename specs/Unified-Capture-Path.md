# One Transparent Capture Path for Local and Remote Mode

> **Status:** ☐ Planned. The authoritative requirements below were stated by
> the operator on 2026-11-01. The design is a proposal: nothing here is
> implemented yet, and the sections it supersedes describe what runs today
> (§ What this replaces). The launch-time credential question (UCP-Q1) is
> open for the operator.
>
> Namespace `UCP` (unified capture path): requirements `UCP-AREQn`,
> milestones `UCP-Mn`, questions `UCP-Qn`.

## The problem

An agent `ah` launches reaches its provider in one of two ways today:

- **Local mode** ([LLM-Request-Capture.md § Transparent interpose/MITM path](LLM-Request-Capture.md#transparent-interposemitm-path)):
  the command-trace shim redirects the agent's `connect(2)` for provider
  addresses to a loopback TLS MITM, and the agent trusts the MITM's leaf
  through process-scoped trust injection. The MITM decrypts, parses each
  exchange and sends the semantic notifications (`ExpectedEventRequest`
  frames: expected tool calls, token usage, LLM API calls) to the session's
  recorder. Outbound secret shielding runs on the plaintext.
- **Remote mode** ([LLM-Request-Capture.md § Remote-mode launch (device relay)](LLM-Request-Capture.md#remote-mode-launch-device-relay)):
  `ah` starts no local MITM. The agent is given `HTTPS_PROXY` pointing at a
  loopback device relay. The relay holds no CA and terminates no TLS. It
  forwards each provider `CONNECT` to the remote proxy, which terminates the
  agent's TLS with its own CA, replaces the agent's credentials with the
  proxy host's account, and writes only request metadata to its own
  per-session log on the proxy host.

The two modes differ in three ways that matter:

1. **The recorder gets no request capture in remote mode.** The device sees
   only ciphertext, and the remote proxy sends nothing back. AHR event fusion
   loses its earliest signal, the expected tool call that arrives before the
   agent runs the tool
   ([AHR-Event-Fusion.md § Correlation Algorithm](AHR-Event-Fusion.md#correlation-algorithm)),
   and the session loses its token usage and LLM API call records. Outbound
   secret shielding does not run, because `raw-tls-mitm-launch` refuses every
   local-interception option with `--remote-proxy`.
2. **The agent can see that it is proxied.** `HTTPS_PROXY` is in its
   environment, and a refusal reaches it as a proxy error
   (`ERR_PROXY_TUNNEL`), not as the connection error a transparent path
   would show. The routing policy of AHR event fusion requires transparent
   capture for every agent
   ([AHR-Event-Fusion.md § Provider routing policy](AHR-Event-Fusion.md#provider-routing-policy-normative-connect-redirect--ca-injection-never-base-url-override)).
3. **Two code paths do one job.** Trust injection, routing, refusals and
   their logging, the sandbox's egress rules and the tests exist twice, and
   behaviour drifts between them.

## Authoritative Requirements

Stated by the operator on 2026-11-01 (in the session that diagnosed
`ERR_PROXY_TUNNEL` in remote-mode Claude Code sessions). They change only by
the operator's decision
([Spec-Driven-Development.md § Authoritative Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#authoritative-requirements-vs-design)).

### UCP-AREQ1: Local and remote mode capture an agent's provider traffic the same way

An agent's provider traffic is captured by one transparent mechanism whether
the launch is local or remote. The only difference between the modes is
where a captured request goes next: to the provider, or to the remote proxy.
_Non-negotiable constraint (the operator's words):_ "a single code path
should cover both the local proxy and remote proxy case".

- _Rationale:_ two paths for one job drift apart, and the remote path's
  differences (an agent that can see the proxy, no capture on the device)
  are defects, not features.
- _Observed:_ a remote-mode launch sets no proxy variable in the agent's
  environment (`HTTPS_PROXY`, `https_proxy`, `ALL_PROXY` and their kin), except
  for an agent whose transport the interpose shim cannot redirect (Codex,
  [LLM-Request-Capture.md § Codex keeps its own authentication](LLM-Request-Capture.md#codex-keeps-its-own-authentication)),
  which gets them in both modes alike. The integration tests of both modes
  run the same capture listener, and differ only in its upstream.

### UCP-AREQ2: A remote-mode session gives event fusion everything a local one does

In remote mode, the session's recorder receives the same request-capture
notifications as in local mode: expected tool calls, tool results, token
usage and LLM API calls, as they happen. The session is recorded with
`llm_request_capture: true` and `event_fusion: "full"` under the same
conditions as a local one.

- _Rationale:_ the AHR file is the source of truth for replay, and event
  fusion's correlation of snapshots with tool calls depends on the capture's
  early signal ([AHR-Event-Fusion.md § Why This Matters](AHR-Event-Fusion.md#why-this-matters)).
  The operator: "the remote proxy must definitely decrypt the traffic … We
  need a proper MITM setup in place."
- _Observed:_ a remote-mode integration test with the probe agent shows the
  recorder receiving the expected events, token usage and LLM API call of a
  simulated provider exchange, and the session's monitoring record claims
  `event_fusion: "full"`. Today the same test would show none of them.

### No impersonation of the agent's own login

This is not a new requirement here. It is
[ACS-AREQ1](3rd-Party-Agents/Credential-Switching.md#acs-areq1-rotation-does-not-depend-on-impersonating-a-closed-source-agent-where-its-measured-behaviour-allows):
where an agent's measured behaviour lets the agent present a credential
itself, Agent Harbor uses that way, and the proxy rewrites no field of the
agent's own. Proxy-side substitution (M6) is the allowed alternative only
where measurements rule out every other way. ACS-AREQ1 is stated for
switching accounts. Whether it also governs the credential a remote-mode
session **starts** with is UCP-Q1 below, and is the operator's to decide.
Nothing in this design depends on the answer, except the part of the remote
proxy that UCP-Q1 names.

## Design

_Serves: UCP-AREQ1, UCP-AREQ2._

```text
 agent process tree                      device                          proxy host
 ──────────────────                      ──────                          ──────────
 connect(provider) ──interpose shim──▶  capture listener (loopback)
                                          │ terminates TLS with the
                                          │ device CA (process-scoped trust)
                                          │ parses, shields, notifies ──▶ recorder
                                          ▼
                              upstream ── local mode:  provider host (TLS, public roots)
                                       └─ remote mode: remote proxy (TLS, verified CA only,
                                                        Proxy-Authorization from the relay
                                                        credential; device token never in
                                                        the agent's reach)
```

### One capture listener

Both modes run the local-mode capture: `raw-tls-mitm-launch` with the
interpose shim, the device's capture CA and the per-agent trust variables.
Everything the listener does to a request before it leaves the device
(parsing, notifications, outbound secret shielding, the egress capture guard,
the preflight token-budget gate) is the same in both modes, and is specified
once, in [LLM-Request-Capture.md](LLM-Request-Capture.md).

The agent trusts the device's capture CA only. It never sees the remote
proxy's CA: that CA becomes a matter between the capture listener and the
remote proxy.

### The remote upstream

In remote mode the listener's upstream for a provider request is the remote
proxy instead of the provider. The listener takes over what the device relay
does today:

- **Token custody (Q6, kept).** The device token reaches the capture
  listener on the credential pipe, as it reaches the relay today, and only
  the listener adds `Proxy-Authorization` on its own connections to the
  proxy. The token is never in the agent's environment, argv or files.
- **Trust.** The listener's connection to the proxy trusts only the verified
  CA (the server's report and the optional `ca-sha256` pin), exactly as the
  relay's does now
  ([Remote-LLM-Proxy-Trust.md](Remote-LLM-Proxy-Trust.md)).
- **Reaching the proxy.** The listener dials the proxy with the relay's dial:
  the launcher's address under the sandbox (Q93), the last working address
  when a lookup fails, and the per-tunnel transient retries (Q112,
  [Remote-LLM-Proxy-Launch.md § Transient failures while the agent runs](Remote-LLM-Proxy-Launch.md#transient-failures-while-the-agent-runs-decision-q112)).
- **What crosses to the proxy.** The listener has already decrypted the
  request, so it sends the request itself rather than the agent's TLS
  session. It uses the base-URL form the proxy already serves
  (`/p/<provider-host>/<path>`, decision Q7), over HTTP/1.1 or HTTP/2 on one
  TLS connection, which also removes the proxy's second TLS interception of
  the same bytes. The proxy keeps its own routing, allowlist, account
  selection and logging. WebSocket upgrades (Codex's `responses` socket)
  cross the same way, as an upgraded `/p/` request.
- **Non-provider traffic.** It is not redirected by the shim and never
  reaches the listener, so the relay's rule of tunnelling non-provider
  `CONNECT` targets from the device (Q8) has nothing left to do.

### What the remote proxy keeps, and what it loses

The proxy keeps its routing, path allowlist, account selection and switching
(over the device's capture session), its limits, its admin surface and its
per-session metadata log. It loses nothing it needs: it no longer has to
intercept the agent's TLS, because the device has already decrypted it.

How the proxy treats the agent's own credential headers on the requests it
forwards is UCP-Q1.

### The sandbox, the notification sink and guests

- Under the Linux namespace sandbox the capture listener runs inside the
  sandbox with the agent, as in local mode. It reaches the recorder through
  the notification sink
  ([LLM-Request-Capture.md § The notification sink](LLM-Request-Capture.md#the-notification-sink)),
  and the egress allowlist admits the remote proxy's address for its port
  (Q93) instead of the provider hosts.
- A devcontainer or VM guest (RLP-AREQ5) runs its capture listener in the
  guest, with the host-side relay of RLP-AREQ5 as its upstream path to the
  proxy. The guest never holds the device token. How the guest's listener
  reaches the host relay is a refinement of
  [Remote-LLM-Proxy-Launch.md § Devcontainer and VM guests](Remote-LLM-Proxy-Launch.md#-devcontainer-and-vm-guests),
  left to UCP-M3.

### Failures the agent sees

A refusal on the remote leg reaches the agent the way a provider failure
would reach it in local mode: as the HTTP status of its own request (the
proxy's refusal, passed on with its JSON code), or, when the proxy cannot be
reached at all, as a closed connection or a `502` from the listener. It is
never a proxy error, because the agent was not given a proxy. The capture
log records every refusal with the leg that refused it, superseding the
relay's `relay-tunnels.jsonl` (Q104) with one log for both modes.

## Open Questions

### UCP-Q1: What credential does a remote-mode session start with?

> **Decision Needed (operator).** Not decided by this document.

Today a remote-mode launch gives the agent a placeholder
(`ah-proxy-managed`, or a held login's placeholder written in the agent's own
format), and the proxy drops every credential header the agent sends and
adds the selected account's
([Credentials-Management.md § Remote proxy accounts](Credentials-Management.md#remote-proxy-accounts)).
For the request headers it rewrites, that is proxy-side substitution (M6 of
[Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md#methods)),
applied at launch for every agent, including the ones (Claude Code, grok)
whose switching ACS-AREQ1 already keeps with the agent.

Options, none preferred here:

- **(a) The agent presents the account's credential itself, in every remote
  session.** The launch projects the selected account's login into the
  session's configuration in the agent's own format, as the credential shim
  writes it for a switch (M1/M1′). The proxy forwards the agent's
  credential headers untouched. This extends ACS-AREQ1 to launch. It needs
  the proxy host's credential to reach the device's session (the shim's link
  already carries it for switches). It also needs a decision about rotating
  logins, which the proxy host holds today so that only one machine
  refreshes them
  ([Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)).
- **(b) Per agent and version, by measurement, as ACS-AREQ1's decision rules
  do for switching.** The agent presents the credential itself where its
  measured behaviour allows (it reads a projected login and works with it),
  and the proxy substitutes only where the measurements rule that out, named
  in the agent's spec.
- **(c) Keep substitution at launch** (today's behaviour) and limit
  ACS-AREQ1 to switching, stating why in the requirement.

What the choice changes: the proxy's header handling, whether held logins
and the auth-host interception remain
([Remote-LLM-Proxy-Placeholder-Logins.md](Remote-LLM-Proxy-Placeholder-Logins.md)),
and what a device holds. It does not change the capture path above.

### UCP-Q2: Whose provider traffic belongs to the session?

> **Decision Needed (operator).**

The interpose shim is loaded by the agent's descendants as well: its shell
tool, test suites, nested agent CLIs. Today's remote mode has the same reach
through the inherited `HTTPS_PROXY`, and the fleet shows the cost: a Claude
session's child processes sent requests for `api.openai.com`, `api.x.ai`,
`api2.cursor.sh` and others under its capture session, and the proxy refused
1121 of them in one day. Tests that run their own MITM failed until they
unset the variables
([issue 2026-11-02, remote mode hands its proxy environment to every descendant](../issues/2026-11-02-remote-mode-hands-its-proxy-environment-to-every-descendant-of-the-agent.org)).

Options: capture only the agent's own process (and its helper processes the
agent's spec names), passing every other descendant through untouched; or
capture the whole tree but send a descendant's request to its own provider
(as local mode does) rather than to the remote proxy under the session's
account. The choice also affects what the egress capture guard may claim for
the session.

### UCP-Q3: Does the device token stay in the capture listener's process?

Q6 keeps the token in the relay, a process the agent does not control. In
this design the relay's job moves into the capture listener, which is the
same `raw-tls-mitm-launch` process, so Q6 holds unchanged. This question is
listed only so that a design that splits the listener into a process the
agent can attach to must reopen Q6. _Proposed answer:_ yes, with no change.

## What this replaces

When UCP-M1 and UCP-M2 land, these describe the past and are rewritten:

- [LLM-Request-Capture.md § Remote-mode launch (device relay)](LLM-Request-Capture.md#remote-mode-launch-device-relay),
  steps 3 to 5 (the relay in place of the capture, `HTTPS_PROXY`, and the
  refusal of the local-interception options with `--remote-proxy`).
- [Remote-LLM-Proxy-Launch.md § Client side](Remote-LLM-Proxy-Launch.md#client-side),
  "points the agent at the proxy (`HTTPS_PROXY` …)", and the relay's tunnel
  log (Q104), which the capture log replaces.
- The `HTTPS_PROXY` transport for every agent other than Codex.

Kept: Q6 (token custody), Q7 (the base-URL form, now the device's upstream
form), Q15 (the capture session in `Proxy-Authorization`), Q93 (the
sandbox's address for the proxy), Q103 and Q112 (transient failures), and
everything on the proxy host except what UCP-Q1 decides.

## Milestones

- **UCP-M1.** Remote mode runs the local capture listener with the remote
  proxy as its upstream for one agent (Claude Code), on Linux, unsandboxed:
  no proxy variable, full notifications to the recorder, shielding on. The
  remote leg uses `/p/` over the verified-CA TLS connection, with the token
  on the credential pipe. Verified by the UCP-AREQ2 test with the probe
  agent, and by the real Claude Code against a simulated provider.
- **UCP-M2.** Every agent that remote mode serves, the Linux sandbox (Q93,
  the notification sink), macOS, and the removal of the device relay's
  `CONNECT` path.
- **UCP-M3.** Devcontainer and VM guests (RLP-AREQ5).
- **UCP-M4.** UCP-Q1, as the operator decides it.
