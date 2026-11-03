# One Transparent Capture Path for Local and Remote Mode

> **Status:** ☐ Planned. The authoritative requirements below were stated by
> the operator on 2026-11-01. The design is a proposal: nothing here is
> implemented yet, and the sections it supersedes describe what runs today
> (§ What this replaces). The operator answered UCP-Q1 to UCP-Q3 on
> 2026-11-03 (§ Decisions). Two follow-up questions those answers raise,
> UCP-Q4 and UCP-Q5, are open for the operator.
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
switching accounts. The operator's answer to UCP-Q1 (§ Decisions) refines
when the proxy may touch an agent's auth headers, per agent and version. How
that applies to the credential a remote-mode session **starts** with is
UCP-Q4. Nothing in this design depends on the answers, except the remote
proxy's header handling.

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
forwards follows UCP-Q1 and UCP-Q4.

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

## Decisions

Answered by the operator on 2026-11-03. The quotations are the operator's
words, with typing slips corrected and names in brackets; the lists under
them are this document's reading of them.

### UCP-Q1: When may the proxy touch an agent's auth headers? (decided)

The question asked what credential a remote-mode session starts with. The
operator answered with the rule for every credential change, mid-session
switches included:

> "Whenever we have proven that we can rotate the credentials of an agent
> mid-session while preserving its auth headers intact, we use this path as
> we consider it less risky. For open-source agents, we can afford to study
> the source code of each version to decide which path we consider easier to
> implement (mid-session rotation through the agent is generally more
> complex). For closed source agents for which we cannot demonstrate a
> reliable way to switch credentials mid-session without interventions on
> auth headers in the proxy mid session, we study how API proxy CLI [CLIProxyAPI] does it
> and we adopt their conservative stance that third-party agents versions
> must be explicitly blessed for auth header interventions in the proxy.
> Unblessed versions fall back to stopping and resuming the session through
> restarting the third-party agent with new start-up credentials."

Read as four rules, applied per agent and version:

1. **Proven agent-side rotation comes first.** Where the measurements show
   that the agent itself can take a new account's credential mid-session
   with its auth headers untouched (M1 to M4 of
   [Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md#methods)),
   that is the path, as ACS-AREQ1 already says.
2. **Open-source agents: chosen from the source.** For each version, the
   source decides which path is easier to build, agent-side rotation or the
   proxy's header intervention. Proxy-side intervention does not have to wait
   for measurements to rule the agent-side methods out.
3. **Closed-source agents with no proven agent-side way: blessed versions
   only.** The proxy intervenes on a version's auth headers only if that
   version is explicitly blessed for it, following CLIProxyAPI's
   conservative stance. How CLIProxyAPI gates versions is to be studied and
   recorded in
   [CLIProxyAPI-Comparison.md](3rd-Party-Agents/CLIProxyAPI-Comparison.md),
   which does not describe it yet.
4. **Every other version: stop and resume.** A switch stops the agent and
   resumes the session by restarting the agent with the new account's
   start-up credentials.

What this changes elsewhere: ACS-AREQ1 allows M6 (substitution) only where
measurements rule out M1 to M4. Rule 2 relaxes that for open-source agents,
and rules 3 and 4 add the blessing and the stop-and-resume fallback. Both are
changes to an authoritative requirement. The amended ACS-AREQ1 wording is
drafted in [Credential-Switching.md](3rd-Party-Agents/Credential-Switching.md)
only after the operator approves it.

### UCP-Q2: Whose provider traffic belongs to the session? (decided)

> "Only agents need to be wired through the proxy. I think the account
> selection login must be carried out separately for each agent launch. I
> guess we can reuse the session account when agents of the same type are
> launched on a single machine (claude launching another claude instance -
> this may happen naturally by virtue of overriding CLAUDE_HOME, right?)."

- **Only agent processes are captured and sent to the remote proxy.** The
  shim leaves every other descendant's connections alone: shell tools, test
  suites, `cargo`, `curl`. They reach their destinations as they would
  without Agent Harbor, with their own credentials.
- **Each agent launch selects its own account.**
- **A nested agent of the same type on the same machine may reuse the
  session's account** (Claude Code launching Claude Code).

On the operator's question about `CLAUDE_HOME`: Claude Code has no
`CLAUDE_HOME`. It reads `CLAUDE_CONFIG_DIR`, and without it `~/.claude` under
`HOME`. An isolated-home launch sets `HOME`, `USERPROFILE` and
`XDG_CONFIG_HOME` to the session's home and removes `CLAUDE_CONFIG_DIR`
(`ClaudeAgent::prepare_launch` in `crates/ah-agents/src/claude.rs`). A nested
`claude` inherits `HOME`, so it does read the session's login without any
extra step. Reusing the login therefore comes naturally. Reaching the proxy
does not: in remote mode that login is a placeholder, which works only
because the proxy substitutes it. A nested `claude` that the shim does not
treat as an agent sends the placeholder straight to the provider, and fails.
UCP-Q5 asks how the shim treats it.

### UCP-Q3: Does the device token stay in the capture listener's process? (decided: yes)

The operator approved the proposed answer. The relay's job moves into the
capture listener, which is the same `raw-tls-mitm-launch` process, so Q6
holds unchanged. A design that moves the listener into a process the agent
can attach to must reopen Q6.

### Interim: proxy variables reaching descendants (decided: no interim fix)

Asked what to do until UCP-M1 and UCP-M2 land: nothing. Remote mode keeps
handing `HTTPS_PROXY` to descendants until this design replaces the relay
([issue 2026-11-02, remote mode hands its proxy environment to every descendant](../issues/2026-11-02-remote-mode-hands-its-proxy-environment-to-every-descendant-of-the-agent.org)).

## Open Questions

### UCP-Q4: What does a remote-mode session start with, under UCP-Q1's rules?

> **Decision Needed (operator).**

Rule 4 restarts an agent "with new start-up credentials", so an agent can be
started with an account's real credential. Today every remote launch starts
with a placeholder, and the proxy substitutes the selected account's
credential on every request
([Credentials-Management.md § Remote proxy accounts](Credentials-Management.md#remote-proxy-accounts)).
That is a header intervention from the first request. Under rule 3 it would
need a blessed version.

- **(a) Real start-up credentials for every agent.** The launch writes the
  selected account's login into the session's home in the agent's own
  format, and the proxy forwards the agent's headers untouched unless the
  version is blessed for intervention (rule 3) or chosen for it (rule 2).
  The device then holds a real login. Rotating logins (Claude Code, Codex,
  grok, Amp) refresh their tokens, and today only the proxy host refreshes
  them, so that one holder exists per login
  ([Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)). The
  device's agent would refresh too, unless the proxy answers the agent's
  refresh itself.
- **(b) A placeholder for blessed and chosen versions, a real credential for
  the rest.** Placeholder sessions keep today's held logins. The rest take a
  real login onto the device, with (a)'s refresh question for those agents
  only.

### UCP-Q5: Is a nested agent its own launch, or part of its parent's session?

> **Decision Needed (operator).**

UCP-Q2 sends only agents to the proxy, so the shim has to recognize an agent
process. The natural test is the executable: the known agent CLIs, by binary
identity. Then:

- **(a) A nested agent is part of its parent's session.** Its requests go
  under the parent's capture session and account, and its exchanges are
  recorded in the parent's AHR file. This covers same-type reuse without a
  second account selection. An agent of another type (Claude Code running
  `codex`) then has no account of its own on that capture session.
- **(b) A nested agent is a launch of its own.** The shim, or a wrapper `ah`
  puts first on the agent's `PATH`, starts it through `ah`, with its own
  capture session, account selection and AHR file. That selection prefers
  the parent's account for the same agent type on the same machine.
- **(c) Same type joins the parent; another type launches on its own.**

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
everything on the proxy host except its header handling (UCP-Q1, UCP-Q4).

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
- **UCP-M4.** UCP-Q1's rules for the remote proxy's header handling, and
  UCP-Q4 and UCP-Q5 once the operator decides them.
