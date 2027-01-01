---
title: LLM Request Capture Design Rationale
status: Draft
last_updated: 2026-11-11
---

# LLM Request Capture Design Rationale

## Overview

The LLM request-capture subsystem observes the HTTP traffic between hosted
third-party agents and their LLM/provider backends. It captures plaintext
request/response metadata, extracts provider token usage, detects tool-use and
tool-result boundaries, and emits semantic notifications that the AHR event
fusion layer can correlate with terminal output, command traces, snapshots, and
native session files.

This document is the request-capture counterpart to
`specs/Command-Execution-Tracing.md`. Command execution tracing explains
how Agent Harbor observes local processes and tool execution. This document
explains how Agent Harbor observes the network requests that caused those tool
executions.

## Goals

- Capture LLM request/response metadata without changing the third-party
  agent's production provider configuration by default.
- Preserve normal client behavior for authentication, entitlement checks,
  model discovery, account bootstrap, telemetry, and other non-inference
  provider traffic.
- Emit the same semantic notification stream from transparent MITM capture that
  the explicit mock/proxy path emits today.
- Populate AHR `LlmRequest` events with exhaustive provider token-usage data
  where the provider exposes it.
- Support deterministic, no-cost automated tests using local provider-shaped
  TLS upstreams and local custom LLM backends.
- Keep live-provider checks manual because they depend on user credentials,
  provider availability, current client behavior, and paid LLM budget.

## Non-goals

- Install a global CA root by default. The one exception is the
  name-constrained proxy CA that installation trusts on macOS
  ([RLP-REQ2](Remote-LLM-Proxy.md#rlp-req2-on-macos-installing-agent-harbor-makes-the-proxy-ca-trusted));
  a launch never changes trust settings.
- Require provider base URL override flags as the production monitoring path.
- Route all provider-host traffic to a custom backend.
- Make live OpenAI/Anthropic/Gemini/etc. calls part of ordinary CI.
- Capture arbitrary unrelated processes outside the launched Agent Harbor
  session.

## Architecture

Request capture has two supported paths.

### Explicit proxy/configuration override path

The existing deterministic test path configures the agent to use a local mock
or proxy backend through official or agent-specific configuration knobs, such
as `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`,
`CURSOR_API_ENDPOINT`, or equivalent flags.

This path remains useful because it is simple, deterministic, and easy to run
without provider credentials. It is not the preferred production monitoring
path because official configuration overrides can alter the agent's behavior.
Some clients skip auth/bootstrap flows, switch provider modes, or disable
normal service traffic when pointed at a custom endpoint.

#### Credential precedence for a proxied agent

Redirecting an agent's **endpoint** and choosing its **credential** are two
separate decisions, and only the first is unconditional.

**The base URL is always pinned.** Every launch that routes an agent through
Agent Harbor's LLM proxy sets that agent's own base-URL variables, whatever
credential the agent ends up presenting. Overriding the credential does not take
the agent off the proxy.

**The credential is chosen by this precedence**, highest first:

1. **A credential configured for the deployment.** An `[[llm-provider]]` preset's
   `api-key-file` / `api-key-env` / `api-key` for this endpoint (see
   [Configuration](Configuration.md#llm-provider-presets)), a key given as
   `--llm-api-key`, or one the proxy issued for the session. This is a
   deliberate deployment choice and it displaces anything in the environment.
2. **A credential the user has already exported.** If the user has set
   `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `AMP_API_KEY`,
   `GH_TOKEN`, or any equivalent for the agent being launched, **Agent Harbor
   leaves it exactly as they set it**. It travels to the proxy verbatim, and the
   proxy decides whether to forward it upstream or substitute its own. This is
   what makes bring-your-own-key work _through_ the proxy rather than instead of
   it: **the user can always override the credentials, and doing so does not
   take the agent off the proxy or out of capture.**
3. **A placeholder.** Only when neither of the above applies. Several agent CLIs
   refuse to launch without _some_ credential present — GitHub Copilot is the
   clearest — and fall back to an interactive login that an unattended session
   cannot complete. The placeholder exists for that reason alone. It is not a
   secret, it is never sent to a real provider, and it must never be treated as
   a configured credential.

The distinction between (1) and (3) is load-bearing: a value invented so a
binary will start is not a credential, and conflating the two silently replaces
a user's explicit choice.

**Credential aliases are decided as a group, never one variable at a time.**
Where a CLI accepts several spellings of one credential — `GEMINI_API_KEY` and
`GOOGLE_API_KEY`, `OPENAI_API_KEY` and `CODEX_API_KEY`, or Claude Code's
`ANTHROPIC_API_KEY` / `ANTHROPIC_AUTH_TOKEN` / `CLAUDE_CODE_OAUTH_TOKEN` — a
credential in any one of them satisfies the whole group, because the CLI's own
preference order otherwise decides whether the placeholder or the user's real
key wins. Where a CLI holds genuinely _different_ credentials for different
purposes — Copilot's GitHub identity (`GH_TOKEN`) versus its BYOK provider key
(`COPILOT_PROVIDER_API_KEY`) — each is decided on its own, so a user with only
one of them still gets a launchable session.

**Placeholder provenance is trusted state, not a magic string.** A caller is
allowed to configure any API-key value, including one that happens to equal an
Agent Harbor placeholder literal. Value equality must therefore never let an
untrusted task reinterpret its configured key as a placeholder and substitute
an executor operator's ambient credential at the caller's endpoint. The REST
server marks only the default provider it creates itself; that marker is kept in
the stored in-process session, omitted from serialization, and rejected if a raw
`POST /tasks` body tries to name it. The marker is propagated through complete
launch contracts and both process-launch stages. A key without that trusted
provenance is configured, regardless of its spelling.

Agent Harbor still keeps **one named, closed registry** of the placeholder
literals it issues. It is a compatibility guard only at boundaries that truly
have nothing except an old bare string — notably remote-executor admission and
Codex's unattended real-provider refusal. The registry does not confer trusted
REST task provenance. Complete REST agent contracts carry resolved credentials
in environment variables and keep them out of argv; only explicitly classified
legacy agent families retain the `--llm-api-key` compatibility handoff until
their nested launcher has a complete endpoint/credential contract. No agent
with a Supported recovery entry
([Agent-Session-Supervision.md](Agent-Session-Supervision.md) §6) is among
them: Cursor CLI gets its key as `CURSOR_API_KEY`, which `ah cursor-cli`
passes on to `cursor-agent` in the environment, and `agy`, which reads no
provider key, gets none on its command line.

Note what the REST server's stand-in means: a deployment that declares a default
**endpoint** (`execution.default-llm-provider-url`) has not thereby declared a
default **credential**. The injected key is a placeholder, so it does not
displace one the operator exported.

**An explicit auth input also stops the session home being seeded from the real
one.** When a launch has a credential — configured for it, or exported by the
operator in any form the CLI accepts — it is self-contained, so the launcher
does **not** copy the developer's real agent home (`~/.claude`, `~/.codex`,
`~/.gemini`, Copilot's and Amp's state) into the session's isolated home. Doing
so would add a second, unasked-for credential to a session that already has one.
This fence is asked off the same per-agent table as the precedence above, so it
holds for every agent rather than for whichever one it was first written for.

This precedence is a property of the launch, not of one entry point: all three
launch paths — `ah ask`'s agent dispatch, `ah agent start`'s session, and the
REST server's task executor — must apply it identically, and an agent that one
of them can pin must be pinnable by the others.

See also [Credentials Management](Credentials-Management.md#credential-precedence-for-proxied-agent-sessions).

### Transparent interpose/MITM path

The production-grade path is transparent capture:

1. The command-trace/interpose shim runs only inside the launched agent process
   tree.
2. The shim redirects selected outbound `connect()` calls for provider socket
   addresses to an Agent Harbor TLS MITM listener on loopback. The provider
   addresses are of two kinds: those the launcher resolved for each routed
   host before the agent started (literal `IP:port` rules,
   `AH_CMDTRACE_CONNECT_REDIRECTS`), and every address, IPv4 or IPv6, that
   the process's own `getaddrinfo(3)` returns for a routed host while it
   runs (host rules, `AH_CMDTRACE_CONNECT_REDIRECT_HOSTS`; the shim records
   the answers of the lookups it interposes and never resolves anything
   itself). A provider whose DNS hands out different addresses at different
   times is therefore redirected at whichever address the agent was given.
   A client that resolves without `getaddrinfo(3)` (its own DNS stub, DNS
   over HTTPS) is covered only by the literal rules. A connect that
   matches no redirect proceeds to its own destination, except under
   `AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED=1`: then the shim refuses every TCP
   connect to a destination outside the host (not loopback, not the
   unspecified address) that matches no redirect, with `ECONNREFUSED` and
   without touching the socket. Only the shim's connect hooks decide
   this: UDP, a Linux TCP Fast Open `sendto()` and direct system calls
   do not pass through them. Production launches leave it off, since agents
   legitimately reach hosts outside the capture; a hermetic test turns it on so
   that a host the redirect does not cover fails the run instead of being
   reached ([SSH-Remote-Sessions.md](SSH-Remote-Sessions.md) SRS-REQ1).
   Node agents redirected by the `NODE_OPTIONS` connect shim
   (`scripts/ah_node_connect_redirect.cjs`) honour the same variable: the
   shim fails such a connect with an `ECONNREFUSED` socket error before
   Node opens a socket. A hostname no redirect names is refused too, except
   `localhost`, since only a DNS lookup, which already leaves the host,
   could show that it names this host. The Node shim sees only TCP connects
   made through `net.Socket` (`net`, `tls`, `http`/`https`, `http2` and the
   global `fetch`); UDP, sockets wrapped around inherited descriptors and
   native addons do not pass through it. A non-Node subprocess of such an
   agent carries the native shim instead, which propagates to it from the
   capture wrapper. The hermetic remote agent matrix does not rely on the
   hooks alone: it also samples the internet sockets of the processes a cell
   started and fails the cell on any that is neither loopback nor
   unspecified (`crates/ah-cli/tests/common/socket_watcher.rs`). Sampling
   misses a connection that opens and closes between two samples, so the
   watcher is a backstop to the hooks, not a replacement for them.
3. The agent trusts the MITM leaf certificate through process-scoped trust
   injection when supported by the runtime.
4. The MITM terminates TLS, observes plaintext HTTP/1.1 or HTTP/2 traffic, and
   classifies each request. A redirected connection is routed by its TLS SNI,
   not by the address it was made to: several host names can share one
   provider address (Copilot CLI's `api.githubcopilot.com` and
   `api.individual.githubcopilot.com`), so a connection redirected for one
   routed host's address may name another host. One whose SNI names a routed
   host is intercepted under a certificate for that name; one whose SNI names
   a host with no route is relayed unopened to that host's port 443, as a
   `CONNECT` to an unrouted host is tunnelled, so the client completes TLS
   with the host's own certificate. Collection mode refuses it instead. The
   SNI is read without consuming the ClientHello, and a connection that has
   not sent its whole ClientHello record within 10 seconds is closed, neither
   intercepted nor relayed. The same bound covers the connection's first
   bytes, read to tell a `CONNECT` request from a redirected TLS connection:
   the 10 seconds run from accepting the connection, so one that sends
   nothing, or stops inside its first bytes, is closed when they pass.
   On HTTP/2 the upstream response's trailers reach the agent as the
   stream's trailers (less connection-specific fields), and a request's
   `te: trailers`, the one `TE` value HTTP/2 allows
   ([RFC 9113 § 8.2.2](https://www.rfc-editor.org/rfc/rfc9113#section-8.2.2)),
   reaches the upstream: gRPC carries a call's status in the trailers and
   its clients send `te: trailers`
   ([gRPC over HTTP/2](https://github.com/grpc/grpc/blob/master/doc/PROTOCOL-HTTP2.md);
   RLP-REQ9 in `specs/Remote-LLM-Proxy.md`). Every other `TE` stays
   hop-by-hop. A gRPC request's DATA frames are streamed upstream as they
   arrive, so a client-streaming or bidirectional call works (RLP-REQ9,
   operator 2026-12-15): a gRPC request is one whose `content-type` is
   `application/grpc`, alone or with a `+<format>` suffix or parameters
   (gRPC-Web is not one). Every check on the request head (the route, the
   path allowlist, the collection rule, the headers' rewrite and its
   refusals, a missing scope among them) runs before the upstream stream
   opens; then each DATA frame is forwarded as it arrives and its HTTP/2
   flow-control capacity released once it is queued for the upstream, the
   upstream answer's head, DATA frames and trailers reach the agent while
   the request still streams, the agent's end of stream ends the upstream
   request, and its reset resets the upstream stream (an exchange that ends
   first never presents the upstream with a whole request). Three kinds of
   request are still read whole first, because a stage needs the whole
   body: an inference request (secret shielding, the notes and the
   bootstrap, prefix normalization, the Manager feed, usage and the spend
   gate), a request the remote proxy's allowlist decides by its body (Amp's
   `/api/internal`), and every request to an auth host the remote proxy
   answers itself. A streamed request is sent once: a `401`, `403` or `429`
   answer to it is passed on (its status still observed, a `401` counting
   against the login's health), never replayed on another account; the
   request reaches the traffic capture and the plaintext recorder without
   its body, and its exchange counts the bytes forwarded. Request trailers,
   which gRPC clients do not send, are not forwarded.
   A request body that carries a `Content-Encoding`
   ([RFC 9110 § 8.4](https://www.rfc-editor.org/rfc/rfc9110#section-8.4)) is
   read decoded: `gzip`, `deflate`, `br`, `zstd`
   ([RFC 8878 § 7.2](https://www.rfc-editor.org/rfc/rfc8878#section-7.2)) and
   a list of them, up to the 16 MiB request-body bound. `requests.jsonl`, the
   semantic events, the account cache and the AHR traffic capture read the
   decoded body; the bytes forwarded upstream stay the agent's own unless
   secret shielding rewrote them
   ([Outbound-Secret-Shielding](Outbound-Secret-Shielding.md) § Content-coded
   request bodies). A body the capture cannot decode is forwarded unchanged;
   `requests.jsonl` records it with a `null` body and its coding as
   `content_encoding`, and the AHR traffic capture omits its body and names
   the coding. Capture alone never blocks a request.
   _Approved 2026-12-11 by ZK (content-coded request bodies)._
5. Known LLM inference requests may be routed to a local custom backend during
   tests.
6. Unknown and non-LLM provider requests are forwarded to the original upstream
   provider host by default.
7. Provider parsers emit semantic request, token, tool-use, and tool-result
   notifications over the recorder notification socket.
8. For a session whose agent has a verified background stream-watching tool,
   the launcher passes `--monitor-bootstrap <spec>` (and `--ah-session-id`
   explicitly), and the MITM answers the session's first main-loop Anthropic
   Messages request — of the agent's own top-level conversation, when it
   qualifies — with the Agent Harbor-synthesized `ah agent notifications` launch turn
   instead of forwarding it. The turn is recorded in
   `<out-dir>/synthesized-turns.jsonl`, is not emitted as an LLM API call, and
   is folded out of every later request before it is forwarded
   ([Agent-Notification-Channel.md § Proxy first-response monitor bootstrap](Agent-Notification-Channel.md#proxy-first-response-monitor-bootstrap)).
9. For a session whose capability-record tier is `proxy-inject`, the launcher
   passes `--proxy-note <spec>`, and the MITM appends the session's queued
   notification events to inference responses as an Agent Harbor note at a
   structured-item boundary. The capture records the provider's bytes as
   received. The note is recorded separately in
   `<out-dir>/synthesized-turns.jsonl` with its insertion offset, is never part
   of an emitted LLM API call or expected tool event, and is folded out of the
   model's turn in every later request before it is forwarded
   ([Agent-Notification-Channel.md § Active Proxy delivery](Agent-Notification-Channel.md#active-proxy-delivery-proxy-inject)).

#### Codex keeps its own authentication

Capture must not replace the credential an agent uses. Codex is the one agent
whose capture route used to change it, so its rule is stated here.

Codex's own provider transport is statically linked, so the shim cannot
redirect it. The wrapper reaches it through the MITM's explicit HTTP proxy
interface instead (`HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` child environment)
and trusts the MITM CA with `--inject-codex-ca`. Both of Codex's provider
origins are capture routes: `api.openai.com` (API-key authentication) and
`chatgpt.com` (a ChatGPT login, served from `chatgpt.com/backend-api/codex`).

- **The launch has a credential of its own.** That is an API key configured
  for the launch or exported by the operator (`OPENAI_API_KEY`/`CODEX_API_KEY`),
  or an `auth.json` with a ChatGPT login or a key in the Codex home the launch
  reads: the explicit `CODEX_HOME`, else `$HOME/.codex` for a host-home launch,
  or the AH-owned session home and the sources it is seeded from for an
  isolated one. In this case capture adds only the proxy environment and the CA.
  `CODEX_HOME`, the key and the provider origin stay as Codex would have them.
  No base URL is set, because Codex's base-URL override also moves a ChatGPT
  login off `chatgpt.com`
  ([`ModelProviderInfo::to_api_provider`](https://github.com/openai/codex/blob/main/codex-rs/model-provider-info/src/lib.rs)).
- **There is nothing to keep.** Capture still adds only the proxy environment
  and the CA: no key, no base URL and no `CODEX_HOME`. Codex then behaves as
  it would without Agent Harbor: an interactive Codex shows its own login,
  and a one-shot launch (`codex exec`, `--non-interactive`) is refused before
  it starts, naming what was checked and how to log in
  ([direct-launchers.md § One-shot launches fail fast](CLI/direct-launchers.md#one-shot-launches-fail-fast)).
- **A hermetic test chose a scenario key with
  `AH_REQUEST_CAPTURE_CODEX_API_KEY`.** Codex is pinned to the OpenAI API
  origin with that key and given a fresh AH-owned `CODEX_HOME`, so the test's
  capture route answers it. This is the only route that pins a key, and it is
  never taken without that variable.

There used to be a third route: with nothing to keep, Codex was pinned to the
OpenAI API origin with the non-secret `ah-mock-api-key` placeholder. That broke
the rule above that a placeholder is never sent to a real provider: when the
redirect was not a test's, the placeholder reached OpenAI, which answered 401
(the first fleet matrix of host-home `ah <agent>` launches, 2026-10-24). Codex's own unattended
guard did not stop it, because it treated any base URL as an endpoint of the
caller's own. OpenAI's own origins (`api.openai.com`, `chatgpt.com`) named as
a base URL are the real provider, so Codex refuses a known placeholder for
them as it does without a base URL, and never writes its custom-endpoint
placeholder for them.

Placeholder keys, and an `auth.json` holding only placeholder key material, are
not credentials, so a launch holding only those has nothing to keep. Capture
never writes the credential files themselves
([Credentials-Management.md § Credential Precedence for Proxied Agent Sessions](Credentials-Management.md#credential-precedence-for-proxied-agent-sessions)).

#### Egress capture guard

Redirecting a single literal provider IP is not sufficient to _guarantee_ capture:
Happy-Eyeballs racing, IPv6 fallbacks, alternate resolved addresses, and
DNS-over-HTTPS can send provider traffic on a path the shim did not redirect, so a
request could egress **uncaptured** while the session still reports `full`. To
close that gap:

- **All provider traffic from the launched process tree MUST traverse the MITM or
  be blocked.** The interpose enforces this default-deny for known provider hosts by
  covering every resolved address family (IPv4 + IPv6) for a routed host and denying
  direct egress that bypasses the loopback listener, rather than redirecting one
  best-effort literal IP. A known-provider connection that cannot be routed through
  the MITM is refused, not allowed to leak.
  _Status:_ the address-coverage part is in place for clients that resolve
  through `getaddrinfo(3)`: the native shim's host rules redirect every
  address a routed host resolves to in the agent's process, in both
  families (step 2 above). The refusal is still opt-in
  (`AH_CMDTRACE_CONNECT_REDIRECT_FAIL_CLOSED`, hermetic runs only), and a
  client with its own resolver or DNS over HTTPS reaches provider addresses
  no literal rule names, so the guarantee is not yet a production
  default-deny.
- **Per-agent capture self-tests.** At session start (and periodically) each agent
  runs a capture self-test that issues a **provider-shaped request to a synthetic,
  loopback-terminated sink** — a provider hostname the interpose resolves to the
  MITM's own `self-test` endpoint — and confirms it was observed at the MITM. The
  self-test **never reaches the real provider upstream**: it is short-circuited at
  the proxy so it cannot spend a BYOS third party's real token budget, and it is
  **excluded from the usage ledger / exactly-once accounting** (see [Preflight
  token-budget gate](#preflight-token-budget-gate-and-exactly-once-egress-accounting)).
  If a known provider request is seen to **bypass** capture, the session
  **downgrades its capability below `full`** (to `degraded`), and for a
  `third_party_no_store` grant the **grant fails** rather than running with a
  monitoring gap. See [Monitoring Capability Model](#monitoring-capability-model).

The public launcher contract should stay boolean:

```text
ah claude              # monitoring enabled by default
ah claude --no-monitoring
ah agent start ...     # monitoring enabled by default
ah agent start ... --no-monitoring
```

Users should not need to select `mitm` as a separate mode. The implementation
can choose the appropriate monitoring transport for each agent and platform.

#### When capture runs: the default and the opt-outs

Transparent request capture is **on by default**. Every `ah <agent>` direct
launcher and every `ah agent start` wraps the agent in the capture proxy
whenever monitoring is on. Nothing has to be set to get it. Two existing
switches turn it off:

- **`--no-monitoring`** turns monitoring off as a whole, and request capture
  with it. The recording reports the "Monitoring disabled" profile
  ([Monitoring Capability Model](#monitoring-capability-model)).
- **`AH_REQUEST_CAPTURE` set to `0`, `false`, `no` or `off`** (in any case)
  turns off request capture only. Monitoring stays on, and the recording
  reports the degraded profile. This is a developer override, used mainly by
  tests whose agent must reach its endpoint directly.

`AH_REQUEST_CAPTURE` set to `1`, `true`, `yes`, `on` or `required` names
the default explicitly: it wraps exactly the launches the default wraps.
Unset, empty and any other value leave the default in place.

**A launch with its own endpoint is captured, and its traffic goes to that
endpoint.** Such a launch uses `--llm-api`, or the agent's own base-URL
variable is set in its environment: `ANTHROPIC_BASE_URL` (Claude);
`OPENAI_BASE_URL`, `OPENAI_API_BASE` or `CODEX_API_BASE` (Codex);
`OPENAI_BASE_URL` (OpenCode and Qwen); `GOOGLE_GEMINI_BASE_URL` (Gemini);
`GROK_CLI_CHAT_PROXY_BASE_URL`, `GROK_API_BASE_URL` or `GROK_MODELS_BASE_URL`
(Grok); `CURSOR_API_ENDPOINT` (Cursor); `COPILOT_PROVIDER_BASE_URL`
(Copilot); `AGY_API_BASE_URL` (AntiGravity); `OPENAI_HOST` (Goose); and
`AMP_URL` (Amp). The wrapper captures it like any other launch, with the
endpoint the launch named as the upstream: the capture proxy records each
exchange and forwards it to that endpoint, never to the provider's production
host.

- Where the wrapper redirects the agent through its base-URL variable (Claude's
  `ANTHROPIC_BASE_URL`), it points the variable at the capture proxy and hands
  the proxy the launch's value as the route's upstream.
- Where it redirects at the network (an environment proxy, the local TLS
  endpoint, trust injection or the interpose shim), the launch's route covers
  the endpoint's host and port, with the endpoint as the upstream, besides the
  provider's production hosts. A plain-HTTP endpoint, such as a local backend,
  is proxied the same way.
- The proxy classifies the requests to that endpoint by the agent's provider
  protocol, so inference exchanges become `LlmApiCall` records as they do on a
  production host.

**An endpoint of another API type is converted, streaming.** The operator, 2026-12-09 (relayed by voice-mgr): a
provider the user names "must also name the provider type (OpenAI or
Anthropic). We pass this information to the proxy, so the proxy can reach this
provider"; the conversion is to "stream properly".

- **Where the type comes from.** A launch given an `[[llm-provider]]`
  (`--llm-api <name>`) carries the entry's `api-style`
  ([Configuration.md → LLM Provider Presets](Configuration.md#llm-provider-presets)):
  `anthropic` is Anthropic Messages, `openai` is OpenAI Chat Completions. The
  launch passes it to the proxy with the route, as the upstream's type. A
  launch given a bare URL names no type, and its endpoint is taken to speak the
  agent's own protocol.
- **When the proxy converts.** Only when the upstream's type differs from the
  agent's protocol (Claude Code speaks Anthropic Messages, Codex OpenAI
  Responses, OpenCode OpenAI Chat Completions or Anthropic Messages as it is
  configured). The proxy then rewrites each request into the upstream's type,
  sends it to the upstream's path for that type with the entry's key in that
  type's header, and rewrites each response back into the agent's protocol.
  Where the types match, nothing is converted, as today.
- **Streaming.** A request the agent sends with streaming on is sent upstream
  with streaming on, and the response is converted event by event as it
  arrives, never buffered into a whole answer first. The agent receives a
  complete, valid stream of its own protocol: for Anthropic Messages,
  `message_start`, a `content_block_start`, its deltas and its
  `content_block_stop` for each text, thinking and tool-use block with its own
  index, then `message_delta` with the stop reason and usage, and
  `message_stop`; for OpenAI, the chunks (Chat Completions) or the typed events
  (Responses) of that protocol, each tool call with its own index. An error
  the upstream reports mid-stream reaches the agent as its protocol's error
  event. A request without streaming is converted whole, request and response.
- **What is recorded.** The capture records the exchange as the agent sent
  and received it, classified by the agent's protocol, as on any route, with
  the upstream's type and the usage the upstream reported.

_Approved 2026-12-09 by ZK (LRC streaming conversion)._

The launch records the captured profile. A launch given
`--llm-api-proxy-url` is not wrapped: its endpoint is an Agent Harbor LLM API
proxy, which captures the traffic itself on the
[explicit proxy path](#explicit-proxyconfiguration-override-path).

Two cases take precedence over the rules above:

- **AntiGravity with `--llm-api`** is wrapped whenever monitoring is on and
  the launch is not nested, whatever `AH_REQUEST_CAPTURE` says. `agy` has no base-URL override, so the
  capture wrapper is the only way its custom backend is reached. With
  `--no-monitoring`, or where no wrapper can be built, the launch is refused
  ([LRC-REQ10](#lrc-req10)).
- **Capture never nests.** An agent launched inside a captured session is
  already in the outer proxy's path. The wrapper marks its child with
  `AH_REQUEST_CAPTURE_ACTIVE=1`, and a launch that sees the marker is not
  wrapped again.

One predicate makes this decision for every entry point:
`ah_agents::request_capture::transparent_request_capture_enabled`. The Grok
adapter consults it too, because it moves an API-key Grok launch to the
`cli-chat-proxy.grok.com` origin only when capture runs.

A captured launch must look the same to its caller as an uncaptured one, in
which the agent replaces the launcher process. The wrapper adds two processes
between them: `ah agent start` waits for `llm-api-proxy`, and the proxy waits
for the agent. On Linux and macOS each of them runs its child as a stand-in
(`ah_proc_contain::forward_signals::run_as_stand_in`). `SIGTERM`, `SIGHUP`
and `SIGINT` addressed to the launcher reach the agent. The terminal's own
Ctrl-C, which the agent already received, is not sent a second time, and
neither is a stop the command supervisor sent the whole tree. The child is
killed when its parent dies, and the launcher exits with the agent's code. A
session stop, a closed terminal or a killed launcher therefore ends the agent
as it did before capture was on by default.

The two platforms tell these cases apart differently. Linux reports where a
signal came from (`si_code`): the kernel's Ctrl-C, a `kill(2)`, or a queued
signal marked as the supervisor's. It kills the child with the parent-death
signal (`PR_SET_PDEATHSIG`). Darwin reports at most the sender's pid, and not
even that for a signal that was pending, so on macOS a `SIGINT` is read as the
terminal's Ctrl-C, which a child in the launcher's process group already
received. A `SIGTERM` or `SIGHUP` is passed on unless
the supervisor the launcher runs under wrote it down for that launcher before
sending it to the whole tree, in the record it names in `AH_TREE_STOP_RECORD`
([CLI/server.md § Signals and exit status](CLI/server.md#signals-and-exit-status)).
Each launcher reads that variable for itself, and the agent does not inherit
it. macOS has no parent-death signal, so a watchdog process forked from the launcher watches both the launcher and
the child with `kqueue` and kills the child if the launcher exits first.
For the same reason the command-trace shim that the wrapper loads into the agent
does not log to the agent's stderr unless its log is asked for: `AH_CMDTRACE_LOG`
set to `1`, `true`, `yes` or `on` turns on the shim's own diagnostics, and
`STACKABLE_HOOKS_LOG=1` those of its interpose-hook layer. Unset, `0` or any
other value is silence, and a recorder passes its caller's value (or `0`) to the
agent explicitly rather than leaving it to inheritance.

A default that cannot be met fails open, as described under
[Current Implementation Status](#current-implementation-status): the agent
launches and the recording reports the degraded profile. A launch that reaches
its backend only through the wrapper is refused instead
([LRC-REQ10](#lrc-req10)). The installed `agent-harbor` package ships
`llm-api-proxy` in `bin/` and the command-trace shim in `lib/`, next to `ah`,
so the default also works outside a development tree.

<a id="lrc-req10"></a>

#### LRC-REQ10: An `agy` launch with `--llm-api` is refused with `--no-monitoring` and where no capture wrapper can be built `[status:proposed]`

approval: pending

The backend an AntiGravity launch names with `--llm-api` is reached through
the capture wrapper. `ah agent start` refuses such a launch before the agent
starts in two cases, and names the backend, the reason and what to change:

- with `--no-monitoring`, which turns the wrapper off;
- when no capture wrapper can be built on the host (no usable `llm-api-proxy`,
  command-trace shim, routes, origins, capture directory or socket
  directory). The fail-open rule above does not apply to this launch.

`AH_REQUEST_CAPTURE` set to `0` does not turn the wrapper off for this launch
(above), so it is no reason to refuse it.

Verified by `agent::start::tests::antigravity_custom_llm_api_is_refused_with_monitoring_off`,
`antigravity_custom_llm_api_is_refused_without_a_capture_wrapper` and
`tests/agent_start_agy_llm_api_unwrapped.rs`
`an_agy_backend_launch_without_monitoring_is_refused_before_agy_starts` (ah-cli).

#### The wrapper's own log

The wrapper shares the agent's terminal: with `--inherit-child-stdio` its
stdin, stdout and stderr are the ones it hands the agent, in a recorded launch
the recorder's PTY on which the agent's TUI is drawn. So its log never goes to
them. `raw-tls-mitm-launch --inherit-child-stdio`, local or device relay
(`--remote-proxy`), logs to the file `--log-file` / `--log-dir` name, else to
the file named by `AH_LOG_FILE` (`ah agent start`
passes the file it logs to itself) and, when that is unset, to the standard
`llm-api-proxy.log` beside Agent Harbor's own log, through the same bounded,
owner-only, credential-redacting writer as `ah`
(`ah_logging::init_to_file_with_filter`). This covers every in-process
component of the wrapper (the MITM, the notification socket, the device
relay, the limit recorder), at the wrapper's own filter
`info,llm_api_proxy=debug` (or `--log-level`, below). The file ignores an
inherited `RUST_LOG`: under a recorder that is `error`, the quiet default the recorder gives its child for
the terminal (`ah_recorder::pty::apply_recorded_child_logging_defaults`), not a
choice for the file. The file's filter is set instead by `AH_LLM_API_PROXY_LOG`,
which the wrapper inherits like any variable of its caller's: an `EnvFilter`
directive string in `RUST_LOG`'s syntax that replaces the default. It is a
diagnostic knob and works in both directions: it may raise the level
(`trace`, `info,llm_api_proxy=trace`) or lower it (`warn`, `error`, `off`).
An empty value is the same as none. A value that does not parse leaves the
default in force: the log file's first records include a warning naming the
variable, the value and the parse error, and the wrapper says the same in one
line on stderr when it sets up its log, before the agent starts (as for a log
file that cannot be opened, below). The stderr line is scrubbed of secrets
exactly as the record is (`redact_secret_tokens`), so neither echoes a
credential pasted into the variable. The value is scrubbed before it is
quoted, so a key after a newline, which the quoting shows as `\n`, is
caught as well. Whatever the filter, the
credential-bearing targets stay
capped. A launch that logs to its stdout or stderr still follows `RUST_LOG`
and ignores `AH_LLM_API_PROXY_LOG`. An explicit `--log-level` wins over
either variable (below).

Every `llm-api-proxy` command also takes the logging flags of the CLI policy
([Logging-Guidelines.md § Command-Line Interface Policy](Logging-Guidelines.md#command-line-interface-policy)):
`--log-file`, `--log-dir`, `--log-level` and `--log-format`, before or after
the subcommand (`ah_logging::CliLoggingArgs`, global to the subcommands).
Where a command logs is decided in this order
(`LogDestination::resolve` in `crates/llm-api-proxy/src/main.rs`):

1. `--log-file` / `--log-dir`, for every command: the file they name
   (`--log-dir` alone names `llm-api-proxy.log` in it). An explicit flag wins
   over `AH_LOG_FILE`. An empty value names nothing.
2. `AH_LOG_FILE`, only for a command `ah` starts. `ah` starts only
   `raw-tls-mitm-launch --inherit-child-stdio`: the request-capture wrapper
   of a local launch, the same in collection mode, and the device relay of a
   remote-proxy launch; `ah agent start` sets `AH_LOG_FILE` on it to its own
   log file. An agent's shell inside an `ah` session inherits `ah`'s
   `AH_LOG_FILE`, so `proxy`, `serve-remote`, `raw-tls-mitm`,
   `credential-broker-serve`, `account-cache-simulator`, `test-server` and a
   launch without `--inherit-child-stdio` ignore it: run there by hand, they
   do not log into `ah`'s file. A terminal-sharing launch run by hand in such
   a shell cannot be told apart from `ah`'s, and logs into `AH_LOG_FILE` too.
3. A launch sharing the agent's terminal (`--inherit-child-stdio`) never logs
   to it: without either of the above it logs to the standard
   `llm-api-proxy.log`.
4. Otherwise the operator's terminal: stdout, except the device relay without
   inherited stdio, which keeps stderr.

The filter is, for every destination: `--log-level <LEVEL>` when given, which
sets that level for every target and wins over the variables, as the CLI
policy has it ([Logging-Guidelines.md § Environment Variable Integration](Logging-Guidelines.md#environment-variable-integration)):
both are inherited, and an agent's shell in a recorded session carries the
recorder's `RUST_LOG=error`, which must not silently overrule a flag typed
there; else the destination's variable when set and it parses
(`AH_LLM_API_PROXY_LOG` for a file, `RUST_LOG` for stdout or stderr); else the
default `info,llm_api_proxy=debug`. The credential-bearing targets
stay capped whatever the filter. `--log-format json` writes JSON records to
the file or the terminal; plaintext is the default. A file log keeps the
`fmt` layer's ANSI colour codes, as `ah`'s file logs do.

While the agent runs, nothing of the wrapper's reaches stderr either. It
reserves its stderr from the agent's start to its exit
(`ah_logging::reserve_stderr`): ah-logging's own notices (an omitted oversized
record, a failed write, dropped records) wait for the agent's exit, and a
panic is recorded in the log file by the panic hook `ah` uses
(`ah_logging::install_panic_hook`, `record_panic`), with a one-line notice
naming the log file in place of the standard library's message, also kept
until the agent exits. A release build aborts on a panic, which on Linux ends
the agent too: the hook then writes the kept notices and its own at once.
A stop ends the reservation differently. When the wrapper exits because of a
`SIGTERM`, `SIGINT` or `SIGHUP` it received while the agent ran, the session's
terminal is being shut down (a session stop, a closed terminal) or
interrupted, so the kept notices go to the log file, not to stderr, before the
wrapper exits (`llm_api_proxy::terminal_reservation`,
`ah_logging::StderrReservation::end_into_log_file`). A `SIGTERM` or `SIGHUP`
it received is always a stop, even when the agent traps or survives it and
exits on its own: a session stop, a supervisor or a closed terminal sent it,
and the terminal is going away. A `SIGINT` the wrapper outlives is not one:
when the agent survives it (an interactive agent reads Ctrl-C as "interrupt
the turn") and later exits normally, the kept notices go to stderr after the
agent's exit, as without a signal.
On Linux and macOS the local launch and the device relay pass the stop on to
the agent and outlive it (see above), then exit with the agent's code; the relay runs
its clean-up after the agent's exit (the final traffic report, the
refused-tunnel summary) after a stop too. The wrapper exits because of the
stop when it received a `SIGTERM` or `SIGHUP` while the agent ran
(`forward_signals::termination_signals_received_while_forwarding`), however
the agent ended, whether or not a `SIGINT` came before it. This covers an
agent killed by `SIGKILL` (exit 137) after a `SIGTERM`, as a supervisor
escalates. After only a `SIGINT`, it exits because of the stop when the agent
ended on a stop too, so that the wrapper exits with `128 + N` for `SIGHUP`,
`SIGINT` or `SIGTERM` (the agent killed by one, or exiting with the code a
shell reports for that); 137 is then an exit like any other, as is every
code with no stop received. Only then does the reservation end into the
log file. Every launch on another Unix platform than Linux and macOS, local
or relay, does not pass stops on, so the signal ends the wrapper at once: there it always
exits because of the stop. While the agent runs, such a wrapper handles the
three signals (`KeptNoticesOnStop`): it writes the kept
notices to the log file (`ah_logging::write_kept_notices_to_log_file`), then
restores the signal's default action and raises it again, so it ends as it
did before. Writing them may hold the stop back by up to about 4 s before the
signal is raised again: up to 2 s for the records still queued for the log
writer, then up to 2 s for the notices themselves. The handler only wakes a watcher thread, which does the writing;
a signal it caught is acted on even if the agent exits meanwhile. A signal the wrapper inherited ignored (`nohup`) stays ignored.
Kept notices without a log file (it could not be opened) go to stderr, as at
the agent's exit.
Before the agent starts and after it exits the wrapper
may write to stderr: a log file that cannot be opened is said in one line
before the agent starts (the launch then keeps no log; it never falls back
to the terminal), and so is an `AH_LLM_API_PROXY_LOG` that does not parse,
in a line of its own after that one when both hold;
the device CA refusal (decision Q108) comes before the agent too, and the
relay's refused-tunnel summary
([Remote-mode launch](#remote-mode-launch-device-relay), decision Q104) after it.
Without `--inherit-child-stdio` the agent's output goes to the launch
directory, and the wrapper keeps logging to its own stdout (stderr for the
relay), which is its caller's; the `[llm-api-proxy]` status lines a launch
prints are suppressed with `--inherit-child-stdio`.
(`a_launch_sharing_the_agents_terminal_logs_to_a_file`,
`the_file_log_filter_ignores_an_inherited_rust_log` and
`the_file_log_filter_follows_ah_llm_api_proxy_log` and
`an_invalid_ah_llm_api_proxy_log_is_said_on_stderr_before_the_agent_starts`
in `llm-api-proxy`, and
the tests of `llm_api_proxy::terminal_reservation`;
`ah-logging/tests/stderr_reservation.rs`;
`capture_wrapper_logs_and_panics_reach_the_log_file_not_the_agents_terminal`
in `ah-cli/tests/recorder_terminal_input_e2e.rs`, which makes the wrapper
panic through the test hook `AH_LLM_API_PROXY_TEST_PANIC_TRIGGER`.)

That hook is compiled only into a build with debug assertions (development
and test builds, `#[cfg(debug_assertions)]` on `spawn_test_panic_trigger` in
`llm-api-proxy`'s `main.rs`): a release build, the one that ships, contains
neither the hook nor its variable's name, so the e2e test above needs a
debug `llm-api-proxy`. The same holds for the AgentHarborFS daemon's
`AGENTHARBORFS_DAEMON_TEST_PANIC_ON_STAT_PATH` (`stat_test_hook`).

## Process-Scoped Trust Injection

Agent Harbor should prefer per-process trust configuration over global trust
store modification.

Supported mechanisms are runtime- and agent-specific:

| Runtime / client family | Preferred process-scoped mechanism                        |
| ----------------------- | --------------------------------------------------------- |
| Node.js clients         | `NODE_EXTRA_CA_CERTS`                                     |
| Go/Rust/curl-like paths | `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, or client-specific env |
| Python clients          | `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`, or client settings |
| Agent-specific clients  | Documented enterprise/proxy CA settings where available   |

Codex and Goose verify with their platform verifier, which ignores
`SSL_CERT_FILE` on macOS, so each also gets its own variable naming the CA:
`CODEX_CA_CERTIFICATE` and `GOOSE_CA_CERT_PATH` (`raw-tls-mitm-launch
--inject-codex-ca` / `--inject-goose-ca`, chosen by
`llm_api_proxy::trust_env::TrustEnvFlags::for_agent`). An `--agent acp`
launch adds the variables of the agent its `--acp-agent-cmd` names to its
own ([SSH-Remote-Sessions.md](SSH-Remote-Sessions.md) SRS-REQ4).

Trust injection must be scoped to the launched agent process tree. Agent
Harbor should not install a global root CA as part of normal monitoring setup.
The exception is macOS, where installation (and `ah health fix-proxy-trust`)
trusts the proxy CA, name-constrained and with its key in the Keychain, so
that agents verifying only against the system trust settings can be served
([Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)).
If a client cannot be made to trust a local CA safely, that agent/platform
combination should expose a degraded monitoring capability instead of silently
disabling TLS verification.

## Selective Routing Policy

<!-- cspell:words generativelanguage -->

Transparent capture observes broadly but substitutes narrowly.

The route classifier must decide per HTTP request, not per provider host. A
custom backend is selected only when the request is positively identified as an
LLM inference endpoint that the local backend can emulate. The safe default is
to forward the request to the original upstream.

```text
known inference endpoint      -> capture, parse, optionally route to custom backend
known non-inference endpoint  -> capture or pass through according to policy, forward original
unknown endpoint              -> forward original by default
```

Provider-host examples:

| Provider host                         | Endpoint class                                       | Route when custom backend is configured |
| ------------------------------------- | ---------------------------------------------------- | --------------------------------------- |
| `api.anthropic.com`                   | `POST /v1/messages`                                  | Custom backend                          |
| `api.anthropic.com`                   | Auth, model discovery, account, telemetry, unknown   | Original upstream                       |
| `api.openai.com`                      | `POST /v1/responses`, `POST /v1/chat/completions`    | Custom backend                          |
| `api.openai.com`                      | Auth, organization/project metadata, unknown         | Original upstream                       |
| `chatgpt.com`                         | Codex subscription responses endpoint                | Custom backend                          |
| `chatgpt.com`                         | Auth, account, entitlement, unknown                  | Original upstream                       |
| `cloudcode-pa.googleapis.com`         | Gemini/Code Assist generation endpoints              | Custom backend                          |
| `cloudcode-pa.googleapis.com`         | OAuth/bootstrap/config/unknown                       | Original upstream                       |
| `generativelanguage.googleapis.com`   | Generate content / stream generate content           | Custom backend                          |
| `generativelanguage.googleapis.com`   | OAuth/bootstrap/config/unknown                       | Original upstream                       |
| Cursor/OpenCode/Copilot service hosts | Proven LLM inference RPCs only                       | Custom backend                          |
| Cursor/OpenCode/Copilot service hosts | Login, entitlement, startup, config, unknown traffic | Original upstream                       |

This policy is required because real agents can make many provider requests
for one prompt. Those requests may include startup probes, auth refreshes,
account checks, model capability discovery, telemetry, or update/config
traffic. Replacing the whole provider host with a mock backend can break the
client before the actual LLM request is issued.

### Egress authorization (residency gate)

Route classification decides _where a request may be emulated_; it does **not**
decide _whether the request may leave the boundary_. Before **every** upstream
connect and before routing to any custom backend, the proxy performs a mandatory
**egress-authorization** step against the residency policy engine. The
"forward original by default" fallthrough above is subordinate to this gate:
an unknown endpoint is forwarded only if egress authorization allows it, and on a
budget-capped or `third_party_no_store` grant it is refused (☐ planned)
([Preflight token-budget gate](#preflight-token-budget-gate-and-exactly-once-egress-accounting)).

```text
for each outbound provider request (inference OR non-inference OR unknown):
  decision = residency_engine.authorize(
      tenant_id, data_region, requested_model?, endpoint_host, endpoint_region)
  if decision.denied:
      block request with typed `residency_egress_denied` error   # fail closed
  else:
      forward / route per Selective Routing Policy, pinning decision on the record
```

- The residency engine is the **Residency-Aware LLM Routing** decision described in
  [Enterprise-Control-Plane.md §6](../platform/specs/Enterprise-Control-Plane.md#6-residency-aware-llm-routing-p0);
  the product proxy is one of its mandatory network-enforcement points. The proxy
  does not re-implement the policy; it **calls** the engine and honors its
  fail-closed decision. A disallowed region (or an endpoint with no residency-eligible
  provider contract per
  [§4.3](../platform/specs/Enterprise-Control-Plane.md#43-subprocessor-no-training-evidence))
  is **blocked at the network layer**, never silently forwarded to the original
  upstream.
- Every authorized request pins the engine's decision on its `LlmRequest`
  (`policy_version`, `route_decision_id`; see [Captured Data Model](#captured-data-model))
  so an auditor can replay which policy version admitted the egress.
- For a `third_party_no_store` session the gate is **non-overridable** and applies
  to all provider hosts, including non-inference/telemetry hosts.

### Outbound body scanning for all provider-host requests

Outbound Secret Shielding (below) is applied to **every** provider-host request
body before it is forwarded — not only to parsed inference bodies. Non-inference
provider endpoints (telemetry, traces, crash/error reports, config uploads) can
carry secrets that entered the agent's context just as easily as an inference
prompt, so "forward original" for those endpoints still runs the outbound scan
first.

- In `on` mode, a non-inference body that cannot be parsed/scanned is forwarded and
  a `degraded` event is recorded (matching the shielding `on` semantics).
- In `strict` mode and for any `third_party_no_store` session, an unparseable or
  unscannable non-inference payload is **blocked or stripped** rather than
  forwarded, so no unscanned bytes leave the boundary.

## Captured Data Model

For every observed LLM inference exchange, request capture should produce an
AHR-facing event with at least:

- Provider and normalized provider endpoint.
- Original host, method, path, protocol, and status code.
- Request timestamp and response timestamp.
- Model, when present.
- Sanitized request metadata needed for replay, debugging, and event fusion.
- Sanitized response metadata needed for event fusion.
- Tool-use blocks discovered in the response.
- Tool-result blocks discovered in subsequent requests or responses.
- Exhaustive token usage fields observed in the provider response.
- Raw provider usage JSON so newly introduced provider counters are not lost.
- **Residency decision provenance:** `policy_version` and `route_decision_id`
  from the [egress-authorization gate](#egress-authorization-residency-gate), so
  every persisted `LlmRequest` records which residency policy version authorized
  its egress.
- **Exactly-once accounting keys:** the provider-assigned request id (e.g.
  `x-request-id` / provider `id`), the client-supplied idempotency key the agent
  sent, and the **retry lineage** (a stable logical-call id plus attempt number)
  linking retries/resends of the same logical call. These let usage accounting be
  exactly-once even when a provider request is retried or replayed.
- A versioned `ProviderObservation` (see [Notification Semantics](#notification-semantics))
  carrying parse status and confidence, so an unparsed or partially parsed exchange
  is represented explicitly rather than dropped.

Payload capture must be policy-controlled. The event fusion layer needs enough
semantic structure to correlate events, but raw prompts/responses may contain
secrets or user data. Redaction and retention policy should be applied before
writing long-lived AHR records.
The opt-in full-traffic capture (`[monitoring] record-llm-traffic-in-ahr`,
[Halt-Discovery.md § LLM traffic capture in AHR](Halt-Discovery.md#llm-traffic-capture-in-ahr))
is such a record: its bodies are redacted by `ah_credentials::traffic_redaction`
(which reuses the shielding detectors) in the proxy and again in the recorder,
bounded per session, and refused for third-party grants.

The per-request `plaintext/` files of the transparent capture
(`--plaintext-artifacts`, [LRC-REQ8](#lrc-req8)) redact credential
headers, credential-named query parameters of the request line and the
bodies of recognised credential exchanges, over HTTP/1.1, HTTP/2 and a
WebSocket upgrade alike. Everything else they record is kept byte for byte,
because the recorder's fallback rebuilds `LlmRequest` events from them and a
session with request fixtures keeps them for the fixtures' readers:

- **Credential headers.** In `<seq>.request.txt` and `<seq>.response.txt`,
  the value of every header whose name carries credential material
  (`ah_credentials::traffic_redaction::is_sensitive_header_name`:
  `Authorization`, `Proxy-Authorization`, `x-api-key`, `x-goog-api-key`,
  `Cookie`, `Set-Cookie`, and any name containing `auth`, `key`, `token`,
  `secret`, `cookie`, `session`, `account`, …) is written as
  `[REDACTED:credential-header]`; the name stays. A credential-named query
  parameter of the request line is treated the same way (`?key=…` becomes
  `?key=[REDACTED:credential-field]`). Every other header is written as
  received.
- **Credential exchanges.** An exchange to a token endpoint host
  (`ah_domain_types::REMOTE_PROXY_AUTH_HOSTS`, e.g. `oauth2.googleapis.com`),
  to a path whose last segment is `token` or `tokeninfo`, or whose request
  body carries an OAuth `grant_type` (a JSON object or a form) has both
  bodies redacted field by field: in a JSON or form body the value of every
  credential field (the header-name rule, plus `code`, `code_verifier`,
  `device_code`, `assertion` and `client_assertion`; `token_type` is kept)
  becomes `[REDACTED:credential-field]`, a JSON body is re-serialized
  compactly, and the exchange's own header credentials and the shielding
  detectors are then applied to the rest. A body that is neither JSON nor a
  form, a JSON body that has not fully arrived, or one over 64 KiB is
  written as the single marker `[REDACTED:credential-exchange]`.
- Every other body, a model request's or response's among them, is not
  scanned or changed, whatever it carries: a secret in an ordinary body, or
  in an exchange these rules do not recognise as a credential exchange, is
  written as it is
  (internal issue record).

### Preflight token-budget gate and exactly-once egress accounting

Before an inference request is forwarded upstream, the proxy runs a **preflight
budget gate**. An inference request here is each generation the provider can
bill: an HTTP inference request, and each generation a recognized long-lived
transport carries (each `response.create` message on a Responses WebSocket), so
a socket admitted once cannot start further generations unreserved. A WebSocket
upgrade by itself reserves nothing.

1. **Estimate** the maximum tokens the call can consume (prompt tokens already
   present plus the request's `max_tokens`/output cap).
2. **Reserve** that maximum against the authoritative usage ledger (the
   `usage_ledger` in
   [Platform-Commercial.md](../platform/specs/Platform-Commercial.md#5-standalone-billing-service-ah-billing)),
   once per **attempt**, keyed by the **proxy-minted logical-call id** and the
   attempt number — the retry lineage the reconcile step (4) uses — **not** by the
   client-supplied idempotency key, which agents may omit. A logical call is one
   request the agent sent: the proxy mints its id when the request arrives and keeps
   it for every attempt the proxy itself makes of that request (a replay after a
   `429` or a lost connection, a move to another account). A request the agent sends
   again is a new logical call unless it carries the client idempotency key of an
   open one; the proxy never infers a retry from an equal body, which would merge
   two deliberate identical calls. Each attempt reserves on its own because the
   provider may bill every attempt that reached it: an attempt refused before any
   byte reached the provider releases its reservation, and one whose response was
   lost stays reserved as `outcome_unknown` until its usage is known. If a
   reservation would exceed the session/grant budget, the attempt is **blocked**
   with a typed `budget_exceeded` error before any bytes egress.
3. **Stream-enforce output caps** while relaying the response, aborting the upstream
   stream if the output exceeds the reserved cap.
4. **Reconcile on completion:** replace each attempt's reservation with that
   attempt's authoritative usage from the provider, keyed by `(logical-call id,
attempt, provider request id)`, so a repeated observation of one attempt
   reconciles its ledger row exactly once, while two attempts the provider billed
   are two charges of the same logical call.

Persisting the provider request id, client idempotency key, and retry lineage on the
`LlmRequest` (above) is what makes reconciliation exactly-once across retries and
crash-recovery. For a `third_party_no_store` grant the preflight reservation is
mandatory and fail-closed: a request that cannot be reserved against the ledger is
blocked, not forwarded on optimism.

**Unclassified endpoints (☐ planned).** On a budget-capped or `third_party_no_store` grant, a
request to an endpoint that the provider profile classifies neither as inference nor as
non-billable is refused with `budget_unclassified_endpoint` before any bytes egress. The egress
gate alone doesn't cover it, because permission to leave the boundary is no budget reservation.
Other grants forward such a request under the egress gate, and it is counted. The refusal
ships only together with each provider profile's list of non-billable endpoints. A grant on a
profile without that list refuses every request that isn't inference. An endpoint is classified
only by exact method and normalized path, never by prefix. _Design choice, 2026-12-23._

## Outbound Secret Shielding

Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider.

The proxy already terminates TLS and parses each provider's request and response
bodies (above). That makes it the natural place to keep **local project secrets**
out of LLM traffic. Outbound Secret Shielding is a reversible transform stage on
the parsed payloads:

- **Request path:** before the request is relayed upstream, occurrences of known
  (and pattern-detected) secret values in the system prompt, messages,
  tool-result content, and tool-call inputs are replaced with stable placeholder
  tokens, so the provider never receives the real value. Scanning is **not limited
  to parsed inference bodies**: per
  [Outbound body scanning for all provider-host requests](#outbound-body-scanning-for-all-provider-host-requests),
  the same shielding scan runs on every provider-host request body (telemetry,
  traces, crash/error reports, config uploads) before it is forwarded, and in
  strict/third-party mode an unscannable non-inference body is blocked or stripped
  rather than forwarded.
- **Response path — trusted-session vs. untrusted-session behavior differs, because a
  reversible un-shield + an LLM is a de-obfuscation oracle.** For a **fully trusted local
  session** (no third-party grant, the agent and its outputs are trusted), placeholder
  tokens may be replaced back with the real value before the response reaches the agent,
  so a tool call that writes a shielded key writes the _real_ key. **This reversible
  un-shielding is UNSAFE for any session reachable by a third party and MUST NOT be
  used there** — no content scan at the egress boundary can save it, because the agent
  is an **obfuscation oracle**: prompt-injected to `echo '<SECRET_1>' | base64`, the MITM
  un-shields the placeholder, the agent base64-encodes the _real_ secret, and the LLM
  hands the encoded string to a site-writeback tool; a relay scanner looking for the
  plaintext finds nothing and forwards it. Chunking, hex, ROT13, chunk-splitting, etc.
  generalize the bypass. Content scanning at a boundary cannot defeat an oracle.
- **Untrusted/third-party sessions: the agent NEVER receives plaintext.** Placeholders
  stay placeholders in every agent-readable surface — shell env, files, memory, model
  I/O, tool results, and the site-facing event stream. A secret is resolved to its real
  value **only inside a trusted, out-of-process egress broker at the moment of use** for
  a **vetted destination** (e.g. an authenticated-HTTP-request broker tool that consumes
  `<SECRET_1>`, substitutes the real value into the outbound request it makes itself, and
  **never returns the plaintext or the raw response body to the agent's readable
  state**). The agent orchestrates _by placeholder_; it never holds the cleartext, so
  there is nothing for it to launder. This is the standard secret-broker pattern and it
  is the only design that survives an LLM-controlled agent.
- **Defense-in-depth at the MCP-relay boundary (still required).** The MITM never makes
  the "is this a site-writeback tool call?" judgement (a network-layer parser-differential
  an attacker could exploit). Independently, before **anything** crosses the AH boundary
  to a third party — the **arguments of any `site-writeback`/`cross-connector` tool call**
  and the **site-facing session event stream** (`/tp/{cid}/relay`) — the relay runs an
  **irreversible** placeholder/secret scan using a **stateful streaming matcher**
  (streaming Aho-Corasick / rolling buffer of at least the longest secret+pattern), so a
  secret **split across stream chunks** (`sk-ant-12` ‖ `3456789`) cannot slip through a
  stateless per-chunk check; emission is delayed until no partial-match state is pending.
  With placeholders-only for untrusted sessions there is normally no plaintext to catch
  here, but the scan stays as a backstop against any residual real value.

This is distinct from credential brokering (which protects the provider auth
credential and is handled by proxy-side credential management) and from
irreversible DLP redaction (which would break the agent). The shielding detector
is shared with the payload-redaction step above, so AHR records persist only the
shielded form and never the real secret value. Full design — manifest, detection
(known values + pattern backstop), placeholder protocol, streaming handling,
modes, and limitations — is in
[Outbound-Secret-Shielding](Outbound-Secret-Shielding.md). The session's
`secret_shielding` capability (`full|degraded|off`) is reported in the monitoring
summary alongside the other capabilities.

## Notification Semantics

The transparent MITM path must emit the same semantic notification stream as
the explicit proxy path:

- Expected tool-use events.
- Tool-result completion events.
- `LlmRequest` / `LlmApiCall` metadata.
- Token usage data.
- Sub-agent boundary hints when provider traffic exposes them.

Capturing plaintext files alone is not sufficient. The recorder and AHR fusion
layer operate on semantic notifications, not only on decoded HTTP artifacts.

Clients connect to the notification socket and go away at will, the recorder
among them. A write that finds its client gone (`EPIPE`, a reset or aborted
connection, a socket no longer connected, an end of stream) ends that
client's delivery and is logged at `debug`, never as an error of the proxy's;
any other failure of a client's delivery is an error
(`notification_socket::is_client_disconnect`).

The request-capture layer is responsible for provider-specific parsing:

- Anthropic Messages API tool-use blocks and usage.
- OpenAI Responses API function calls, custom tool calls, tool outputs, and
  usage.
- OpenAI Chat Completions tool calls and usage.
- Gemini generate-content function calls and `usageMetadata`.
- Cursor/OpenCode/Copilot/Qwen/Goose protocol-specific inference traffic where
  supported.

### The notification sink

The notification stream normally runs from a listener the capture binds to a
client the recorder connects: the recorder advertises a socket path
(`AH_NOTIFICATION_SOCKET`), the capture proxy binds it, and the recorder
connects and reads. A capture that the Linux local sandbox runs cannot do its
half. The advertised socket lives in an Agent Harbor endpoint directory, and
the sandbox carries every such directory **read-only**, so that no sandboxed
process can put a listener where an unsandboxed client connects
([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
§5.4.1). That rule stays: the recorder is exactly the kind of unsandboxed
client it protects, and the fix is not to unseal the directory.

What the seal does not stop is `connect(2)`. So the channel is turned around
for that case:

- A recorder that consumes a capture's notifications also binds a **sink**:
  an owner-only (`0600`) Unix listener in an endpoint directory of its own
  session (beside the notification socket when the recorder allocated it,
  `notify-*/sink.sock`, else `sink-*/sink.sock`), exported to the recorded
  command as `AH_NOTIFICATION_SINK_SOCKET`. Like the other endpoint variables,
  the sandbox carries that directory across read-only and hides every other
  session's.
- A capture wrapper built for the Linux local sandbox binds its own
  notification socket in the sandbox's private temporary directory (nothing
  outside can reach it) and passes the proxy `--notification-sink <path>`.
  That directory is the sandbox's `/tmp`, wherever the launcher's `TMPDIR`
  points; where the sandbox has no writable `/tmp`, the wrapper binds no
  socket and the agent starts all the same.
  One built for the macOS default sandbox binds no socket at all and passes
  only `--notification-sink <path>`, because Seatbelt refuses a sandboxed
  `bind(2)` ([LRC-REQ6](#lrc-req6)). The
  proxy connects to the sink **before it starts the agent** and sends over
  that connection exactly the stream an accepted client of its own socket
  receives (length-prefixed SSZ `ExpectedEventRequest` frames), drained at
  shutdown like one.
- The recorder takes whichever attaches first: its connection to the
  notification socket, or the capture's connection to the sink. It reads both
  the same way.
- **The sink takes one connection.** Once the recorder has accepted it, or has
  attached through the notification socket instead, it removes the sink's
  socket, so later connections fail. The capture connects before the agent
  exists, so nothing the agent runs can be first, and nothing it runs later
  can feed the recorder requests of its own. The direction of trust is the one
  the seal intends: the listener is the unsandboxed recorder, and the
  sandboxed side is only ever a client.
- A capture that cannot reach the sink within its connect budget (5 s) still
  launches the agent, fail-open as for any trusted capture whose recorder never
  attaches, and the recorder records the degraded profile at session end.

With the sink, a sandboxed session's captured requests reach the recorder as
they do for an unsandboxed one, and the session keeps the captured profile:
the recorder attached, which is the evidence the
[Monitoring Capability Model](#monitoring-capability-model) asks for. The
headless passthrough recorder, whose start profile cannot claim a capture
nobody has seen yet, records the captured profile when the capture attaches.

### LLM spans from inside the sandbox

The capture wrapper exports the session's LLM spans (and their wait child
spans and its metrics) itself
([OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
§ "Delivery to the Proxy Processes"). Under the Linux local sandbox it runs
inside the sandbox, where the configured OTLP collector is not reachable. The
collector is not one of the session's necessary services and is never opened to
the sandbox ([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
§7, "Necessary services"). Its spans leave through the daemon's session listener
instead:

- The launch gives the wrapper its session's `[telemetry.otel]` table and trace
  context, as outside a sandbox, and `AH_TELEMETRY_RELAY`, the session listener's
  telemetry ingest as the sandbox reaches it.
- With a relay, the wrapper's exporter sends OTLP/HTTP (binary protobuf) to the
  relay, authenticated with the session's capability token
  (`authorization: AhSessionToken <AH_SESSION_TOKEN>`). It does not send to the
  table's endpoint.
  Nothing else about the spans changes: the parentage of § "W3C Trace Context
  Propagation" (the request's `ah-traceparent`, the recorder's turn delivered
  through the notification sink, the session context) and the session's secret
  shield as the telemetry scanner.
- The daemon exports what it receives to the session's own collector. It keeps
  the spans' trace context, sets `ah.session_id` to the session the token names,
  and re-applies the session's content policy and its own shield
  ([OpenTelemetry-Observability-Export.md](OpenTelemetry-Observability-Export.md)
  § "Exporter Lifecycle", "Telemetry from inside a sandbox").
- A wrapper whose relay is unreachable loses those spans and counts them as its
  exporter counts an unreachable collector's. The agent's traffic is never held
  for telemetry.

A wrapper outside a sandbox, or under another platform's sandbox, exports
directly to the table's endpoint, as before.

approval: pending (operator decision 2026-12-04, relayed by fm-mgr: sandboxed capture spans reach the collector through the session listener)

<a id="lrc-req6"></a>

#### LRC-REQ6: Under the macOS sandbox the capture wrapper uses the socket-free notification sink `[status:approved]`

<!-- cspell:ignore MACSB -->

✓ Implemented for the notification channel. Operator decision of
2026-11-11, settling item 3 of "Decision needed (2026-11-08)" in
`issues/2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session.org`.
The wrapper's loopback TCP MITM listener, which this requirement does not
cover, is admitted by MACSB-REQ2 of
[Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md)
(decided 2026-11-12): the launch binds the listener on `127.0.0.1` outside
the profile and hands it to the wrapper (`raw-tls-mitm-launch --listen-fd`),
because Seatbelt cannot confine a sandboxed bind to loopback; the profile
admits the agent's connection to exactly that port; and the wrapper reaches
its routes' upstreams directly on loopback or through the host-side model
egress relay.

A capture wrapper (`llm-api-proxy raw-tls-mitm-launch`) that the macOS
default sandbox runs delivers its notifications only through the recorder's
sink: it connects to `AH_NOTIFICATION_SINK_SOCKET` before it starts the agent
and sends there the stream described above. It binds no notification socket
of its own, in the sandbox's private temporary directory (MACSB-REQ1 of
[Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md)) or
anywhere else, so the launch hands it no `--notification-socket` to bind. The
launcher treats the macOS sandbox arm as "inside the local sandbox" for this
purpose, as it does the Linux one. Everything else about the sink holds
unchanged: the recorder is the listener, the sink takes one connection, and a
wrapper that cannot reach it within its connect budget still launches the
agent and the recorder records the degraded profile.

Rationale: under Seatbelt the wrapper's `bind(2)` of its notification socket
is refused (`deny(1) network-bind`, the profile's `(deny network*)`), and
that refusal failed the whole default sandboxed, captured `ah <agent>` launch
with a bare `EPERM` before the agent ran. Allowing a sandboxed process to bind
Unix sockets would let it put a listener where an unsandboxed client
connects, which [Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
§5.4.1 forbids; a wrapper that only connects out needs no bind allowance at
all. The profile must still let the wrapper `connect(2)` to the sink, which
depends on the Unix-socket allowances not being overridden by the later
network deny. They are not: an exact-path rule wins over the unfiltered deny
in either order (measured on macOS 26 and pinned by `ah-sandbox-macos`'s
`an_exact_unix_socket_allowance_holds_under_the_network_deny`; issue
`2026-10-26-seatbelt-unix-socket-allowances-are-overridden-by-the-later-network-deny`,
closed).
This requirement covers the notification channel only, not the wrapper's
loopback TCP listener for the agent's provider traffic (MACSB-REQ2 does).

As implemented: `ah agent start`'s macOS sandbox arm builds the wrapper with
`WrapperSandbox::MacosSeatbelt`
(`ah_cli::agent_launchers::request_capture_notification_endpoint`), which
hands it `--notification-sink $AH_NOTIFICATION_SINK_SOCKET` when the recorder
offers a sink and no `--notification-socket` in any case; with no sink the
wrapper has no notification endpoint and still captures. The proxy, given
`--notification-sink` without `--notification-socket`, makes a notification
server with no listener (`NotificationSocketServer::sink_only`) and attaches
it to the sink before it starts the agent. The launch adds the sink's path
(as given and canonical) to the profile's AF_UNIX connect allowances
(`(allow network-outbound (remote unix-socket (path …)))`); measured on
macOS 26, such a rule lets the connect through whether it precedes or
follows `(deny network*)`, while a profile without it refuses the connect,
so the ordering the 2026-10-26 issue suspected does not decide this case.

Observed when it holds: a default sandboxed, captured `ah claude` launch on
macOS starts the agent; the kernel's sandbox log has no `network-bind` denial
for `llm-api-proxy`; the wrapper's command line carries
`--notification-sink` and no `--notification-socket`; and the recording
holds the agent's `LlmRequest` events with the captured capability profile.

### Versioned ProviderObservation

Provider parsing emits a **versioned `ProviderObservation`** rather than an
implicitly-shaped ad-hoc struct, so a consumer can tell a confidently-parsed
exchange from a guessed or unparsed one, and so the schema can evolve without
silently changing meaning:

```json
{
  "schema_version": 1,
  "provider": "anthropic",
  "parser_version": "anthropic-messages@3",
  "parse_status": "parsed", // parsed | partial | unknown | unparsed
  "confidence": "high", // high | low | heuristic
  "source_chunks": [12, 13, 14], // capture chunk indices the observation was built from
  "model": "claude-…",
  "tool_call_ids": ["toolu_…"],
  "usage_raw": { "...": "provider usage object verbatim" },
  "usage_normalized": { "input_tokens": 0, "output_tokens": 0, "…": 0 },
  "unparsed_reason": null // populated when parse_status != parsed
}
```

- `parse_status`/`confidence` make **unknown and unparsed** states explicit: an
  exchange the parser could not decode is emitted as `unparsed`/`unknown` (with an
  `unparsed_reason`) instead of being dropped or reported as zero-usage.
- `parser_version` and `schema_version` let the fusion layer and golden fixtures pin
  behavior per provider parser revision.
- `source_chunks` ties the observation back to the raw capture chunks it was built
  from for debugging and streaming reassembly.
- Each supported provider ships **golden fixtures** (captured request/response
  bytes → expected `ProviderObservation`) so parser changes are regression-tested and
  unknown/partial states are covered, not only the happy path.

## Monitoring Capability Model

Launchers should expose monitoring as a capability, not as an incidental side
effect of proxy setup.

Monitoring enabled:

```json
{
  "monitoring": {
    "enabled": true,
    "transport": "transparent-mitm-or-proxy",
    "llm_request_capture": true,
    "token_usage_source": "provider-response",
    "tool_boundary_source": "llm-proxy+session-file",
    "snapshot_indicators": true,
    "event_fusion": "full",
    "secret_shielding": "full"
  }
}
```

The `secret_shielding` field reports Outbound Secret Shielding posture: `full`
(active; all configured known values loaded and every request scanned),
`degraded` (`on` mode forwarded a body it could not fully scan, or the pattern
backstop was off), or `off`. See
[Outbound-Secret-Shielding](Outbound-Secret-Shielding.md).

`event_fusion: "full"` and `llm_request_capture: true` are only claimed while the
[egress capture guard](#egress-capture-guard) holds: the capture self-test proves
known provider traffic is observed at the MITM. If a known provider request is seen
to bypass capture, the session downgrades to `degraded`. A `third_party_no_store`
grant treats any such downgrade as fail-closed — the grant fails rather than
recording `full` monitoring over a capture gap.

Monitoring enabled without request capture (the degraded profile):

```json
{
  "monitoring": {
    "enabled": true,
    "transport": "command-trace/session-hooks",
    "llm_request_capture": false,
    "token_usage_source": "session-file-if-available",
    "tool_boundary_source": "session-file-or-command-trace",
    "snapshot_indicators": true,
    "event_fusion": "degraded",
    "notification_socket": false,
    "secret_shielding": "off"
  }
}
```

`event_fusion` is `full` in this profile when the recorder fuses the agent's
native session files, which is a fusion source of its own
([AHR-Event-Fusion.md](AHR-Event-Fusion.md)).

`llm_request_capture: true` is claimed only when a capture wrapper actually
runs around the agent. A launch asks for capture before anyone knows whether a
wrapper can be built: the launcher hands the session a notification socket
whenever monitoring is on, and the wrapper may then find no proxy, no redirect
shim, or no production route for the agent (an agent that is not supported,
[LLM-Traffic-Sources.md § The sources declaration](LLM-Traffic-Sources.md#the-sources-declaration)).
The recorder therefore checks the
evidence when the session ends. Only a capture proxy binds the notification
socket, so a recorder that never connected to it and recorded no `LlmRequest`
event knows that no wrapper ran. It then writes a second capability event with
the degraded profile, with `secret_shielding: "off"` because no proxy was in
the traffic path. The same session-end event reports a runtime shielding
degrade. **The last capability event in an AHR is the authoritative one**;
consumers must not read the first.

The agent itself is told the same through `AH_MONITORING_CAPABILITIES`: `ah
agent start` gives it the uncaptured profile, and replaces it with the captured
one only on the command of a wrapper it has built.

Monitoring disabled:

```json
{
  "monitoring": {
    "enabled": false,
    "transport": "none",
    "llm_request_capture": false,
    "token_usage_source": "none",
    "tool_boundary_source": "session-file-if-available",
    "snapshot_indicators": false,
    "event_fusion": "session-files-only",
    "secret_shielding": "off"
  }
}
```

Outbound Secret Shielding depends on the proxy being in the traffic path, so it
is unavailable when monitoring is disabled; a launch with shielding on and
`--no-monitoring` is refused
([Outbound-Secret-Shielding](Outbound-Secret-Shielding.md#launches-that-are-refused)).

`--no-monitoring` is therefore not only an escape hatch. It is a way to test
and document graceful degradation: agents should still launch, but the UI and
AHR metadata must not claim unavailable request-capture-dependent features.

## Current Implementation Status

The first production integration is in place:

- `llm-api-proxy raw-tls-mitm-launch` accepts routes of the form
  `HOST=UPSTREAM[,backend=CUSTOM_BACKEND]`.
- The MITM classifies each HTTP request and routes known inference endpoints,
  plus the provider bootstrap endpoints required to reach inference, to
  `backend`. Only inference exchanges become `LlmApiCall` records; unrelated
  and unknown endpoints on configured provider hosts continue to the original
  upstream, except where a grant refuses (☐ planned) an unclassified endpoint
  ([Preflight token-budget gate](#preflight-token-budget-gate-and-exactly-once-egress-accounting)).
- The MITM emits expected tool-use, tool-result, and `LlmApiCall`
  notifications over the same notification socket protocol used by the
  explicit proxy path.
- `ah claude`, `ah codex`, `ah gemini`, `ah cursor`, `ah opencode`, `ah grok`,
  `ah qwen`, and similar launchers enable monitoring by default and expose
  `--no-monitoring` for the degraded profile.
- The listener's CA key never leaves the `raw-tls-mitm-launch` process: it
  writes only `ca.pem` for the child's trust environment, to `--trust-dir`
  when given and to `--out-dir` otherwise (RLP-REQ3). On macOS, when the
  local proxy's persistent device CA exists, `ah` reads its key from the
  Keychain without a dialog and passes
  `--device-ca-dir` with `--device-ca-key-fd`, an inherited pre-filled
  pipe that carries the key (decision Q108); the listener then signs with it, so
  agents that verify only against the system trust settings accept it, and
  falls back to a per-session CA with a warning when it does not permit a
  routed host. When `ah` cannot read the key it refuses the launch of such
  an agent (`agy`) and runs any other with a per-session CA, naming `ah
health fix-proxy-trust` either way
  ([Remote-LLM-Proxy-Trust.md § Keychain access after an upgrade](Remote-LLM-Proxy-Trust.md#keychain-access-after-an-upgrade)).
- `--trust-dir DIR` is the folder for what the agent may read: `ca.pem`, the
  CA bundle, and the debug logs a child writes on request (it is the
  child's `AH_RAW_TLS_MITM_OUT_DIR`). Captured requests stay in `--out-dir`.
  `--out-dir` may be `/proc/self/fd/N`, a folder descriptor its launcher
  opened; the wrapper then requires `--trust-dir`, refuses to start while
  its process is dumpable, and marks the descriptor close-on-exec, so the
  agent it starts does not inherit it. Any other path below `/proc/self/fd`
  or `/dev/fd` is refused for either flag. The relay launch
  (`--remote-proxy`) takes neither form: `--trust-dir` is refused there, and
  its `--out-dir` is a folder path.
- CA injection is agent-specific: Node-oriented clients receive
  `NODE_EXTRA_CA_CERTS`, curl/OpenSSL-oriented clients receive
  `SSL_CERT_FILE`/`CURL_CA_BUNDLE`, and Gemini currently avoids curl/OpenSSL
  CA env because it interfered with OAuth refresh in local probing.
- Gemini uses the Node connect-redirection shim when the bundled
  `scripts/ah_node_connect_redirect.cjs` shim can be found; other agents use
  native command-trace connect redirection by default.
- Grok Build is a Rust/native client: it uses native connect redirection,
  curl/OpenSSL-style CA env, HTTP/1.1-only raw MITM mode, and forward-only
  OAuth routing for `auth.x.ai`. Its capture routes cover
  `cli-chat-proxy.grok.com` and `api.x.ai`.
- AntiGravity's `agy` frontend is a static Go client. It uses the raw MITM's
  explicit HTTP proxy interface and process-scoped curl/OpenSSL CA injection.
  Its routes cover the Cloud Code stable, daily, and business inference hosts;
  OAuth, user-info, and Unleash hosts remain forward-only unless a hermetic
  test explicitly attaches a local backend. Cloud Code bootstrap calls routed
  to a custom backend are not reported as inference.
- Explicit proxy clients may send unrelated HTTPS traffic through the same
  listener. CONNECT targets without a configured provider route are relayed as
  opaque tunnels: AH neither terminates their TLS nor reports them as captured
  LLM requests. Sandbox egress policy remains responsible for restricting such
  destinations when the task's trust policy requires it. This is the local
  listener's `CONNECT` policy only; the remote proxy service below refuses
  such targets. A telemetry host that an agent's integration notes refuse for
  the launch must not be relayed (not built yet; for example MiniMax Code's,
  [MiniMax-Code.md](3rd-Party-Agents/MiniMax-Code.md#known-issues-and-quirks)).
- `ah agent record` creates and advertises a notification socket for supported
  `ah agent start --agent <agent> ...` recordings, and for the direct launchers
  of the same agents (`ah claude --no-record ...`, how the REST server's
  executor starts a native agent), when the local proxy and redirect shims are
  available, allowing `ah agent start` to wrap the final third-party process
  with transparent request capture when monitoring is enabled. The headless
  passthrough recorder the executor uses forwards each captured request it
  receives there as an `LlmRequest` event, into the recording and to the
  session's task-manager socket, as the foreground recorder does; the event's
  timestamp is the request's start where the capture measured it.
  **A wrapper the Linux local sandbox runs does not bind the advertised
  socket.** The recorder's socket lives in an Agent Harbor endpoint directory,
  which the sandbox seals read-only so that no sandboxed process can put a
  listener where an unsandboxed client connects
  ([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
  §5.4.1); binding it there failed the whole launch with `EROFS` before the
  agent started (a daemon-launched sandboxed reviewer never ran). Such a wrapper
  binds a socket of its own in the sandbox's private temporary directory and
  delivers its notifications by connecting to the recorder's
  [notification sink](#the-notification-sink), so the recorder receives the
  captured requests and keeps the captured profile. Only a wrapper that finds
  no sink, or cannot reach it, leaves the recorder to record the degraded
  capability, as for any capture that never attaches.
- Launch wrapping is **fail-open only for trusted local sessions**: if the proxy
  binary, redirect shim, routes, or connect origins cannot be resolved, or the
  capture directory or socket directory cannot be written (a read-only static
  sandbox), a trusted
  session still launches and the AHR capability profile records the degraded
  monitoring mode (see [Monitoring Capability Model](#monitoring-capability-model)
  for how the recorder knows). An explicitly configured `AH_LLM_API_PROXY_BIN`
  that does not exist counts as unresolved; it is never replaced by another
  binary. A launch that reaches its backend only through the wrapper
  (AntiGravity with `--llm-api`) is refused instead ([LRC-REQ10](#lrc-req10)).
  For a **`third_party_no_store` grant this is fail-closed**: a
  missing shim/route/origin, an unscannable body, a capture-guard bypass, or any
  `degraded` monitoring/shielding event MUST **fail the launch or block the request**
  with a typed error (`third_party_monitoring_required` / `residency_egress_denied`
  / `budget_exceeded` as applicable) rather than run degraded. Effective shielding
  for such a grant MUST be `full` (`strict`, fail-closed). See
  [AHR-Event-Fusion → Monitoring Modes and Capabilities](AHR-Event-Fusion.md#monitoring-modes-and-capabilities).
- AHR recordings include a monitoring capability event and write
  `LlmRequest` events for captured `LlmApiCall` notifications, including the
  provider usage JSON and normalized token-usage fields.

Useful developer overrides:

- `AH_REQUEST_CAPTURE=0` (or `false`, `no`, `off`) disables transparent
  request capture even when monitoring is otherwise enabled, and
  `AH_REQUEST_CAPTURE=1` (or `required`) names the default. See
  [When capture runs](#when-capture-runs-the-default-and-the-opt-outs).
- `AH_REQUEST_CAPTURE_ROUTES` supplies semicolon-separated
  `HOST=UPSTREAM[,backend=CUSTOM_BACKEND]` routes.
- `AH_REQUEST_CAPTURE_ROUTE` supplies one route.
- `AH_REQUEST_CAPTURE_BACKEND` appends the same custom inference backend to
  the default routes for the selected agent.
- `AH_REQUEST_CAPTURE_ORIGINS` supplies comma-separated `IP:PORT` connect
  origins when DNS auto-discovery is not sufficient.
- `AH_LLM_API_PROXY_BIN` / `LLM_API_PROXY` select the `llm-api-proxy` binary.
- `AH_LLM_API_PROXY_WORKER_THREADS` sets the proxy's runtime worker count (a
  positive integer). `raw-tls-mitm-launch` runs two workers by default: it
  serves one session, and a host runs one per session, so a worker per CPU in
  each was mostly parked threads ([Auto-Daemonization.md § Work that runs once
  per host](Auto-Daemonization.md#work-that-runs-once-per-host), R7). The
  long-lived `proxy` and `serve-remote` keep a worker per CPU. The variable is
  the fallback that restores more workers without a new build.
- `AH_NODE_CONNECT_SHIM_PATH` selects the Node connect-redirection shim for
  agents that need host-level Node interception instead of native preload.

The implementation still keeps live-provider verification outside CI. The
`just test-mitm-*` commands remain the developer-operated smoke tests for
current real client versions, credentials, and provider behavior.

### Remote proxy service (`llm-api-proxy serve-remote`)

`llm-api-proxy serve-remote` runs the MITM as a long-lived service that the
agents of several devices route through ([Remote-LLM-Proxy.md](Remote-LLM-Proxy.md)). It
shares the request path of the local listener above; it differs in how a
connection reaches that path.

```text
llm-api-proxy serve-remote --state-dir DIR --public-name NAME... \
    (--device-tokens FILE | --token-verifier file:FILE|server:URL) \
    [--server-service-token-file FILE] [--server-ca-cert PEM] \
    [--token-cache-ttl SECONDS] [--token-revalidate-interval SECONDS] \
    [--ca-watch-interval SECONDS] [--advertised-url URL] \
    [--listen ADDR] [--route HOST=URL]... [--upstream-ca-cert PEM] [--credentials-config FILE] [--credentials-dir DIR] \
    [--capture-session-idle-ttl SECONDS] [--capture-session-max-age SECONDS] \
    [--capture-sessions-per-device COUNT] \
    [--admin-auth disabled|none|token-file:FILE|token-hashes:FILE | --admin-token-file FILE] \
    [--admin-listen ADDR]
llm-api-proxy serve-remote rotate-ca --state-dir DIR --public-name NAME...
```

- `--listen` defaults to `127.0.0.1:18443`. The listener is **TLS-first**: it
  terminates TLS on a leaf for the `--public-name` values (DNS names or IP
  addresses) before it reads any request, so device-to-proxy traffic and the
  device token are encrypted in transit. It speaks HTTP/1.1.
- <a id="remote-proxy-listener-bounds"></a>**Listener bounds.** A
  connection that has not authenticated yet holds one of 256 slots from its
  accept until its request is authenticated (or it closes); with every slot
  held, a new connection is closed at accept, before its TLS handshake. It
  must complete the handshake within 10 seconds and send its request head
  within 10 seconds of it; the head and body together have 120 seconds. An
  unfinished head is answered `408`. An authenticated request (an open
  `CONNECT` tunnel or credential-shim link: until it closes) holds one of
  its device's 512 slots and one of 4096 over every device; past either it
  is refused `503` with `Retry-After: 1` and the JSON `error`
  `remote_proxy_too_many_open_requests`. A request body is buffered only as
  its bytes arrive, never by its announced `Content-Length` up front. Inside
  an intercepted tunnel the client has 120 seconds to complete the inner TLS
  handshake and to send each HTTP/1.1 request (`408` otherwise), and a
  request whose `Host` names another host than the tunnel's is answered
  `421` on its head, before its body is read.
- `--state-dir` holds the proxy's persistent CA: `ca.pem` (mode `0644`) and
  `ca.json` (`{sha256, not_after, rotated_at, name_constraints}`). They are
  generated on the first start and reused afterwards. The CA private key is
  kept in the OS secret store (RLP-REQ3,
  [Remote-LLM-Proxy-Trust.md § CA trust and key custody](Remote-LLM-Proxy-Trust.md#-ca-trust-and-key-custody)):
  the login Keychain on macOS, with an access list of `llm-api-proxy` and
  `ah`; the Secret Service on Linux; under service `agent-harbor.llm-proxy-ca`
  and the CA fingerprint, and no key file is written. There is no option to
  choose a key file. A Linux host without a Secret Service falls back to
  `ca-key.pem` (`0600`) automatically, with a warning at every start, and
  `ah health --proxy-state-dir` reports it; macOS never falls back. When
  the service manager starts it with the encrypted credential
  `agent-harbor.llm-proxy-ca-key` (`LoadCredentialEncrypted=`, decision
  Q62, [Remote-LLM-Proxy-Trust.md § A headless Linux proxy host](Remote-LLM-Proxy-Trust.md#a-headless-linux-proxy-host)),
  it reads the key from `$CREDENTIALS_DIRECTORY` before the store and the
  file, never writes it, and refuses a credential that others can read. At
  every start and CA reload it logs where the key came from and records it
  in `ca-key-source.json` (no secret) for `ah health`. A
  `ca-key.pem` left by an earlier version
  keeps working, with a warning naming `ah health fix-proxy-trust`, the only
  thing that moves it. The CA is name-constrained to the
  intercepted provider hosts plus the public names. A start refuses a state
  directory that is incomplete, that is writable by group or others or owned
  by another user, whose key is a symlink, owned by another user or
  accessible to group or others, whose key does not belong to `ca.pem`, whose
  `ca.pem` holds anything besides the one certificate (it is served
  verbatim), whose `ca.json` does not describe `ca.pem`, or whose CA does not
  permit every public name. With the server verifier the directory also
  holds `device-token-answers.json`, the last good answers of decision Q117
  ([§ Hub outages](#device-token-hub-outages)), and, while the hub does not
  take the proxy's usage posts, `usage-backlog.json`, the usage records it
  has not delivered yet ([LRC-REQ1](#lrc-req1), "Remote proxy"); no other
  file is needed.
- `serve-remote rotate-ca` replaces the key, certificate and metadata, each
  written to a temporary file at its final mode and renamed into place
  (`ca.json` last). With the OS store the new key is stored (and read back)
  before the certificate is written; afterwards the replaced CA's store item
  and any `ca-key.pem` are removed. `rotated_at` strictly increases. A running `serve-remote`
  on that directory notices the changed `ca.json` on its next connection, or
  within `--ca-watch-interval` seconds (default 5; 0: connections only),
  re-checks the directory, and serves the new CA from then on.
- `GET /.well-known/agent-harbor/proxy-ca.pem` returns the CA certificate and
  `GET /.well-known/agent-harbor/proxy-ca.json` returns the `ca.json` metadata.
  Both are served without a token. The CA key is never served or logged.
- `GET /.well-known/agent-harbor/health` (public) and the admin routes
  `GET /.well-known/agent-harbor/status` and `.../metrics` (gated by
  `--admin-auth`, disabled by default; never by a device token) are the
  proxy's admin surface; `--admin-listen` serves them alone over plain HTTP
  ([Remote-LLM-Proxy.md § Observability: the admin surface](Remote-LLM-Proxy.md#observability-the-admin-surface)).
  `llm-api-proxy proxy` takes the same flags for `/health`, `/status` and
  `/metrics` on its port.
- Every other request must carry a device token in `Proxy-Authorization`, as
  `Bearer <token>` or `Basic base64(<capture-session-id>:<token>)` (the
  user-name part names a capture session, see below). The token is checked
  on the request head, before the body is read and before any route lookup or
  upstream connection: a missing header is answered
  `407`, a malformed, unknown, revoked or expired token `401`, and a token
  the verifier cannot decide on and has never accepted `503` (decision Q117,
  below). `--device-tokens` names a file of
  `<sha256-hex-of-token> <device-id>` lines (`#` comments allowed); only token
  digests are stored (`--token-verifier file:FILE` is the same).
- `--token-verifier server:URL` verifies tokens with the Agent Harbor server at
  URL (`https://`; `http://` only to a loopback host, because every request
  carries the service token and a device token)
  instead ([REST-Service/API.md § Remote LLM Proxy](REST-Service/API.md#remote-llm-proxy)):
  `POST /api/v1/llm-proxy/tokens/introspect`, authenticated with the proxy's
  service token, read from `--server-service-token-file` (a regular file owned
  by the proxy user with no group or other permission bit, not a symlink;
  anything else stops the start; the token is never accepted on the command
  line). A positive answer is cached for `--token-cache-ttl` seconds (default
  30, 0 disables the cache, never past the token's expiry); a negative answer
  is never cached. A token the proxy does not recognize (no answer that
  accepted it is held and no open connection holds it) is asked about at
  most 16 at a time and at most 32 in a burst refilled at 16 per second;
  past either bound the ask is not sent and the request is refused `503`
  `remote_proxy_token_verifier_unavailable`, to be asked about again on its
  next use. A recognized token is never held back by these bounds. When the server is unreachable or answers anything but an
  introspection result, a token the server has accepted before is accepted
  on its last good answer, and a token it never accepted is refused `503`
  (decision Q117, below): there is no fallback to an unauthenticated path.
  A rejected token closes every capture session issued under it that the
  proxy holds in memory, so a tunnel opened earlier carries nothing more (a
  session only on disk, not used since the proxy started, is not closed; it
  is usable again only once the token is accepted again, which binding it
  needs), and every connection open under it is closed, its tunnels
  included. The tokens of open connections are
  verified again every `--token-revalidate-interval` seconds (default 30; 0
  disables), so a revoked token stops even without a new connection. This
  revalidation asks the server past the positive cache, and its answer
  replaces the cached one.
  Revalidation the server does not answer changes nothing: the token's
  capture sessions stay open and keep serving (decision Q117). With the
  server verifier the proxy also pushes its CA fingerprint report
  (`PUT /api/v1/llm-proxy/registration`: `--advertised-url`, default
  `https://<first --public-name>:<port>`, and the `ca.json` fields; never the
  key) at start and after every rotation it serves, retrying until the server
  accepts it. Devices read that report over their own session
  (`ah servers proxy status`). `--server-ca-cert` adds a root certificate
  trusted for the server only.
- <a id="device-token-hub-outages"></a>**Hub outages (decision Q117).** _Operator decision, 2026-11-10 (fleet
  issue
  [2026-11-08 a stalled device-token verifier closes the capture sessions of valid tokens](../issues/2026-11-08-a-stalled-device-token-verifier-closes-the-capture-sessions-of-valid-tokens.org)):_
  a server that does not answer says nothing about a token, so it never
  ends one. Only the server's answer does.
  - **The last good answer.** The server verifier keeps, for each token
    digest, the server's latest answer that accepted the token: the device
    id and the `expires_at` it carried. The positive cache is unchanged: past
    `--token-cache-ttl` the token is asked about again at admission, and
    revalidation always asks. Only an ask that gets no introspection result (the server
    unreachable, the request timed out, a non-success status, a malformed
    answer) falls back to the last good answer, and it does so for as long
    as the server does not answer: there is no grace limit and no
    suspension. A token answered from it is accepted like a fresh one, so
    a hub outage never closes a capture session and never refuses a request
    of a token the server has accepted before.
  - **What ends a token.** An introspection result that says the token is
    not active (revoked, expired or unknown), at admission or at
    revalidation, ends it at once: the request is refused `401`, every
    capture session issued under the token and every connection open under
    it are closed, and its last good answer and cached acceptance are
    dropped. A result whose `active` is `false` is such an answer
    whatever else it holds (a `reason` the proxy does not know counts as
    `unknown`), never a malformed one. Of two asks about one token in
    flight together, the answer to the later one decides: an `active`
    answer that arrives after a later ask was answered revoked neither
    restores the last good answer nor admits the request it answers. The
    `expires_at` of the last good answer is the
    server's own answer too: once it has passed, an ask the server does not
    answer treats the token as expired (`401`, its sessions closed), as the
    server would (the decision leaves this implicit; it is followed here because the
    expiry is the server's statement, not an assumption).
  - **A token never accepted.** A token without a last good answer, asked
    about while the server does not answer, is refused `503` with a JSON
    body whose `error` is `remote_proxy_token_verifier_unavailable` and
    whose `message` names the cause; it is asked about again on its next
    use.
  - **Bounds.** The last good answers are bounded by the positive cache's
    limit (4096 tokens). When the limit is reached the oldest answer goes
    first, but never the answer of a token an open connection holds (the
    decision leaves this implicit too; evicting one would turn an outage
    into a refusal of a working tunnel). With more open tokens than the
    limit, every held answer is kept and nothing new is added until one is
    released.
  - **Kept across restarts** (operator decision, 2026-11-10, answering the
    restart question of the first Q117 record). The last good answers are
    written to `device-token-answers.json` in `--state-dir` and loaded at
    start, so a proxy restarted while the server is unreachable still
    serves the tokens it had accepted before the restart, both new
    connections and the capture sessions they held before it. Only the
    server verifier keeps the file; a file verifier (`--device-tokens`,
    `--token-verifier file:`) neither reads nor writes it.
  - **The file's contents.** One JSON document,
    `{"format": "ah-device-token-answers/v1", "answers": [...]}`, each
    answer `{"token_sha256", "device_id", "expires_at", "accepted_at"}`: the
    lowercase hex SHA-256 of the token, the device id the server named, the
    expiry it gave (`null` for none) and when the server last gave an answer
    with these values (RFC 3339). It names no token and holds nothing a
    client can present: the proxy hashes whatever a client sends, so a
    digest read from the file is not a token. The digest is the one the
    positive cache, the capture sessions (`token_sha256`) and the server
    already use, an unkeyed SHA-256. That is sufficient because a device
    token carries 256 bits from the operating system's secure random
    generator (decision Q1; the server mints it with `OsRng`): neither a
    dictionary nor a brute-force search of the digest is feasible, so a key
    or salt would add nothing, and the server stores the same digest.
  - **Its permissions.** The file has mode `0600` and is owned by the
    proxy's user, in the owner-only state directory. Every write creates a
    new temporary file beside it with `O_CREAT | O_EXCL` and mode `0600` (so
    it never exists at a wider mode and never follows a planted symlink),
    writes the document, `fsync`s it, renames it over the file and syncs
    the directory, as `ca.json` is written. The proxy reads the file
    through `O_NOFOLLOW` and checks the open descriptor: a symlink, a file
    that is not regular, a file owned by another user, or one with any
    group or other permission bit is not loaded. That is logged at `warn`,
    naming the path and the mode, and the file is treated as empty. The
    next write repairs it: the rename replaces the symlink or the file
    itself with a fresh `0600` file and never writes through it.
  - **When it is written.** An answer that is added, or whose device id or
    expiry changed, is written at most 5 seconds after the change, with
    every change of those 5 seconds in one write. A refreshed answer whose
    values are unchanged does not trigger a write, so the file is not
    rewritten on every request or every cache lapse. A removal (the server
    answered revoked, expired or unknown, or the expiry passed) is written
    at once, before the refusal is answered, so a rejected token is never
    in the file a later start loads. A write that fails is logged at `warn`
    and tried again with the next change, except that a removal that cannot
    be written deletes the file instead (an unlink needs no free space): a
    later start then loads no last good answers rather than one the proxy
    knows to be revoked, and the next write that succeeds recreates the
    file from memory. A crash can lose at most the
    additions of the last 5 seconds; each lost token is asked about again
    at its next use, and is refused `503` only if the server is also
    unreachable then.
  - **At start.** Entries whose `expires_at` has passed are dropped at
    load, and so are malformed ones (a digest that is not 64 lowercase hex
    characters, an empty device id), each logged at `warn` without naming
    the token or its digest. The newest 4096 by `accepted_at` are kept. A
    file that does not exist, cannot be read or parsed, is larger than
    16 MiB (far more than 4096 answers need; it is not read past that), or
    has another `format` is treated as empty and logged (except when it does not
    exist); it never stops the start. A loaded answer is a last good answer
    like any other, not a fresh one: the token is asked about at its first
    use, and the loaded answer is used only when that ask gets no answer.
  - **Recorded.** The first answer from a last good answer in an outage is
    logged once at `warn` ("the Agent Harbor server does not answer device
    token introspection; accepting tokens on their last good answer"), and
    the first answered introspection after it at `info`; neither names a
    token or its digest. The status document's `verifier` and the
    `token_verifier_*` metrics count them
    ([Remote-LLM-Proxy.md § Observability](Remote-LLM-Proxy.md#observability-the-admin-surface)).
  - **The cost.** During a server outage a revoked token keeps working
    until the server answers again, and a token revoked while the server
    could not be reached is refused only from then on. That holds across a
    proxy restart too: a token revoked on the server while the proxy could
    not reach it is served from the file after a restart until the server
    answers. With the server
    answering, a revocation is seen by a new connection within
    `--token-cache-ttl` and by an open one within
    `--token-revalidate-interval`.
  - _Rationale:_ revoking a device credential is extremely rare, while hub
    downtime is common, especially during development. Before Q117 one
    unanswered revalidation closed every capture session of the token, and
    the closed sessions stayed closed after the hub recovered (Q1 as first
    written: "outage fails closed"); on 2026-11-06 and 2026-11-07 hub stalls under load
    closed dozens of sessions across the fleet, whose agents then needed a
    relaunch. Revocation is issued through the same server, so closing a
    valid device's sessions while that server is down protected nothing.
- `POST /.well-known/agent-harbor/capture-sessions` (token-authenticated,
  never forwarded) opens a **capture session**. Its JSON body is
  `{"ah_session_id": "...", "agent": "claude", "account": "work"}`, with
  `account` optional, and the optional `associated_account` and
  `llm_policy` of
  [Remote-LLM-Proxy-Account-Selection.md § The capture-session request](Remote-LLM-Proxy-Account-Selection.md#the-capture-session-request)
  (at most 64 KiB). The proxy selects the account and checks at once that it
  resolves to a credential it can inject (below), so a launch fails before
  its agent starts, and answers `201` with
  `{"capture_session_id", "ah_session_id", "agent", "account",
"selection_reason", "created_at"}`, `account` naming the bound account.
  The id is a UUIDv7. The session is bound to the device and to the token it
  was opened with.
- `POST /.well-known/agent-harbor/credential-shim` (token-authenticated,
  bound to the capture session it names, never forwarded), with
  `Upgrade: agent-harbor-credential-shim/1` and the body
  `{"agent", "version", "root", "key"}`, is a device relay's credential shim
  link: answered `101` and attached to the session's switch coordinator
  until it closes, or refused (`400`, `403`, `405`, `409`) with nothing
  attached
  ([3rd-Party-Agents/Credential-Switching-Shim.md § Remote-mode link](3rd-Party-Agents/Credential-Switching-Shim.md#remote-mode-link)).
- Every `CONNECT` tunnel and base-URL request must name a capture session in
  the `Basic` user-name part. No session is answered `403`
  `remote_proxy_capture_session_required`. An unknown session, or one bound to
  another device or token, is answered `403`
  `remote_proxy_capture_session_rejected` (one code for both, so a device
  cannot probe for other devices' ids). Both happen before any upstream
  connection.
- **Capture-session bounds.**
  - A session expires after `--capture-session-idle-ttl` seconds without use
    (default one day). Use means naming the session on a `CONNECT` or
    base-URL request, or carrying a request inside a tunnel: every HTTP/1.1
    request, HTTP/2 stream and WebSocket upgrade.
  - A session has **no maximum age** by default (operator decision
    2026-11-14): a busy session never expires for being old. The idle TTL,
    the per-device cap below, and a relay that opens a new session itself
    when its session closes ([LRC-REQ5](#lrc-req5)) together bound the
    table, so an age limit protects nothing and only ends sessions that are
    working. `--capture-session-max-age` sets one when an operator wants it
    ([Identity-Lifetimes.md](Identity-Lifetimes.md) §2 rule 1). The evidence:
    on 2026-11-14 a seven-day age limit closed the session of an agent on
    arch, launched with a relay that predates LRC-REQ5, exactly seven days
    after launch, and the agent failed every request with `ERR_PROXY_TUNNEL`
    until it was relaunched.
  - A device holds at most `--capture-sessions-per-device` sessions (default
    64). Issuing one more first drops every expired session. It then evicts
    the device's least recently used sessions until the new one fits; ties
    go to the older session. Another device's sessions are never evicted.
  - When a session is expired or evicted, `session.json` is renamed
    `session.closed.json` (the log is kept).
  - A request under a closed session from its own device and token gets
    `403` `remote_proxy_capture_session_expired` (`502` with that code when
    it arrives inside an already open tunnel). Nothing is sent upstream. The
    device opens a new session: a running relay does so itself and retries
    the refused tunnel ([LRC-REQ5](#lrc-req5)). Any other device still gets
    `remote_proxy_capture_session_rejected`.
  - After a restart, a reloaded session's last use is the later of its
    creation and the last write to its `requests.jsonl`.
- **Credential injection.** The session's account selection is resolved
  against the proxy host's own `ah-credentials` registry (see
  [Credentials-Management.md](Credentials-Management.md) § Remote proxy
  accounts) before the `CONNECT` is answered `200` or a base-URL request is
  dialed, and the credential must belong to the requested host (an Anthropic
  key is never presented to an OpenAI host). A failure is answered with a
  JSON body `{"error": "<code>", "message": "..."}` and nothing is dialed. A
  refusal the proxy decides from the proxy host's own registry and
  configuration is final and answered `403` (decision Q111 of
  [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md#decisions);
  before 2026-11-02 these were `502`, which agents retried as a bad hop):
  `remote_proxy_no_account`, `remote_proxy_account_not_found`,
  `remote_proxy_account_inactive`, `remote_proxy_account_locked` (encrypted),
  `remote_proxy_rotating_credential_unsupported`,
  `remote_proxy_held_credential_missing`,
  `remote_proxy_unsupported_credential`, `remote_proxy_provider_not_routed`,
  `remote_proxy_host_not_served_by_account` and
  `remote_proxy_no_injection_rule`, as is a session whose repository LLM
  policy admits no proxy-host account (`disjoint-repository-llm-policy`).
  An unnamed session whose bound account was removed or is not active is
  first moved to another account, and is refused `remote_proxy_no_account`
  (naming the account it lost) only when none is left (decision Q118,
  [Remote-LLM-Proxy-Account-Selection.md § A session whose account leaves the pool](Remote-LLM-Proxy-Account-Selection.md#a-session-whose-account-leaves-the-pool)).
  `remote_proxy_credential_store_unavailable` (the proxy host's store cannot
  be read now) stays `502`, and a provider's verdict on a held or served
  login (`..._needs_login`, `..._reuse_detected`, the Cursor refusals) is
  relayed as `502`, with the transient refresh and exchange failures `503`
  and `Retry-After` ([Remote-LLM-Proxy-Held-Logins.md § Failure behaviour of held logins](Remote-LLM-Proxy-Held-Logins.md#failure-behaviour-of-held-logins)).
  The `no_injection_rule` code is for an intercepted host
  that no storable account's credential belongs to; since OpenCode accounts
  are storable (`specs/Remote-LLM-Proxy-Coverage.md` G5) `opencode.ai` has the
  rule of OpenCode's own key, which goes to `opencode.ai` only, never to
  `api.openai.com`, and a session of another agent's account is refused there
  with `remote_proxy_host_not_served_by_account`. The hosts without a rule are
  the token endpoints the proxy answers itself (`auth.openai.com`,
  `auth.x.ai`, `authapi.ampcode.com`, `oauth2.googleapis.com`,
  `platform.claude.com`).
  The proxy never forwards the agent's own credential to such a host. On every forwarded request
  (HTTP/1.1, HTTP/2 and WebSocket upgrades alike) the proxy drops every
  credential the agent sent (`authorization`, `x-api-key`,
  `chatgpt-account-id`, `openai-organization`, `x-goog-api-key` and `key=`
  query parameters) and adds the account's headers, computed by the same
  mapping a local launch uses. A Claude subscription token also gets the
  `oauth-2025-04-20` entry in `anthropic-beta`. Credential values are never
  logged; `RUST_LOG=trace` cannot enable the one third-party trace line that
  would print a forwarded WebSocket upgrade.
- **Path allowlist** (decision Q42). The credential is presented only for
  the requests on its host's allowlist: the method and path that the agents
  the proxy serves send there for inference and for the normal operation
  of a session. Any other request to an injected host is answered `403`
  `{"error": "remote_proxy_path_refused", "message", "host", "method",
"path"}` (the refused request, without its query; Q100) before any
  credential is looked up, and nothing is forwarded, whatever the account
  (held login, API key, setup token). This keeps a device from turning the proxy's
  credential into one it keeps: Anthropic's
  `/api/oauth/claude_cli/create_api_key` answers with a new API key for the
  bearer that serves `/v1/messages`. The path matched is the upstream URL's
  path, the one the provider receives, after dot segments are resolved. It
  is matched exactly, or one `*` segment at a time (a `*` part is
  `[A-Za-z0-9._~-]+`), or with a final `**`. A path holding `%`, `\`, `;` or
  an empty segment matches nothing. Queries are not part of the match, except
  on Amp's `/api/internal`. `HEAD` counts as `GET`, and a WebSocket upgrade
  is a `GET`. A request carrying a method-override header
  (`X-HTTP-Method-Override`, `X-HTTP-Method`, `X-Method-Override`) is
  refused too: Google's front ends and many web frameworks honour one, which
  would run an allowed `GET` as a `PATCH` or `DELETE`, and no agent sends it. agy's identity host keeps its own, stricter rule
  (`remote_proxy_identity_path_refused`). The allowlists
  (`llm_api_proxy::remote::path_policy`), and the evidence they rest on
  (the real binaries' code and the requests the real-binary checks
  recorded):
  - `api.anthropic.com` (Claude Code 2.1.300 and 2.1.312; OpenCode
    1.19.0's Anthropic provider):
    - Inference: `POST /v1/messages`, `/v1/messages/count_tokens` and
      `/v1/messages/cache_touch`; `GET /v1/models` and `/v1/models/*`.
    - Session: `GET /v1/me`, `GET /v1/mcp_servers`, `GET /api/oauth/profile`,
      `GET /api/oauth/usage` and `GET /api/oauth/account/settings`;
      `POST /api/oauth/account/grove_notice_viewed`;
      `GET /api/claude_cli_profile` and `GET /api/claude_cli/bootstrap`;
      `GET /api/claude_code/settings`, `/policy_limits` and
      `/organizations/metrics_enabled`; `POST /api/claude_code/metrics`;
      `GET /api/claude_code_penguin_mode` and `GET /api/claude_code_grove`;
      `GET /api/organization/claude_code_first_token_date`;
      `GET /api/organizations/*/model_selector/*` and
      `/api/model_selector/*`.
    - Telemetry and flags: `POST /api/event_logging/batch` and
      `/api/event_logging/v2/batch`; `GET|POST /api/eval/*` and
      `/api/eval-authed/*` (GrowthBook).
    - No credential needed: `GET /api/hello` and `GET /api/web/domain_info`.
    - claude.ai connectors of a subscription (Claude Code 2.1.312, Q104):
      the built-in `claude-artifacts` MCP server,
      `GET|POST|DELETE /api/artifacts/mcp` (one MCP Streamable HTTP
      endpoint); its frame contract, `GET /api/frame/contract/latest`; the
      MCP registry listing, `GET /mcp-registry/v0/servers` (which Claude
      Code sends without a credential); and
      `GET /api/oauth/organizations/*/referral/eligibility`. Nothing else
      under those prefixes.
    - Observed: `POST /v1/messages`, `GET /api/oauth/profile`,
      `GET /v1/mcp_servers`, `GET /api/claude_code/settings`,
      `GET /api/claude_code/policy_limits`; with 2.1.312 also
      `POST /api/artifacts/mcp`, `GET /api/frame/contract/latest`,
      `GET /mcp-registry/v0/servers` and the referral eligibility read.
    - Refused, among others: `/api/oauth/claude_cli/create_api_key` (mints
      an API key), `/api/oauth/claude_cli/roles`, `/api/auth/trusted_devices`
      (issues a device token), the billing, overage, prepaid-credit and
      rate-limit-reset endpoints, the account settings `PATCH`, the cloud
      session, Remote Control, Files, skills and memory APIs, and the admin
      API of the bundled SDK (`/v1/organizations/...`).
  - `api.openai.com` (Codex 0.162.1 and OpenCode with an API key):
    - Allowed: `GET|POST /v1/responses`; `POST /v1/responses/compact` and
      `/v1/chat/completions`; `GET /v1/models` and `/v1/models/*`;
      `GET /v1/realtime`; `POST /v1/realtime/calls`; `GET /v1/live`;
      `POST /v1/images/generations` and `/v1/images/edits`;
      `POST /v1/alpha/search`.
    - Refused: `/v1/organization/...` (admin and project API keys, service
      accounts, users, billing), `/v1/realtime/client_secrets` and the other
      client-secret endpoints, files, uploads, batches, fine-tuning and
      `/dashboard/...`.
  - `chatgpt.com` (Codex 0.162.1 and OpenCode on a ChatGPT login):
    - Inference: `GET|POST /backend-api/codex/responses` (also as a
      WebSocket); `GET /backend-api/codex/models`.
    - Codex tools: `POST /backend-api/codex/alpha/search`, `/images/...` and
      `/realtime/calls`; `GET /backend-api/codex/realtime` and `/live`.
    - Analytics: `POST /backend-api/codex/analytics-events/events`.
    - Session reads: `/backend-api/wham/accounts/check`, `/settings/user`,
      `/usage` (and `plan_limit_history`, the `thread_usage` and
      `thread-estimates` queries), `/profiles/me`, `/workspace-messages`,
      `/config/bundle` and `/agent-identities/jwks`.
    - Plugins and connectors: the listings (`/backend-api/plugins/featured`,
      `/plugins/export/curated`, `/ps/plugins/list`, `/installed` and
      `/suggested/*`), `POST /backend-api/ps/mcp` and `/ps/apps/batch`, and
      the connector directory.
    - Observed: the responses, models, accounts check, user settings and
      plugin requests, and `ps/mcp`.
    - Refused: cloud tasks and environments (`codex cloud`), plugin install,
      uninstall and sharing, rate-limit reset credits, billing nudges,
      security setup, and every ChatGPT web endpoint (`/api/auth/session`,
      accounts, settings, payments).
    - Codex's exchange of a ChatGPT login for an API key is a token-exchange
      grant on `auth.openai.com`, an auth host where the proxy answers only
      placeholder refreshes.
  - `api.x.ai` (grok 1.0.52 with an API key; OpenCode's xAI provider):
    - Allowed: `POST /v1/responses` and `/v1/chat/completions`;
      `GET /v1/models`, `/v1/models/*` and `/v1/language-models`;
      `GET /v1/api-key` (the key's read-only description); grok's image and
      video tools; `POST /v1/tokenize-text`, xAI's tokenizer, which grok
      1.0.52 and 1.0.70 call on a `grok login` for their context snapshot
      when telemetry is on (Q100; not inference).
    - xAI's key management is on `management-api.x.ai`, which the proxy does
      not intercept.
  - `cli-chat-proxy.grok.com` (`grok login`):
    - Allowed: `GET /`; `POST /v1/responses` and `/v1/chat/completions`;
      `GET /v1/models`, `/v1/settings`, `/v1/bundle/archive`,
      `/v1/feedback/config` and `/v1/user`; grok's session register and
      search, consent, trace and tokenizer calls; and, with grok's
      telemetry on, the session service's reports
      `POST /v1/sessions/*/signals` and `/v1/sessions/*/turn-deltas` (Q100).
    - Observed (grok 1.0.52 and 1.0.70): the responses, chat completions,
      models, settings, bundle archive, feedback config, user, `/`, traces
      and session-report requests.
  - `generativelanguage.googleapis.com` (Gemini CLI with an API key):
    - Allowed: `POST /v1beta/models/*:generateContent`,
      `:streamGenerateContent`, `:countTokens`, `:embedContent` and
      `:batchEmbedContents`; the model list and model reads. The same under
      `/v1/`.
  - Cloud Code (`cloudcode-pa`, `daily-cloudcode-pa`, `businessaicode`; agy's
    Google login):
    - Allowed: the `GET|POST /v1internal:<method>` methods the supported agy
      release (1.4.5) is observed to call, listed with that version in
      `llm_api_proxy::remote::path_policy`, and `GET /v1internal/**` (its
      long-running operations and catalogs).
    - Every other method is refused, among them the ones that mint, list or
      revoke device credentials or write settings (`:getBundleWriteMint`,
      `:listAuthorizedDevices`, `:revokeAuthorizedDevice`, `:registerWebPush`,
      `:setUserSettings`, `:setCodeAssistGlobalUserSetting`). A method a new
      agy release starts calling is added from an observation of that
      release and its real-binary test, never admitted by its namespace.
    - Antigravity Remote Control's remote-instance methods
      (`:listInstances`, `:connectInstance`, `:proxyCommand`) are allowed
      (RLP-REQ9, `specs/Remote-LLM-Proxy.md`): they drive the user's own
      instances and mint no credential.
  - `aicode.googleapis.com` (agy's cloud Remote Agents, `agy --remote-agent`;
    RLP-REQ9). gRPC over HTTP/2, so every call is a `POST` of
    `/<package>.<Service>/<Method>`; the services are those whose descriptors
    agy 1.5.18 embeds, all in `google.gca.aicode.v1main`:
    - Allowed: `JetskiRemoteAgentProxyService/*` (163 methods: projects,
      agents, remote sessions and their messages, terminals, workspaces,
      files, triggers, plugins, permission grants); the `ManagementService`
      reads `FetchConfig`, `FetchLicenses`, `GetUserInfo` and
      `GetUserSettings`; `PredictionService/GenerateContent`,
      `/StreamGenerateContent` and `/FetchQuotaStatus`; agy's bidirectional
      voice and live-input methods (operator 2026-12-15: "I don't see a good
      reason to break agy's voice features"),
      `JetskiRemoteAgentProxyService/StreamVoice`,
      `/StreamAudioTranscription` and `PredictionService/BidiGenerateContent`,
      served full duplex (MITM step 4).
    - Refused: the Remote Agents methods that mint, store or delete
      credentials (`GeneratePluginAccessToken`, `SaveUserCredential`,
      `DeleteUserCredential`, `RenewTriggerCredentials`,
      `StartLocalPluginSignIn`, `CompleteLocalPluginSignIn`), the
      account-wide settings writes (`SetUserAccountSettings`,
      `ManagementService/UpdateUserSettings`), `DeleteAllUserData`,
      `PredictionService/ClaimBankedQuotaReset` (spends a banked quota
      reset), and every other service and path.
  - `opencode.ai` (OpenCode's Zen and Go gateways; two generations of
    paths, because the gateway serves both and the proxy must pass whichever
    the installed OpenCode sends):
    - Allowed, OpenCode 1.19.4's inference paths, one base per protocol:
      `POST /inference/openai/v1/responses` and `/chat/completions`,
      `GET /inference/openai/v1/models`; `POST /inference/anthropic/v1/messages`;
      `POST /inference/google/v1beta/models/*:generateContent` and
      `:streamGenerateContent`. The same under `/inference/go/...` (Go).
      These are the `api` bases of the `opencode` and `opencode-go`
      providers in the model catalogue bundled with OpenCode 1.19.4
      (`@ai-sdk/openai-compatible` and `@ai-sdk/openai` on
      `/inference/openai/v1`, `@ai-sdk/anthropic` on `/inference/anthropic/v1`,
      `@ai-sdk/google` on `/inference/google/v1beta`).
    - Allowed, OpenCode 1.19.0's paths: `POST /zen/v1/responses`,
      `/chat/completions`, `/messages`, and `/models/*:generateContent` and
      `:streamGenerateContent`; `GET /zen/v1/models`. The same under
      `/zen/go/v1/`.
    - Observed: `POST /inference/openai/v1/responses` (1.19.4);
      `POST /zen/v1/responses` (1.19.0).
    - Refused: the console's device login and token endpoints
      (`/console/auth/device/...`) and its account API (`/console/api/...`).
  - `api.githubcopilot.com` (OpenCode's Copilot login; Copilot CLI 1.0.40,
    decision Q55):
    - Allowed: `GET /models`; `POST /models/session`, `/chat/completions`,
      `/responses`, `/v1/messages` and `/embeddings`.
    - Not allowed: the GitHub MCP server (`/mcp`, `/mcp/readonly`) and the
      remote agent sessions (`/agents/...`).
  - `openrouter.ai` (Goose 1.50.1's OpenRouter provider, decision Q53):
    - Allowed: `POST /api/v1/chat/completions`; `GET /api/v1/models` and
      `/api/v1/models/**`.
    - Not allowed: the key-management API (`/api/v1/keys`), credits and
      account endpoints.
  - `dashscope.aliyuncs.com`, `dashscope-intl.aliyuncs.com`,
    `dashscope-us.aliyuncs.com` (Qwen Code 0.23.4, decision Q54):
    - Allowed: `POST /compatible-mode/v1/chat/completions`, `/responses` and
      `/embeddings`; `GET /compatible-mode/v1/models`.
    - Not allowed: DashScope's native API (`/api/v1/...`).
  - `coding.dashscope.aliyuncs.com`, `coding-intl.dashscope.aliyuncs.com`
    (the Qwen Coding Plan, decision Q54): the same under `/v1`.
  - `ampcode.com` (Amp 0.0.1792022479):
    - Allowed: `POST /api/internal`, `/api/telemetry`, `/api/thread-actors`,
      `/api/thread-actors/*` and `/api/user-actor-credentials`;
      `GET /api/threads/find` and the thread diff captures; attachments;
      the thread gateway (`GET /actors/metadata`, `/actors`, and the
      WebSocket `GET /actors/gateway/**`).
    - `/api/internal` names its method in the query and the body. Both must
      be one of the 40 session methods, and so must every other bare name
      in the query; a body that is not a JSON object, or names `"method"`
      twice (parsers disagree on which duplicate wins), is refused. The
      40 are: identity and notices, model
      catalog, modes, plugins and skills, threads (list, read, metadata,
      labels, archive, messages), web search, page extraction, MCP apps,
      balance display and reports.
    - Refused: `createAccessToken`, `createGitAccessToken`,
      `getGitHubGitAccessToken`, `mintPortalLoginURL`, the provider-key,
      environment-secret, project, app and automation methods, and
      `/api/auth/...` (CLI login redemption mints a token; OAuth logout
      would revoke the held login).
    - Observed: `POST /api/internal`, `/api/thread-actors`,
      `/api/telemetry`; `GET /actors/metadata`.
  - `api2.cursor.sh` (`cursor-agent` 2026.10.14; Connect RPC paths):
    - Allowed: the agent run, its models, server configuration, analytics,
      and the dashboard reads it makes at start.
    - Refused: `/auth/...`. `/auth/exchange_user_api_key` would give the
      device an access token for the proxy's API key, and `/auth/poll` hands
      over a login. Also refused: every key, token and secret method, plugin
      installs, background composers and automations.
    - For a session served a Cursor account, the device's
      `/auth/exchange_user_api_key` of the remote-mode placeholder is
      answered by the proxy itself with a placeholder token and never
      forwarded; the proxy exchanges the account's key on its own host
      (decision Q45,
      [Remote-LLM-Proxy-Cursor.md](Remote-LLM-Proxy-Cursor.md#api-key-accounts-decision-q45)).
- `--credentials-config FILE` names an Agent Harbor configuration file whose
  `[credentials]` table (`storage-path`, `default-accounts`,
  `[credentials.selection]`, `[credentials.switching]`) locates the registry,
  names each agent's preferred default account, the per-account cap and the
  wait-out threshold; `--credentials-dir DIR` overrides the registry
  directory. Both are re-read for every selection, so a changed setting or a
  re-added account applies without a restart. Without them the host's
  standard credentials directory and the defaults are used.
- **Capture logs.** Each session has a directory
  `STATE_DIR/capture-sessions/<id>/` (`0700`) holding `session.json` (the
  device id, the token's SHA-256, the AHR session id, the agent, the
  bound account, its source, the session's portable LLM policy and the
  creation time), `events.jsonl` (account selection, switches and limit
  waits) and `requests.jsonl`, one line per served
  request: time, method, host, path without its query, status, request and
  response byte counts, latency and the account presented. No body and no
  header value is written; both files are `0600`. A restarted proxy reloads
  `session.json`, so a session outlives the proxy process, within the bounds
  above.
- `CONNECT host:port` to an intercepted provider host is answered `200`, and
  the TLS inside the tunnel is intercepted with a leaf signed by the CA. The
  tunnel serves `host` only: an inner TLS SNI naming another host closes it,
  and an inner request (HTTP/1.1 `Host`, HTTP/2 `:authority`) naming another
  host is answered `421 Misdirected Request` and not forwarded. Any other
  target is answered `403` and is never dialed.
- Base-URL clients send `/p/<provider-host>/<path>`; the request is forwarded
  to `<provider-host>` as `/<path>`, with the query kept. A host outside the
  route table is answered `403`, a path without the prefix `404`, and a path that would
  resolve to another origin (`//...`, a backslash) is refused. Requests whose
  upstream URL leaves the route's origin are not forwarded on either path.
- The route table is exactly the intercepted host set, the same set the CA's
  name constraints come from: the provider hosts plus the token endpoint
  hosts of the logins the proxy refreshes (`auth.openai.com`, `auth.x.ai`,
  `oauth2.googleapis.com`), on which nothing is forwarded (below), and agy's
  identity host `www.googleapis.com`, on which only the user-info lookup of
  an agy Google login is forwarded. `--route HOST=URL` changes the upstream of a host
  already in that set (for simulated providers in tests) and is refused for
  any other host; for an auth host it redirects the proxy's own refreshes of
  held logins and its fetches of the issuer's discovery document.
  `--upstream-ca-cert` adds a CA trusted only by the upstream client (and by
  those refreshes and fetches).

On start the service prints
`[llm-api-proxy] serve-remote listening on ADDR ca_sha256=HEX`; `rotate-ca`
prints the new fingerprint and `rotated_at`.

✓ **Held rotating logins.** The service serves Codex ChatGPT and Grok OIDC
logins that the proxy host holds, refreshing them itself and injecting the
current access token per request (`ah_credentials::held`,
`crates/llm-api-proxy/tests/remote_held_logins.rs`). ✓ At start it marks the
credential store it serves as a proxy store (`llm-proxy-store.json`, naming
the store's vault device), and its registration carries `vault_device`,
`vault_fingerprint` and `held_accounts`, pushed again when a held login is
added or removed or its state changes (`ah_credentials::proxy_store`,
`llm_api_proxy::remote::custody`;
`serve_remote_marks_its_store_and_registers_held_accounts`). ✓ It intercepts the
agents' token endpoint hosts (`auth.openai.com`, `auth.x.ai`, which are in the
route table and the CA's name constraints) and answers every request there
itself (`llm_api_proxy::remote::auth_host`): a refresh grant carrying the
device's placeholder refresh token is answered once the held account has a
current token pair and is never forwarded (a held login that needs a login
answers its `502` code), a refresh grant carrying any other refresh token is
refused (`403` `remote_proxy_device_refresh_token_refused`), the issuer's
discovery document and JWKS are fetched by the proxy without any header of
the agent's (a `token_endpoint` naming another host is moved to the issuer
host), and everything else on those hosts is refused (`403`
`remote_proxy_auth_host_refused`). These answers are logged in the capture
session's `requests.jsonl` like forwarded exchanges. For a held account the
capture-session `201` answer carries a `placeholder` descriptor, and a CA
generated before the auth hosts joined the set makes the proxy refuse that
capture session (`502` `remote_proxy_ca_rotation_required`) until `rotate-ca`
while it keeps serving everything else
([Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md);
`device_agent_refresh_is_answered_by_the_proxy_and_never_forwarded`,
`held_logins_need_a_ca_that_permits_the_auth_hosts`).

✓ **agy's Google login.** The service also serves an agy Google-account
login without custody (Google refresh tokens do not rotate): it refreshes the
access token at `oauth2.googleapis.com` itself, keeps it in memory, injects
it on agy's Cloud Code hosts and for the user-info lookup on
`www.googleapis.com` (every other path there is refused, `403`
`remote_proxy_identity_path_refused`), and answers agy's own placeholder
refresh on `oauth2.googleapis.com` like the other auth hosts. The CA check of
the hosts added after the first CAs is per host: a CA that lacks the Google
hosts refuses an agy Google session with
`remote_proxy_ca_rotation_required` and keeps serving held Codex and grok
logins ([Remote-LLM-Proxy-Google-Logins.md § Google OAuth logins (agy)](Remote-LLM-Proxy-Google-Logins.md);
`crates/llm-api-proxy/tests/remote_google_login.rs`).

### Remote-mode launch (device relay)

> ☐ **To be replaced.** [Unified-Capture-Path.md](Unified-Capture-Path.md)
> (UCP-REQ1, UCP-REQ2) replaces the device relay with the local capture
> listener, which takes the remote proxy as its upstream: no `HTTPS_PROXY`,
> and full request capture on the device. This section describes what runs
> today.

When a launch is in remote mode ([Remote-LLM-Proxy-Launch.md](Remote-LLM-Proxy-Launch.md)
§ Client side: `[llm-proxy] url` is set, or `--llm-api-proxy-url` is given
while `[llm-proxy]` configures `url`, `server` or `ca-sha256`), `ah` does not
start a local MITM. It prepares the remote proxy and starts the agent behind a
**device relay** instead. Remote mode does not depend on `--no-monitoring`:
monitoring decides what is recorded, remote mode decides where the agent's
provider traffic goes.

1. Before the agent is built, `ah` obtains the CA certificate verified
   against the server's fingerprint report (and the optional `ca-sha256`
   pin), the device token and a capture session for the launch
   (`RemoteProxyClient`). A recorded launch (`ah claude`, …) opens the capture
   session before the recorder starts, records it, and the inner launch joins
   it. Any failure fails the launch here, with a diagnostic naming the proxy
   or the server.
2. The agent adapter is given the placeholder credential
   (`ah-proxy-managed`) and copies no credential: neither the developer's own
   agent login nor a stored account of the device's credential registry is
   projected into the session home. `--account` names an account of the
   **proxy host's** registry: remote mode is decided before any account is
   resolved, the name travels in the capture-session request, and the proxy
   resolves it, so an account that exists only on the proxy host works and
   one the proxy does not have fails the launch before the agent starts
   (`remote_proxy_account_not_found`). The device's own registry is not
   consulted. Without `--account` the proxy host selects the account
   ([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md)).
   A session under a repository LLM policy sends the policy in portable form
   and is served within it on the proxy host
   ([Credentials-Management.md § Repository LLM policy in remote mode](Credentials-Management.md#-repository-llm-policy-in-remote-mode)).

   When the proxy's `201` answer carries a `placeholder` descriptor (the
   account is a Codex ChatGPT or grok login the proxy host holds), the
   adapter is given no API key at all, and `ah` writes the placeholder login
   in the agent's own format into a session-scoped configuration directory
   (`held-login-<id>`, `0700`, under `.agent-harbor/held-login/` of the
   agent's isolated session home, else under the relay directory) that links
   every other entry of the agent's own configuration directory, and points
   `CODEX_HOME` / `GROK_HOME` at it
   ([Remote-LLM-Proxy-Placeholder-Logins.md § What the device's agent sees](Remote-LLM-Proxy-Placeholder-Logins.md#what-the-devices-agent-sees);
   `e2e_held_login_launch_writes_the_placeholder_and_scrubs_credentials`). A
   recorded launch hands the descriptor to the inner launch with the capture
   session (`AH_RECORD_LLM_PROXY`); it is not recorded.

3. `ah` runs the relay in place of the agent:

   ```text
   llm-api-proxy raw-tls-mitm-launch --out-dir DIR --inherit-child-stdio \
       --remote-proxy https://HOST:PORT --remote-proxy-ca PEM \
       --remote-proxy-ca-sha256 HEX --remote-proxy-credential-fifo PATH \
       [--remote-proxy-dial IP:PORT] \
       [--remote-proxy-capture-session-request FILE] \
       [--remote-proxy-credential-shim-root DIR \
        --remote-proxy-credential-shim-layout home|goose-path-root|grok-home|claude-secure-storage \
        --remote-proxy-credential-shim-agent AGENT \
        --remote-proxy-credential-shim-version VERSION] \
       [--inject-node-extra-ca] [--inject-curl-ca] [--inject-codex-ca] [--inject-goose-ca] \
       [--strip-cmdtrace-skip-guard] -- AGENT ARGS...
   ```

   These are options of the internal helper, not `ah` flags. Every
   local-interception option (`--origin`, `--route`, `--shim`, the secret
   shielding, broker and account-credential options, …) is refused with
   `--remote-proxy`.

4. The relay re-checks the CA file against the verified fingerprint and its
   name constraints, copies it to `DIR/remote-proxy-ca.pem`, and binds a
   loopback listener. The agent gets `HTTPS_PROXY`/`https_proxy` pointing at
   that listener, `NO_PROXY`/`no_proxy` replaced by `localhost,127.0.0.1,::1`
   (so an inherited `NO_PROXY` cannot exempt a provider host), and the same
   per-agent trust variables as a local launch, pointing at the verified CA
   ([Process-Scoped Trust Injection](#process-scoped-trust-injection)).
5. The relay holds no CA and terminates no TLS. A `CONNECT` to a provider
   host (the intercepted host set the remote route table and the CA's name
   constraints come from) is forwarded to the remote proxy over TLS that
   trusts only the verified CA, with
   `Proxy-Authorization: Basic base64(capture_session_id:token)` added by the
   relay; a `Proxy-Authorization` the agent sent is never forwarded. A
   refusal (`401`, `403`, `407`, …) is passed back to the agent verbatim. A
   `CONNECT` to any other host is tunnelled from the device directly, because
   the remote proxy refuses non-provider targets. Any other request is
   answered `405` (`remote_relay_connect_only`). Every request the relay
   answers, a refusal above all, is recorded in `relay-tunnels.jsonl` of the
   launch's directory with its target, route, status and code, and the
   refusals are named on the relay's stderr once the agent exits (Q104,
   [Remote-LLM-Proxy-Launch.md § The relay's tunnel log](Remote-LLM-Proxy-Launch.md#the-relays-tunnel-log-decision-q104)).
6. Every provider credential the operator exported
   (`ah_agents::llm_credentials::AGENT_CREDENTIAL_ENV_VARS`) is removed from
   the agent's environment and the agent's own credential variables are set
   to the placeholder (for a held login they stay unset, because Codex
   prefers an API key over its `auth.json`). The proxy replaces whatever the
   agent presents
   ([Credentials-Management.md](Credentials-Management.md) § Remote proxy
   accounts).
7. When the agent's measured switching strategy writes its native login
   (ACS-REQ1; a Goose on a held ChatGPT login), the relay also runs the
   session's **credential shim** (`--remote-proxy-credential-shim-*`, its
   key on the credential pipe): as the agent starts it opens its own
   link to the proxy (`POST /.well-known/agent-harbor/credential-shim`,
   upgraded to the shim protocol), on which the proxy orders the new
   account's placeholder login written when it switches the session; the
   link ends with the agent
   ([3rd-Party-Agents/Credential-Switching-Shim.md § Remote-mode link](3rd-Party-Agents/Credential-Switching-Shim.md#remote-mode-link)).

**The device token never reaches the agent.** It is not in the relay's or the
agent's argv or environment, which every process of the same user can read
(`/proc/<pid>/cmdline`, `/proc/<pid>/environ`), and not in any file the agent
can read. `ah` creates a FIFO (`0600`) in a fresh `0700` directory under the
launch's output directory, writes the credential into the pipe and keeps a
descriptor of it open, and passes only its path; the relay opens it, checks
its owner and modes, unlinks it at once, drains it and only then starts the
agent. A pipe's contents exist only in the kernel's buffer, never on disk.
(An inherited descriptor alone would not survive every launch substrate: the
Linux sandbox marks every descriptor above stderr close-on-exec, and the
macOS sandbox launcher `exec`s.) An agent running as the same user without a
sandbox can still read the device's token cache
(`$XDG_STATE_HOME/agent-harbor/llm-proxy/<server>/device-token.json`, `0600`)
or attach to the relay process; keeping the token out of the agent's own
inputs prevents it from being disclosed through the agent's logs,
transcripts and tool output, not from a hostile agent with the user's full
privileges. On Windows the FIFO is a named pipe with an owner-only DACL that
`ah` serves once, and the relay is passed its name (decision Q97,
[Remote-LLM-Proxy-Launch.md § Native Windows devices](Remote-LLM-Proxy-Launch.md#-native-windows-devices-decision-q97)).

**Under the Linux namespace sandbox** (the default for `ah claude` and the
other direct launchers), the relay runs inside the sandbox with the agent,
exactly where the local capture wrapper runs, so the agent's network
namespace, egress firewall and PID namespace apply to it too. Only the
destination of the agent's LLM traffic changes: the sandbox's
deny-by-default egress allowlist admits the remote proxy's host as the
agent's LLM endpoint, in place of the provider host a local launch admits,
and the relay's uplink is the sandbox's slirp uplink. When the proxy URL
names this host's loopback (`localhost` or a loopback address, which the
namespace has its own copy of), the sandbox may reach that one port of the
host's `127.0.0.1` at its gateway `10.0.2.2`, the mechanism every
host-loopback LLM endpoint uses, and `ah` passes the relay
`--remote-proxy-dial 10.0.2.2:PORT`: the relay dials there while its TLS
handshake still verifies the URL's own host against the verified CA, so
only the route changes. A proxy named by a host name is resolved by `ah` on
this host, with this host's name service, before the sandbox starts, and the
relay is passed `--remote-proxy-dial ADDRESS:PORT` for the address it
resolved to (a loopback one becomes the gateway route above); the allowlist
admits that address, for the proxy's port only, with the name. The sandbox's own resolver does not see
what this host's name service resolves by other means (mDNS `.local` names,
`/etc/hosts` through `nscd`), so a relay left to resolve the name itself
could not reach the proxy (decision Q93,
[Remote-LLM-Proxy-Launch.md § The default Linux sandbox](Remote-LLM-Proxy-Launch.md#the-default-linux-sandbox-decision-q93)). The FIFO and the CA copy live in the launch's output
directory, which the sandbox mounts for the wrapper as it does for local
capture.

**Refused launches.** Remote mode refuses, with a diagnostic and no fallback
to direct access: `agy` on macOS (its Go frontend ignores `SSL_CERT_FILE` there
and would need the CA in the login keychain, which a launch never modifies;
☐ served once installation trusts the CA, RLP-REQ2);
an ACP client whose bridged command names no agent remote mode serves (an
ACP client bridged to Claude Code, Codex, OpenCode or grok is served as that
agent, decision Q96,
[Remote-LLM-Proxy-Launch.md § The ACP client](Remote-LLM-Proxy-Launch.md#the-acp-client-decision-q96))
and the browser-automation agents (no local agent process the relay could
attribute); devcontainer and VM executors (the guest starts the
agent outside this device's relay) other than a host-network devcontainer
and a local QEMU VM, which a guest relay on the host serves (RLP-REQ5,
[Remote-LLM-Proxy-Launch.md § Devcontainer and VM guests](Remote-LLM-Proxy-Launch.md#-devcontainer-and-vm-guests)); on a native Windows device, `agy` (it trusts only the Windows certificate store) and a default-sandboxed launch without `--allow-network` (Q97); hosts that are neither Unix nor Windows (no credential pipe); and a launch whose
configuration cannot say whether `[llm-proxy]` is set because
the configuration did not load, or a layer was dropped as invalid, while one of
the sources it could not use mentions `llm-proxy`. When none of them does,
remote mode is ruled out and the launch proceeds as before.

**Session metadata.** The recorder reads `AH_RECORD_LLM_PROXY`
(`{"url", "capture_session_id"}`, never the token) and writes it as
`session_metadata.llm_proxy`, so the remote proxy's per-session capture log
can be correlated with the AHR recording.

<a id="lrc-req5"></a>

#### LRC-REQ5: A relay whose capture session was closed opens a new one and retries

(Requested by the fleet's main-manager on 2026-11-07 after the incident
below; approved by the operator on 2026-11-14, together with removing the
default maximum age of a capture session: "the idle limit plus the automatic
session renegotiation on the side of the client is enough of a resource
protection".) When the remote proxy answers a
provider `CONNECT` of a running relay `403` with
`remote_proxy_capture_session_expired` (the session was closed: expired,
evicted, or closed because the server answered that the token it was opened
with is no longer active) or `remote_proxy_capture_session_rejected` (the proxy does not
know the session, for example after its state was lost), the relay opens a
new capture session itself and repeats that `CONNECT` once under it, before
it answers the agent. The agent sees an opened tunnel, not
`ERR_PROXY_TUNNEL`.

- **The request.** The relay sends exactly the capture-session request the
  closed session was opened with (`ah_session_id`, `agent`, and `account`,
  `associated_account` and `llm_policy` when the launch had them) to
  `POST /.well-known/agent-harbor/capture-sessions` with
  `Proxy-Authorization: Bearer <token>`, over its own TLS connection that
  trusts only the verified CA. `ah` keeps that request from the moment it
  opens the session (a recorded launch hands it to the inner launch in
  `AH_RECORD_LLM_PROXY`, `capture_request`, which is not recorded), so the
  new session names the same AH session even when no session id was given.
  `ah` writes it, with the `placeholder` descriptor the proxy answered, to
  `capture-session-request.json` in the launch's directory
  (`{"request", "placeholder"}`) and passes it as
  `--remote-proxy-capture-session-request FILE`; the relay reads it once,
  before the agent starts, so the agent cannot change what is sent later. It
  holds no secret. A guest relay gets the same in memory. A relay started
  without it does not re-register, as before. The proxy's session affinity
  ([Remote-LLM-Proxy-Account-Selection.md](Remote-LLM-Proxy-Account-Selection.md))
  binds the new session to the account the AH session last had, or to the
  account the request names.
- **The same login.** A new session whose `placeholder` descriptor differs
  from the first session's (it is bound to another held login, whose
  placeholder the agent was not given) is not used: the request counts as
  failed, and the refusal stands.
- **One session for every tunnel.** Every later `CONNECT`, and the credential
  shim link, present the new session. A refusal of a session the relay has
  already replaced is repeated under the replacement without a new request,
  so a burst of tunnels refused together opens one session. A shim link
  refused for its session is retried, with its back-off, until the relay
  has a new one.
- **Bounds.** At most one new session and one repetition per `CONNECT`.
  The relay sends its next capture-session request no sooner than 10
  seconds after its last one, successful or not; after a request that
  opened no usable session the wait is twice the wait before it (10 s,
  20 s, 40 s, … at most 5 minutes), and it is 10 seconds again once a
  tunnel opens under the session the relay presents (decision Q118). The
  request has 30 seconds in all, and a tunnel waits at most 30 seconds for
  a request another tunnel is making. A tunnel refused again after its
  repetition gets the proxy's refusal verbatim.
- **The cause the agent is told** (decision Q118). When the proxy refuses
  the request itself (`403` `remote_proxy_no_account` when no account can
  serve the session, another `403` policy refusal, `401` for a rejected
  token, a `503` from a verifier it cannot reach for a token it never
  accepted, decision Q117), the agent's tunnel is
  answered with that refusal (its status, its JSON body and its
  `Retry-After`), and so is every tunnel refused for the closed session
  before the relay's next request, so the agent learns why no session
  opens rather than that its old one closed. A request that got no answer,
  or whose session the relay could not use (another login's placeholder),
  leaves the tunnel's own refusal, verbatim. Before Q118 the relay passed
  the closed session's refusal on and asked again every 10 seconds for as
  long as the agent kept connecting. It never replaces the device token
  (Q28). A device running more relays than `--capture-sessions-per-device`
  allows (64 by default) makes each re-registration evict the least
  recently used session of another relay, which re-registers on its next
  `CONNECT`; before LRC-REQ5 that relay stopped working instead.
- **Recorded.** Each request is one line of `relay-tunnels.jsonl`, written
  even past the file's 4 MiB soft limit as a refusal is:
  `{"time", "method": "POST", "target": <the proxy's host:port>, "sent":
<when the relay sent the request>, "route": "remote_proxy", "outcome":
"capture_session_reopened" | "capture_session_reopen_failed", "status":
<the proxy's answer to the request, 0 when there was none>, "code": <the
refusal that triggered it>,
"previous_capture_session_id", "capture_session_id", "account",
"selection_reason", "detail"}`, and a `tracing` event (`info` when it
  succeeded, `warn` when it did not). `time` is when the answer came back
  (or the request gave up) and `sent` when the request went out, both UTC
  RFC 3339 with milliseconds; the wait before the next request counts from
  `sent`, so the spacing of `sent` is the relay's back-off however long the
  proxy took to answer. A capture session id is not a
  credential: the proxy binds each id to the device and the token, so the
  log may name them, which correlates it with the proxy's own
  `closed capture session` lines and with its refusal lines, which name the
  refused session too. A failed request's `detail` ends with the wait
  before the next one (decision Q118), and a tunnel answered with the
  request's refusal is a `refused` line with that refusal's status and
  code.
- **Traffic sources.** The relay's traffic report reads the proxy's request
  records of each session in the order the relay presented them. It moves
  on from a session once the proxy reports it closed and every record is
  read (or the proxy no longer knows it), sends that session's last batch
  as final, and declares the next session as a proxy capture source of its
  own, read from its first record
  ([LLM-Traffic-Sources.md](LLM-Traffic-Sources.md)). The recording's
  `session_metadata.llm_proxy` still names the first session.
- **Out of scope.** A request inside a tunnel that was already open when its
  session closed is answered `502` `remote_proxy_capture_session_expired` by
  the proxy inside the agent's TLS session, which the relay cannot see or
  repeat. The agent's next `CONNECT` is served under a new session.

_Why_: on 2026-11-06 from 23:52 EET the Agent Harbor server that
macbook-2012's proxy verifies tokens with stalled on its database for up to
30 s at a time, so introspection timed out (10 s) and, because revalidation
fails closed and the 30 s positive cache had lapsed, the proxy closed every
capture session it held in memory for the affected tokens (46 sessions on 5
devices in five such events by 00:50). The relays of the running sessions
kept presenting the closed sessions, so every provider `CONNECT` they made
after that was refused `403` `remote_proxy_capture_session_expired`
(m4: 14 of its 38 relays, each refused on every provider tunnel), and each
session sat idle after `ERR_PROXY_TUNNEL` until it was relaunched. The
relays whose sessions were only on disk at the time (not used since the
proxy's last start) were not closed, which is why the failure looked
intermittent across a device's sessions. (An unanswered revalidation does not
close a session, [§ Hub outages](#device-token-hub-outages), decision Q117;
the relay reopens a session closed for any other reason.) _Observed_:
`device_relay_reopens_a_capture_session_the_proxy_closed_mid_session`
(`crates/llm-api-proxy/tests/device_relay.rs`): the proxy evicts a running
relay's session, and the agent's next two requests are both served, under
one new session, with one `capture_session_reopened` line;
`device_relay_opens_one_new_session_for_tunnels_refused_together`: five
tunnels refused together are served after one request, and the traffic
report delivers the first session's records as final and the new
session's after its declaration;
`device_relay_passes_the_refusal_on_when_no_new_capture_session_opens`: a
request the proxy refuses leaves the agent the original `403`, with one
`capture_session_reopen_failed` line for two refused tunnels.

## Automated Test Strategy

Automated tests should exercise transparent capture without contacting live
providers:

```text
real agent process
  -> production-looking provider host/SNI
  -> command-trace connect redirection
  -> local AH TLS MITM
  -> endpoint route classifier
     -> custom local LLM backend for known inference endpoints
     -> local provider-shaped upstream for non-LLM endpoints
  -> recorder notification socket
  -> AHR event fusion and snapshot indicators
```

Required automated coverage:

- Per-agent config-override mock backend tests remain as compatibility
  coverage.
- Per-agent transparent-MITM mock backend tests prove the production-style path
  does not depend on official provider override flags.
- Non-LLM passthrough tests prove startup/auth/config/unknown traffic is not
  routed to the custom LLM backend.
- AHR/session-file agreement tests prove captured LLM events, native session
  files, and terminal/snapshot records agree where native session files exist.
- Snapshot-indicator tests prove expected events are sourced from request
  capture and are correlated to visible terminal state.
- `--no-monitoring` tests prove degraded capabilities are explicit and stable.

Current E2E coverage includes
`transparent_request_capture_ahr_matrix_records_llm_requests`, which runs a
Claude/Codex/Cursor/Gemini/OpenCode/Grok-shaped request matrix through the real
`ah agent record` recorder, `llm-api-proxy raw-tls-mitm-launch`, command-trace
connect redirection, process-scoped CA injection, a provider-shaped local TLS
upstream, and a local custom backend. Each case proves that non-LLM provider
traffic is forwarded to the provider-shaped upstream, only recognized
inference traffic is routed to the custom backend, and the resulting AHR file
contains exactly one `LlmRequest` with provider token usage. The companion
`no_monitoring_ahr_records_degraded_capability_without_llm_events` regression
proves `--no-monitoring` records an explicit degraded capability profile and
does not claim request-capture-derived `LlmRequest` events.

The real-agent snapshot/AHR E2E harness also includes transparent
request-capture variants for Claude, Codex, Cursor, Gemini, OpenCode, and Grok. These
variants intentionally leave the official provider base URL override unset,
configure request capture with `AH_REQUEST_CAPTURE_ROUTES` and a local
provider-shaped pass-through upstream, and require the recorded AHR file to
contain full monitoring capabilities plus at least one token-usage-bearing
`LlmRequest`. This keeps the older explicit configuration-override tests as a
compatibility baseline while proving the production-style request-capture path
feeds AHR event fusion and snapshot indicators for each supported local agent.
The same five-agent matrix is also exercised through
`ah agent record -- ah agent start --agent <agent> ...`, proving the legacy
`ah agent start` surface enables the final third-party process wrapper when the
recorder notification socket is present.

Live-provider smoke tests are manual and developer-operated:

```text
just test-mitm-claude
just test-mitm-codex
just test-mitm-cursor
just test-mitm-gemini
just test-mitm-opencode
just test-mitm-grok
```

Those targets validate current real clients, credentials, provider behavior,
and local CA/trust compatibility, but they should not gate normal CI.

## Relationship to AHR Event Fusion

Request capture produces observed LLM events. AHR event fusion consumes those
events and correlates them with:

- PTY byte stream offsets.
- Command execution traces.
- Snapshot creation events.
- Native agent session files.
- Sub-agent boundaries.

The request-capture layer should avoid embedding recorder-specific ordering
logic. It should emit complete, timestamped, provider-normalized events. The
fusion layer decides how those events are ordered, correlated, displayed, and
written into AHR.

## Planned Changes: Cost and Cache Accounting

☐ Measure what every session, fork and persistent agent costs, with prompt-cache
reads and writes separated, from the usage data providers already return. The
transparent capture sees all provider traffic, subscription and API-key alike, and
recordings already keep the raw usage objects; no side channel is needed. Facts about
each provider's fields, lifetimes and prices are in
[Prompt Caching](3rd-Party-Agents/Prompt-Caching.md).

- **Attribution.** Tie every captured request to its Agent Harbor session, task,
  fork parent and alias. The capture currently records the provider host in the
  session field.
- **Complete usage.** Extract into typed fields, for every request: input, output,
  cache reads, cache writes split by lifetime tier (Anthropic 5-minute and 1-hour),
  OpenAI Chat and Responses cached and cache-write tokens, and Gemini cached tokens.
  The recorder currently misses Responses `input_tokens_details.cached_tokens`, and
  per-session aggregation keeps only OpenAI-style cached reads.
- **Request-side directives.** Record each request's cache directives — Anthropic
  `cache_control` positions and TTLs, OpenAI `prompt_cache_key` and retention
  options — which are currently stripped, because a miss cannot be explained or an
  expiry predicted without them.
- **Cache state.** Fingerprint each request's cacheable prefix at its breakpoints,
  classify every request as a hit, partial hit or miss, and keep, per prefix, the
  last write and read time and the requested lifetime. Expose the predicted expiry
  so a [persistent agent](Persistent-Agents.md) can decide to rebuild rather than
  pay a full write.
- **Prices.** A versioned price table per provider and model, including cache write
  multipliers by lifetime tier and cache read multipliers. Subscription traffic is
  reported as API-equivalent cost alongside the plan quota it consumed, and as plan
  cost where the plan's capacity is estimated
  ([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost)).
  USD budgets remain refused until this exists.
- **Reports.** Per request, session, fork, alias and practice: tokens by category,
  cache hit rate, cost, and the misses that should have been hits.

Tests use the real agent binaries against the scenario LLM mock, which returns
provider-shaped usage including cache fields, plus an opt-in live test per provider
that confirms a predicted hit is billed as one.

### Implementation status (EP14)

Delivered for sessions and tasks; fork, alias and practice attribution and
reports are EP15 of the Enabled Practices plan.

- **One usage normalizer.** `ah_llm_cost::normalize_usage`
  (`crates/ah-llm-cost/src/usage.rs`) is the only code that reads provider usage
  objects. The MITM capture, the explicit-proxy broadcasts, the recorder's
  capture-artifact fallback, the mitmproxy dump parser and the Active Proxy's
  `normalize_usage` all call it. The request path names the dialect; a field the
  path's dialect leaves empty is filled from any dialect's names (Grok's
  `/v1/responses` reports Chat-style `prompt_tokens`). A streamed response's
  usage pieces are deep-merged. `TokenUsage` gains a typed OpenAI
  `cache_write_tokens`, and Responses `input_tokens_details.cached_tokens` lands
  in `input_cached_tokens`. `UsageBreakdown` splits every dialect into
  disjoint billing categories: uncached input, cache read, 5-minute, 1-hour and
  default-lifetime writes, and output. Anthropic writes without a tier split
  count as 5-minute writes, the API default.
- **Capture record.** `LlmApiCallData` carries the AH session (`session_id`,
  no longer the provider host), `task_id`, `provider_host`, typed cache counts
  (`cache_read_tokens`, `cache_write_tokens` and the 5-minute and 1-hour
  shares), and the request's cache observation. `raw-tls-mitm-launch` takes
  `--ah-session-id`, `--ah-task-id` and `--credential-account`, defaulting to
  `AH_SESSION_ID`, `AH_TASK_ID` and `AH_CREDENTIAL_ACCOUNT`. The recorder stamps
  its own session on a capture that names none. AHR `LlmRequest` events carry
  `sessionId`, `taskId`, `providerHost` and `cacheObservation`.
- **Cache observation.** Each request's `CacheObservation` records its
  directives: Anthropic `cache_control` positions and TTLs (and top-level
  automatic caching), OpenAI `prompt_cache_key`, `prompt_cache_retention` and
  `prompt_cache_options` (`ttl`, `mode`), and Gemini `cachedContent`. It also
  records its cache points and a SHA-256 fingerprint chain over the prompt's
  blocks in cache order, seeded with the dialect and model, with `cache_control`
  markers removed. The chain is delta-encoded against the capture process's
  recent requests.
- **Classification.** `ah_llm_cost::CacheClassifier` replays a session.
  Before each request it predicts a hit from the prefixes earlier requests
  wrote. It then reads hit, partial, miss or uncached from the request's usage,
  and explains each miss as `cold_start`, `prefix_changed` (with the diverging
  block), `expired` (idle time against the lifetime), `lookback_overflow` (a
  live prefix more than 20 blocks before the breakpoint) or `unexplained` (a hit
  was predicted). Per prefix it keeps the last write and read times, the
  lifetime and the predicted expiry. Implicit caches (OpenAI, Gemini) are
  assumed to have written once the prompt reaches the provider minimum, with a
  conservative 5-minute lifetime unless the request states one.
- **Prices.** `crates/ah-llm-cost/data/price-table.toml` is versioned data.
  Each provider block cites its pricing page and retrieval date. Rates are base
  input and output plus cache-read and cache-write multipliers by lifetime tier
  (`5m`, `1h`, `default`), with per-model overrides, long-context rates,
  `max_prompt_tokens` (a prompt longer than the row prices is unpriced, not
  billed at the short-prompt rate) and `valid_until`. Model ids match exactly, with dated-snapshot and platform
  spellings; agent aliases such as `sonnet` are deliberately unpriced.
- **Reports.** `ah_analytics::session_cost_report`, exposed as
  `ah session cost <recording> [--json]` ([Session CLI](CLI/session.md)), reports
  per request and per session: tokens by category, cache hit rate, cost (absent,
  not zero, for an unpriced model), classification, the misses that should have
  been hits, the prefix states and, per credentials account, the API-equivalent
  cost beside the plan quota read from the account's `RateLimitInfo`. An account
  without telemetry reports the quota as `unknown`. The analytics processor sums
  cache reads and writes by tier per session (`Metric::Tokens` buckets
  `cache_read`, `cache_write_5m`, `cache_write_1h`, `cache_write_default`).
- **USD budgets.** See [Task Orchestration SDK → Spend budget](Task-Orchestration-SDK.md#spend-budget).

## Live Usage, Session Cost and Context Occupancy

Approved (operator, 2026-11-05). The session viewer shows a session's cost and context
occupancy while it runs ([Session-Viewer-Status-Bar.md](Session-Viewer-Status-Bar.md)),
and the account-limits store calibrates plan capacity from served usage
([Credentials-Management.md § Plan cost](Credentials-Management.md#mas-plan-cost)).
Both need every request's usage live, in every proxy mode. In remote-proxy mode,
the mode the fleet's `ah <agent>` launches use, the device's relay is a CONNECT tunnel
(`run_remote_relay_launch`) and the remote proxy that holds the plaintext captures
nothing for the session, so no usage exists on the device; in local-MITM mode the
recorder writes `LlmRequest` events to the `.ahr` but not to the live view or the
daemon.

### Requirements

<a id="lrc-req1"></a>

#### LRC-REQ1: Every request yields one usage record, live, in every proxy mode

Each LLM request a session makes yields exactly one usage record carrying the
provider's usage (every `UsageBreakdown` category), the model, the provider
request id, the request's role (`main`, `subagent`, `compaction`, `auxiliary`),
the account, the window headers and the time. It reaches the live viewer, the
`.ahr` and the local daemon while the session runs, whichever proxy serves it:

- **local MITM**: the recorder forwards the `LlmApiCall` notifications it
  already receives to the live view and the daemon, not only to the `.ahr`;
- **remote proxy**: the proxy host emits a usage record (no request or
  response body) for each request of a registered capture session, and the
  device receives it through the hub's session event stream;
- **fallback**: while neither is available, the recorder reads the agent's
  transcript usage (Claude Code `message.usage`, de-duplicated by `requestId`,
  since every content block repeats it) and marks the figures derived from it
  as partial (the transcript omits the compaction call itself).

Records are de-duplicated by provider request id, so a held, replayed or
retried request is counted once. A stream cut before its final usage is
counted from its first usage event (Anthropic `message_start`) plus output
estimated from the streamed text, and marked estimated; a stream the agent
cancels (it closes the connection, resets its HTTP/2 stream, or closes its
WebSocket during a turn) is cut too, and still yields its record. _Why_: the cost and
occupancy figures must not depend on the agent or on the proxy mode.
_Observed_: a remote-proxy Claude Code session with one subagent call and one
compaction delivers each record once, live.

**As implemented (M2 of the status-row campaign, 2026-11-07).**

- **The record** is the session event `llm_usage`
  (`ah_rest_api_contract::SessionLlmUsageEvent`, appended last to `SessionEvent`
  so the SSZ union stays compatible with the previous fleet pin): `requestId`,
  `role`, `model`, `usage` (the typed `TokenUsage` of EP14's normalizer, every
  `UsageBreakdown` category derivable from it), `estimated`, `source`
  (`local-proxy`, `remote-proxy`, `transcript`), `account`, `windowHeaders` (the
  response's `anthropic-ratelimit-unified-*` and `x-codex-*` headers), `sessionId`,
  `providerHost`, `startedAtMs`, `completedAtMs`, `timestamp` and
  `contextWindowTokens` (below). The `ah-llm-usage`
  crate builds and reads it; consumers read records through its `UsageLedger`
  (from `ah_llm_cost::live_usage`), which counts each request
  id once (a proxy's record replaces the transcript's, an exact one an estimated
  one) and says whether the figures are partial (some record is the transcript's)
  or estimated.
- **The effective context window** (operator-approved 2026-11-11). The
  record carries `contextWindowTokens`, optional and appended last in the
  record: the window the request ran with, which the holder of the request
  decides. A request that asked for the 1M window, whether by a `context-1m-*`
  value in its `anthropic-beta` header or a model id ending in `[1m]`, has
  1,000,000, even for a model whose default window is 200K (Claude Sonnet 4.5
  and 4 with the 1M beta), since the record names the bare model. Otherwise
  the holder sets the model's window from the price table's `context_window`
  column when it has one, and leaves the field absent when it has none. The
  field travels as JSON only: the shipped SSZ layout of `llm_usage` has no such
  key, so a reader of the SSZ union, and the local capture's recorder, which
  builds its records from the notification socket's `LlmApiCall` (that layout has
  no window either), get it absent (`issues/2026-11-13-the-local-capture-cannot-read-the-effective-context-window-so-its-views-measure-against-the-price-table.org`). A reader measures occupancy (LRC-REQ3)
  against the field when present and against the price table, then 200K, when
  absent (an older record, the transcript's). `model` is unchanged and still prices the request. The
  variant is not yet in a deployed fleet release (M2 awaits its deploy), so
  the field joins it without a compatibility step; once a release carries the
  variant, a further field needs the fleet-compatibility handling of LU-REQ7.
- **The request id** is the response's `request-id` header (Anthropic; Claude Code
  records the same value as `requestId`), else `x-request-id` / `openai-request-id`,
  else the response message's own id.
- **How a request's role is decided** (`ah_llm_cost::live_usage::classify_request_role`,
  by the proxy holding the plaintext): the agent's own word first — Claude Code's
  `x-claude-code-request-class` (`main`, `subagent` and `workflow` as `subagent`,
  `compaction`, `auxiliary` and `side_reply` as `auxiliary`; Claude Code 2.1.312
  sends it when its gateway hint headers are on), Codex's `x-openai-subagent`
  (`compact` is `compaction`, `memory_consolidation` and `guardian` `auxiliary`,
  any other value `subagent`), then the `thread_source` of Codex's
  `x-codex-turn-metadata` (a JSON object Codex sends on every Responses
  request and WebSocket handshake; `ThreadSource` in its
  `codex-rs/protocol/src/protocol.rs`): `subagent` is `subagent`, `user` and
  `automation` (a thread Codex's own analytics count as a user's) decide
  nothing, and any other value is `auxiliary` (`guardian_review`,
  `memory_consolidation`, the TUI's title call — `system` on 0.154.0,
  `thread_title` on 0.167.1, which sends no `x-openai-subagent` — its recap
  `system`, `tui_side_chat`, `ambient_suggestions`, `thread_sample`, or a
  source a later Codex adds, which it marks as not the user's conversation);
  then a compaction body (the agents' summarization
  prompts, a Codex remote compaction); then Claude Code's `x-claude-code-agent-id`,
  which it sends on every sub-agent request, as `subagent`; then the
  **side-call catalogue** (below); otherwise `main`. A tool-less request is
  not `auxiliary` by that alone: Claude Code's titles and suggestions are
  recognised by their signatures, and a tool-less main turn of any agent
  (Codex's, aider's) stays `main`.
- **The side-call catalogue** (operator decision, 2026-11-11). This
  requirement defines an auxiliary call by its purpose, so a proxy needs a way
  to recognise one its agent does not label. For each agent the catalogue
  lists the signatures of its unlabelled title, summary and other side calls,
  the way the classifier already recognises the agents' compaction prompts: the
  fixed text the agent's own prompt template puts at a stated place (the
  start of one of the system prompt's text blocks, or the start of the last
  user message, which the template appends; an entry names the place, so a
  user's own words elsewhere cannot match), the `max_tokens` (or output limit)
  the agent sets, and whether the request offers tools, each entry naming the
  agent and the range of its versions it was captured from. A request that
  matches an entry is `auxiliary`. **A request that matches no entry stays
  `main`**, whatever its agent and whether or not it offers tools, so an agent
  whose main turns offer no tools (aider) is counted right and an unrecognized
  side call is counted as a main turn rather than dropped from the occupancy,
  until its signature is added.
  - **Where it lives.** The data is `crates/ah-llm-cost/src/side_call_catalogue.json`
    (schema `ah-llm-cost.side-call-catalogue.v1`), read by
    `ah_llm_cost::side_calls::matching_entry` beside the classifier. The agent
    is named by the request's `User-Agent` (`claude-cli/`, `codex-tui/` or
    `codex_exec/`, `opencode/`, `GeminiCLI`), and an entry's `versions` range
    is inclusive over numeric segments. An entry records the `captured` file it
    was read from, and the fixtures under `crates/ah-llm-cost/tests/fixtures/side-calls/`
    are those captures, taken from each agent's current version.
  - **Adding an entry** is a data change: capture the agent's side call and its
    main turn in one session (drive the agent against a recording endpoint, so
    no provider is called and no personal file reaches the prompt), read the
    fixed text, the output limit and the tools off the capture, add the entry
    with its `captured` file, and extend the classifier tests with the capture.
    A version whose side call was not captured has no entry, and its side calls
    are `main` until one is.
  - **Compaction is not a catalogue entry.** OpenCode's compaction call (its
    context summarisation agent, `You are a context summarization agent.`, in
    the system prompt) is the agent's summarisation prompt, so it is the role
    `compaction` through the compaction bodies, not `auxiliary`; the catalogue
    holds OpenCode's title only.
- **Remote proxy**: `serve-remote` with `--token-verifier server:URL` posts each
  record, and a notice for each capture session it opens, to that server (the hub)
  at `POST /api/v1/llm-proxy/usage` with its service token, which needs the
  `llm-usage:write` scope ([REST API § Remote LLM Proxy](REST-Service/API.md#remote-llm-proxy)).
  The posting never delays a request: a bounded queue drops and counts what does
  not fit. What the hub has not taken waits in the proxy's backlog, bounded by
  size (32,768 items and 32 MiB, the oldest dropped first and logged), never by
  time or by the number of posts: a post that gets no answer within the
  proxy's 10-second limit (or a transient one: `408`, `429`, `5xx`) leaves its
  records at the front of the backlog, posted again after a wait that doubles
  from 1 s to at most 30 s, so a hub outage of any length loses only what the
  backlog has no room for. While the hub does not take posts, the backlog is
  kept in `usage-backlog.json` in `--state-dir`, so a proxy restart keeps it
  too. The hub takes a record whose request id the session already holds as a
  re-post, without forwarding it again, so a re-post neither loses nor
  duplicates a record whether or not the hub took the first post. The hub
  answers within that limit while it is busy writing, and both sides log a
  failed post with its cause
  ([REST API § Remote LLM Proxy](REST-Service/API.md#remote-llm-proxy),
  `POST /api/v1/llm-proxy/usage`: "The hub answers in time", "The proxy's
  backlog", "Kept across a restart", "Re-posts", "Diagnostics"). Each item names the
  digest of the device proxy token its capture session runs on, which the proxy
  authenticated; its owner is the user who issued that token (or, for a token
  issued without a user, the device).
  - For a session the hub holds a row for, it takes items only from the
    session's launcher on record (the user who created its task; for a direct
    session, which has no task, the user its first registration with
    `PUT /api/v1/sessions/{id}/direct` was authenticated as) and refuses
    every other owner's, without binding them. The launcher's item replaces a
    binding anyone else made before the row existed, and drops that binding's
    records.
  - A session with no row is bound to the owner of its first item, and items of
    any other owner are refused. The binding lasts until its owner has posted
    nothing for a day; only the owner's items refresh it.
  - **A binding outlasts a hub restart** (operator decision, 2026-11-18:
    "Persist bindings in the DB"). The hub stores each binding in its database
    (table `llm_proxy_usage_bindings`): the organization, the session, the
    owner's user and device, the capture session, and the time of the owner's
    last item. The stored rows follow the bindings the hub holds. A row is
    written when its binding is made, changes owner or capture session, and
    otherwise at most every ten minutes while the owner posts, so a binding
    reloaded after a restart can expire up to ten minutes early. It is deleted
    when its binding goes (the day's expiry, its owner's quota, the
    launcher's takeover). One writer per hub makes these changes after the
    item is answered, from the bindings as they are when it writes, so a post
    never waits for the database and no write can undo a later one; a failed
    write is retried five seconds later, and a restart before it succeeds
    loses that binding as before. At start the hub deletes the rows
    past their day and reloads the others, oldest first under the same
    quotas; a row that does not fit is deleted. A failed reload is logged and
    does not stop the hub. Only the open server, which alone serves the usage
    route, stores bindings. The proxy announces a capture session only once,
    so without the stored binding a restarted hub refused the stream of every
    idle session until its agent's next request. A binding still lasts its
    day after the device token or user it came from is revoked, across a
    restart as in memory. Without [LRC-REQ7](#lrc-req7)'s
    `llm-proxy.persist-usage` (off by default), only the bindings are stored: a
    restart still loses the records the hub held, which the device's
    recording keeps. With it on, the hub also commits each usage record as a
    database row before it answers the post, and a restart loses none.
  - Each owner has its own quota of sessions and bytes per organization (its
    records and the live channel's buffered copies of them). An owner over it
    drops only its own least recently used session, so no owner's traffic
    evicts or replaces another owner's binding. Past an organization's or the
    store's byte cap (live buffer included), new items are refused.
  - Every record needs a request id; a capture without a provider id derives a
    stable one from the exchange.

  The hub sends the records on the session's owner event stream as they
  arrive. A session with no row is served them alone, and only to the user it
  is bound to. A session with a row is served them under that row's ordinary
  team and ownership rules, and only its launcher's. Each stream is pinned to
  the owner it was opened for, its records live and in any backlog it is sent
  again, so a stream open when its session's binding goes (its owner's quota,
  the day's expiry, or the launcher's takeover) never carries a later
  owner's records. It gets a gap marker instead, and a stream of a session
  with no row then ends: the client reconnects and is admitted again, or
  refused. A reader
  whose stream fell behind, or whose session's backlog was cut, gets a gap
  marker (`source: gap`, which marks its figures partial), then the backlog
  again. A loss before the hub can see it gets the same marker: the proxy
  numbers each capture session's records (`seq`, **Record numbers** below), so
  a record dropped by the queue or the backlog, or held by a hub that restarted
  without [LRC-REQ7](#lrc-req7)'s persistence, leaves a hole the reader sees as
  a missing `seq`, and the reader marks its figures partial from that record on. A
  recorded remote-mode launch
  reads that stream with its own credential for the hub, reconnecting as the
  next item says, and passes only `remote-proxy` records and the hub's own gap
  markers on. The hub sends its markers in its usage frames, which carry no
  event id. A marker that carries an id comes from the session's timeline: it
  is one the device itself wrote and uploaded, coming back, and passing it on
  would write and upload it again for as long as the session runs. A direct launcher
  (`ah <agent>`) hands its in-process recorder the feed, and `ah agent record` (the
  REST executor's recorder) resolves it from the same configuration its recorded
  agent launch reads; a configuration it cannot resolve, or a launch routed by an
  explicit `--llm-api-proxy-url` it cannot see, gives no feed, and the transcript
  fallback applies. This is the one place
  the proxy pushes to the hub; the traffic-source records of
  [LLM-Traffic-Sources.md](LLM-Traffic-Sources.md#sources) are still delivered by
  the device.

- **The stream answers before the history loads.** The hub answers
  `GET /api/v1/sessions/{id}/events` at once and reads the session's history
  inside the stream, so the remote proxy's usage records (and the
  cache-warmth updates) reach the reader while the history loads; the
  timeline's events follow its history, in order. A session's history can
  take long to read (a topic numbered by its producer is read whole), and a
  recorder that waited for it before seeing any record stalled (M2f of the
  Status Row plan).
- **Record numbers (`seq`)**: every usage record carries its capture
  session's `seq`, so a reader can tell a lost record from one that never
  existed. (Manager-accepted amendment of 2026-12-02, settled with the proxy's
  owners before they implement it.)
  - **Stamped when produced.** The proxy gives a record its `seq` when it
    produces it, from 1 for each capture session, before the record enters the
    request-side queue, not when it posts it. A record dropped after that (the
    queue full, the backlog's bound, a post the hub answered with a final
    `4xx`, an unreadable backlog file) therefore leaves a hole. The proxy counts
    each drop by its reason in `ah_llm_proxy_usage_feed_dropped_total{reason}`
    (`queue_full`, `backlog_full`, `refused`, `backlog_file`), so every hole a
    reader sees has a counted cause.
  - **The counter survives a restart.** The backlog file exists only while the
    hub fails and is removed when it empties, so it cannot carry the counter.
    The proxy keeps each capture session's next `seq` in its own file in
    `--state-dir` (`usage-seq.json`, written as the backlog file is: atomically,
    owner-only, at most every 5 seconds when it changed, and at shutdown). A
    restarted proxy continues each capture session from the stored number. A
    crash between two writes can make the proxy reuse numbers it had already
    given; the reader handles that as below.
  - **The counters are bounded.** The proxy forgets a capture session's
    counter 24 hours after the session's last record (the hub's binding
    lifetime) or, past 4096 sessions, the one that numbered a record least
    recently. A forgotten session that produces another record numbers it
    from 1 again, which the reader sees as a `seq` going backwards and marks
    partial (below); so does an unusable `usage-seq.json`, which is logged and
    removed. (Manager decision, 2026-12-02.)
  - **Every drop has a counted reason.** `backlog_file` counts each malformed
    item of a backlog file read at start, and one for a backlog file that
    cannot be used at all, whose item count is unknown.
  - **A re-post keeps its numbers.** A re-posted record carries the `seq` it was
    stamped with: a backlog re-post, a re-post after a proxy restart, and the
    re-post of each half of a batch the proxy splits after a `400`
    (`llm_usage_item_invalid`; see REST-Service/API.md).
  - **A refused post.** For a `400` with the code `llm_usage_item_invalid` the
    proxy splits the batch in halves and posts each again, until the refused
    item is alone; it drops that item and counts it `refused`. A `400` with
    another code is final: the batch is dropped and each item counted
    `refused`. On every answer other than `2xx` the proxy logs the status and
    the body's `code` (else its problem `type`), title and detail, at most 512
    bytes, and never a record.
  - **A hub that does not take `seq` yet.** A `400` or `422` without a `code`
    member is what a hub built before `seq` answers to a batch carrying it:
    the production hub hff13 answers `422` with a plain-text body naming the
    unknown field (its JSON extractor's refusal; observed on staging on
    2026-12-05), and a body that is not a JSON object has no `code`. The
    proxy posts that batch once more with no `seq` on any item. If the hub
    takes it, the proxy logs a warning once and sends no `seq` for the rest of
    its process lifetime (its readers then see no numbers, as before `seq`),
    so each later batch is posted once; if it is still refused, the batch is
    dropped and its items counted `refused`. A refusal that carries a `code`
    is never answered this way: it is handled as a refused post (previous
    item). (Manager decisions, 2026-12-02: no record is lost on a mixed
    rollout; 2026-12-05: `422` too, after the staging pin check.)
  - **Rollout: the hub first.** A hub that takes `seq` (it accepts the field
    and answers an item error with its code and index) is deployed before the
    proxies that send it; both go in one pin. The previous rule keeps a proxy
    that reaches an older hub from losing records, at the cost of the numbers.
  - **The hub** stores and forwards `seq` with the record and keeps no other
    state for it. On its session event stream the record carries `seq` and the
    capture session that scopes it (`captureSessionId`), both copied from the
    post's item (what a proxy put in those fields of the record itself is
    replaced). The two are keys of the record's JSON form only, like
    `contextWindowTokens`: the record's SSZ layout is frozen
    ([Session-Events.md § Wire compatibility of the SSZ union](Session-Events.md#wire-compatibility-of-the-ssz-union),
    rule 2), and no SSZ path needs them, because the reader of the
    numbers is the recorder, which takes the hub's JSON stream and passes on
    only records and `gap` markers. The recording, the daemon and the live
    view see no numbers.
  - **The reader**, per capture session:
    - a `seq` past the next one expected is a hole: it records the missing
      range and marks the session's figures partial (`source: gap`) from the
      first missing record on;
    - a `seq` it already holds with the same request id is a re-post, and is
      ignored;
    - a `seq` that goes backwards (lower than one it holds, with a request id
      it has not seen) means the proxy reused numbers: the reader keeps the
      record, counts it once by its request id, and marks the figures partial
      from there, because it cannot tell what else was lost. It never drops a
      record for its `seq`.
- **Records within the hub's bounds**: a producer never emits a record the hub
  refuses for its size or cannot read for its nesting.
  `ah_llm_usage::usage_event`, which builds the remote
  proxy's, the local capture's and the transcript's records, brings each one
  under the bounds of `POST /api/v1/llm-proxy/usage`
  ([REST API § Remote LLM Proxy](REST-Service/API.md#remote-llm-proxy)). The
  proxy does the same to each item it reads from a backlog file. A record under
  every bound is not changed, except that a provider's own `ah_reduced` member
  is renamed (below).
  - **The counts are always sent.** Every typed count is read from the
    provider's whole object before anything is left out, and no scalar count is
    ever dropped.
  - **The provider's object** (`rawProviderUsageJson`, 16 KiB). An object over
    the bound is reduced. It keeps the members pricing reads (`inference_geo`,
    `speed`, `cost`), so the request's price is the same, then as many of its
    other top-level members as fit, smallest first. A member is kept whole or
    left out. One of the three over 1 KiB is no price input and is treated as
    any other member, unless it is a text that fits 1 KiB without the whitespace
    around it: that is kept without the whitespace, which pricing ignores. An
    object that fits once the whitespace between its members is gone is whole,
    not reduced. Of a document around the usage object, only the usage object is
    kept.
  - **Nesting** (112 levels). The hub's JSON parser reads at most 127 nested
    levels, and a usage post puts 5 of them around the provider's object, so an
    object of more than 122 levels makes the whole post unreadable. An object
    nested more than 112 levels deep (a margin of 10) is reduced too: every
    top-level member that makes it so is left out, whatever its size and even
    if its name is one pricing reads (pricing reads only a text or a number).
    The members left out are counted and named like the ones that are too
    large. The proxy's own parser has the same limit: in a provider's response
    and in a backlog file, an array or object nested deeper than 127 levels is
    read as `null` and everything else is read, so neither the response's counts
    nor the file's other records are lost with it. An object that is sent as a
    JSON text is reduced like the object in the text.
  - **A reduced object says so.** It has the member `ah_reduced`, which an
    object as the provider sent it does not have (an object that kept every
    member has it when the record gave up `modalityDetails`): `original_bytes`
    (the size of the provider's object, after the renaming below),
    `omitted_count`, and `omitted` (the
    names of the largest omitted members, at most 8, each cut to 64 bytes). A
    reader tells the two apart with `ah_llm_cost::raw_usage_reduction`.
  - **The marker is always ours.** When a record is built, a provider's own
    member named `ah_reduced`, of the usage object or of the document around
    it, is renamed to `provider_ah_reduced`, with `provider_` put before it
    again while that name is taken. Its value is kept, and the object's size
    does not matter. A record that is already built, as one from a backlog
    file is, is not renamed: there the member is the marker.
  - **The record** (32 KiB). A record still over the bound gives up, in this
    order and only as far as needed: separate `modalityDetails` entries of one
    phase and modality (added together), the rest of the provider's object
    except the priced members, and `modalityDetails` as a whole
    (`ah_reduced.omitted_modality_details` counts them), which makes room for
    more of the object again. What is then left, each part at its own bound, is
    under 32 KiB.
  - **Window headers** (64 headers, 8 KiB). The plan windows
    (`anthropic-ratelimit-unified-*`, `x-codex-primary-*`,
    `x-codex-secondary-*`) are kept first, then the others, shortest first. The
    entry `ah-omitted-headers` holds the number left out. It marks the request
    as served on a subscription plan, as a plan header does, so a record that
    lost every plan header is not priced as an API key's
    ([Real cost](#lrc-req2)).
  - **Text fields** (256 bytes). An over-long `model`, `account`,
    `providerHost`, `role` or `source` is cut and ends in `…`, so it matches no
    price row and no account. An over-long `requestId` is replaced by
    `ah-sha256:` and its SHA-256 in hexadecimal, so it still identifies the
    request.
  - **The recording's `LlmRequest` event** is uploaded with the recording, not
    in a usage post, and the hub returns it inside a session's event pages. The
    provider's object in it is bounded in its nesting like a record's, and not
    in its size.
- **Reconnecting to the hub's stream**: the hub decides that it does not
  serve a session with at most one database read, so the refusals a
  recorder's retries draw cost the hub little (M2f of the Status Row plan:
  each refusal took four pooled connections, and on 2026-12-02 the fleet hub
  answered about 1,270 slow ones an hour). The hub refuses the stream (`404`)
  while it does not serve the session's records, which is before the proxy
  posts the session's first record, again 24 hours after its last one, and
  for a session it never serves. A stream it served ends when the hub
  restarts, or when a session with no row loses its binding. The recorder's
  feed keeps the session's records coming for as long as the recorder runs,
  but a session the hub does not serve is asked again only when the recorder
  sees a new request of its own, or after a ceiling of about 40 minutes; a
  hub that fails (a `5xx` or `429` answer, a timeout, a connection error) is
  retried as before. Nothing is dropped by waiting: a late connection reads
  from the feed's cursor, or from the session's start on the first, so only
  the first request's records (and a request's after a 24-hour lull) arrive
  at the request's end rather than live (OBS-M16's hub volume review,
  2026-12-01: idle recorders' refused asks were 98% of this route). A host
  runs one feed per session, and every wait is drawn at random so that the
  feeds of a host do not reach the hub together (`ah_rest_client::herd::StreamPacer`,
  RA-M11 of the Single-Instance Work plan, after the 2026-11-27 hub restart
  storms):
  - **First connection.** A recorder that sees the session's requests itself
    (the agent's transcript is read: Claude Code) waits for the first one,
    since the hub refuses the session until its first record, then connects
    2-5 seconds later, letting the proxy's post land first; with no request
    in 40 minutes (±20 %) it connects anyway. Any other recorder connects
    within 3 seconds, so a fleet that relaunches every wrapper together
    connects over seconds rather than in one instant.
  - **While the hub refuses the session.** A recorder that sees the
    session's requests waits for the next one (then 2-5 seconds), or for 40
    minutes ±20 % at most, so an idle session asks at most twice an hour.
    Any other recorder's wait is a backoff whose step starts at 1 second and
    doubles to 40 minutes, drawn with full jitter, and at that ceiling is
    drawn within ±20 % of it: after its first hour an idle session asks at
    most twice an hour. A device relay that told the recorder of each request
    would give the other agents the first rule; it does not yet.
  - **When the agent exits.** A recorder that sees the session's requests
    tells its feed when the agent exits and it starts reading the last
    records: the feed asks the hub at once, skipping any wait for a request
    and the 2-5 seconds after one, and after a refusal asks again every 2
    seconds until the recorder stops reading. A session shorter than the
    wait after its first request still has its records read from the hub
    rather than only from the transcript, at the cost of one ask (a few for
    a session the hub never serves) when each session ends.
  - **After a disconnect.** When a stream the hub had accepted ends (a hub
    restart, a dropped connection), the wait is drawn uniformly over 0-30
    seconds. A restart's reconnects then arrive spread over half a minute,
    instead of all within a quarter second. A stream that keeps ending
    without a new record waits the backoff's draw when that is longer, up to
    a minute.
  - **Backoff.** Each failure doubles a step that starts at 1 second, and the
    wait is drawn uniformly from zero to it ("full jitter"). While the hub
    fails the connection (a `5xx` or `429` answer, a timeout or a connection
    error), the draw is at most 1 minute. It is never sooner than the hub's
    `Retry-After` (seconds or an HTTP date), which is honoured up to 10
    minutes; a longer one is logged and read as 10 minutes. A refusal (a
    `4xx` other than `429`) waits as the previous item says.
  - **Reset on progress.** The step returns to 1 second only when a
    connection delivers a record the feed had not received before. A
    connection that opens and ends without a new record, such as the hub's
    replay of records already received, does not reset it. The hub replays a
    session's records on each connection, so a wait delays records and never
    loses them. A launch whose capture session opens after the recorder
    started (the REST executor's `ah agent start`) is connected within the
    current wait: at its first request for a recorder that sees requests,
    and otherwise within the backoff's step, which is still seconds in the
    session's first minutes.
  - **Logging.** The first refusal or failure is logged at info, with the
    hub's answer (its HTTP status, or the connection error), whether the hub
    is failing or refusing, and the wait before the next attempt. A stream
    that delivered new records and ended is logged at info with its
    reconnect wait, and one that ends again without news at debug. Each failure that differs from the one before is
    logged at info too, and the same failure again at debug. A new record
    starts this over, so the first failure after a working stream is logged
    at info.
  - **One TLS connector per process.** Every session event stream connects
    through one TLS connector, with the platform's root certificates loaded
    once per process. Loading them is costly: on macOS it asks `trustd` for
    the trust settings of every keychain certificate. Each connection still
    opens its own HTTP connection. A stream the hub answers `401` renews the
    stored session's credential, and every refresh request is sent with one
    HTTP client per process too.
- **One feed in the recorder** (`ah_tui::live_usage_feed`): every record, whatever
  its feed, passes through it before the live view, the recording and the daemon,
  and only what changes the ledger is passed on, so the hub's replay after a
  reconnect, or a request two feeds saw, is written once. The headless passthrough
  recorder (the REST executor's) runs the same feed, with the same three inputs,
  and sends what it passes on to the recording and the session's event sink (the
  daemon or the REST task manager); it has no live view. The live viewer exists
  only while the agent runs: a record that arrives after the agent exited reaches
  the recording and the daemon, not a live view. The live view logs each usage record it
  counts at info. A gap marker is logged at info only when it is the session's
  first (its figures turn partial), and each later one at debug, so markers that
  keep arriving with no new record cannot flood the log.
- **Transcript fallback**: the recorder's Claude Code session watcher reads each
  `assistant` entry's `requestId` and `message.usage` (a sidechain entry or a
  sub-agent transcript is `subagent`, any other `main`). A transcript record waits
  10 seconds for a proxy's record of the same request and is dropped when one
  arrives; otherwise it is passed on with `source: transcript`, so a session with a
  working proxy feed never carries transcript figures. Records still waiting when
  the session ends are passed on after the hub's last records (read until the feed
  is quiet for 1.5 seconds, at most 10; for 5 seconds while a feed that waits on
  the session's requests has delivered nothing yet, since such a feed may make
  its first ask only when the agent exits, and asks again 2 seconds after a
  refusal).
- **A cut stream** (`ah_llm_cost::live_usage::stream_usage`): an Anthropic stream
  with a `message_start` and no `message_delta` usage keeps `message_start`'s counts
  and takes as output the larger of its output count and ⌈characters / 4⌉ of the
  text, thinking and tool input it streamed (the tokenizers of LRC-REQ4 count
  the prompt on demand and are not used here); it is marked `estimated`.

<a id="lrc-req7"></a>

#### LRC-REQ7: The hub can keep the proxy's usage records in its database, off by default `[status:approved]`

Operator decision of 2026-12-01: "persistence should be optional and disabled
by default". It settles the open question of
`issues/2026-12-01-proxy-usage-records-are-lost-on-a-hub-restart-or-when-no-recorder-reads-them.org`
(a variant of its option 1).

**Outcome.** With the hub setting `llm-proxy.persist-usage` on
([Configuration.md § `[llm-proxy]` Section (server)](Configuration.md#llm-proxy-section-server)),
a usage record the hub has answered for is never lost: neither a hub
restart nor a session that no recorder reads loses it. With the setting off,
which is the default, nothing changes from [LRC-REQ1](#lrc-req1): a
restart loses the records no reader has taken, and the reader sees the loss as
a `seq` gap and marks its figures partial.

With the setting on:

- **Committed before the answer, all or nothing.** The hub writes the
  records of each post `POST /api/v1/llm-proxy/usage` as rows of its database
  (`llm_proxy_usage_records`) with one batched
  `INSERT … ON CONFLICT DO NOTHING` in one transaction, and answers only after
  that transaction commits. The answer covers every record of the post or
  none: the hub never answers `200` for a post part of which is not
  committed. A post it did not answer `200` is re-posted from the proxy's
  backlog, as today.
- **One row per request.** A row is unique on (organization, session,
  `requestId`) and keeps the proxy's `seq`, the capture session, the owner and
  the record as posted. A record whose row already exists is a re-post: it is
  answered `200` and counted in `accepted` (taken), and is neither stored nor
  forwarded again, as the in-memory de-duplication does today. The proxy drops
  a batch on any final `4xx`, so a duplicate is never refused.
- **The hub answers before the proxy gives up.** The hub gives the commit at
  most 5 seconds, half of the proxy's 10-second post limit, and answers `503`
  with `Retry-After` when it cannot commit within it (the write lock not taken
  in time, the database failing); it answers `429` with `Retry-After` when its
  writer is saturated and it does not try: at most four posts commit at once,
  since SQLite takes one writer at a time and a fifth would wait past the
  bound anyway. Both answers carry `Retry-After: 1`. Both are transient to the proxy,
  which keeps the items at the front of its backlog and posts them again. A
  busy hub never answers a final `4xx`, which would drop the batch. No commit
  the hub waits for outlasts the proxy's limit, so the proxy never re-posts a
  batch the hub is still committing.
- **A refused record has a stable code.** A record the hub refuses for what
  it is (a malformed item, as REST-Service/API.md lists) refuses its post with
  `400` and the code `llm_usage_item_invalid`, naming the item's index, in
  either mode. The proxy splits such a batch in halves and posts them again,
  to isolate the record and keep the others, and logs the code and message.
- **Notices are not rows.** A capture session's opening notice (an item
  without `record`) makes or refreshes the session's binding, which the hub
  already stores (LRC-REQ1, "A binding outlasts a hub restart"); it is not
  written as a usage row.
- **A retention bound.** A row is deleted `llm-proxy.usage-retention-days`
  days after it was written (default 30), by a sweep the hub runs at start
  and hourly. A session deleted through the API
  (`DELETE /api/v1/sessions/{id}`) takes its rows with it at once; the rows
  of a session that ends any other way, or that the hub holds no row for,
  go with the sweep. The in-memory bounds of LRC-REQ1 still bound the live
  channel; they no longer drop what is stored.
- **Readers resume from the rows.** After a restart the hub serves a session's
  stored rows on `GET /api/v1/sessions/{id}/events`, ordered by capture
  session and `seq`, before the live records, so the device recorder and the
  WebUI receive what the hub took before it restarted. Readers count each
  request id once, as they do for a replay today, so a resumed stream adds
  nothing twice. A record the proxy never delivered is still a `seq` gap.

The proxy side does not change in either mode: it posts, re-posts and numbers
records as LRC-REQ1 says. With the setting off, the `seq` gap is the only
trace of a record the hub lost.

A highly available hub needs the setting on. Its replicas hold no state outside
the database (FHA-REQ3 of
[Durable-Execution-State-and-HA.md](Durable-Execution-State-and-HA.md), "The
hub holds no state outside its database"), and FHA-M10's cross-replica fan-out
of usage records defers to this requirement, so an HA deployment turns
`llm-proxy.persist-usage` on.

**Rationale.** About six hub restarts on 2026-11-30 left the hub and the
WebUI with 12 of about 5,650 exchanges the proxy served in one hour: the hub
kept the records only in memory (`ProxyUsageBus`), and a record became durable
only when a device recorder read it. Persistence costs a database write per
post, so a hub whose sessions all have recorders can leave it off.

**Observation.** The hub's integration test posts records with the setting on,
restarts the hub between the post and the read, and reads every record back
on the session's event stream; the same test with the setting off reads a
`seq` gap marker instead.

<a id="lrc-req8"></a>

#### LRC-REQ8: A session's local capture directory is on disk and bounded `[status:approved]`

Proposed 2026-12-09 (milestone M2h of the status-row plan) from issue
`2026-12-09-the-local-request-capture-keeps-two-full-copies-of-every-request-body-in-tmp-and-fills-a-hosts-ram`
(superseded by `5659ebf3528a`);
the operator decided the open choices on 2026-12-10 ("The specific values are
good default. Everything could be configurable").

The local capture wrapper (`llm-api-proxy raw-tls-mitm-launch`, which every
`ah` launch with transparent capture runs) writes a directory per session.
It used to be `$TMPDIR/agent-harbor/request-capture/<agent>/<session>/`, with
two full copies of every request body: `plaintext/<seq>.request.body` (and
the response), which the launcher asks for in every session without a
third-party grant, and `requests.jsonl`, whose `body` is the whole request,
which `--agent` turned on in every session. A request repeats the
conversation so far, so each copy grows with the square of the
conversation: on 2026-12-09 arch held 17 GB of them in its RAM-backed `/tmp`
for 36 sessions, one directory 4.1 GB (2.1 GB in each copy, 15,728 requests
of up to 2.1 MB), and on 2026-12-10 the per-user `/tmp` quota was exhausted
twice, so writes failed with `EDQUOT` and sessions got `502`s. LRC-REQ7 does
not cover it: it governs the hub's database, not this directory.

What reads the bodies:

- `plaintext/` is read by the recorder's fallback
  (`ah_tui::record`, `llm_request_events_from_capture_artifacts`), which
  rebuilds a session's `LlmRequest` events when none of its live events
  reached the recording, and by the SAC-M8 agent matrix for the requests
  `requests.jsonl` does not record (Amp's thread socket, Cursor CLI's
  Connect RPC turns).
- `requests.jsonl` bodies are read by
  `capture-agent-request-fixtures from-log`, which a developer runs by hand
  to refresh the `agent-requests/` corpus
  ([Agent-Request-Fixtures.md](Agent-Request-Fixtures.md)), and by the
  SAC-M8 agent matrix (`just test-agent-config-e2e`,
  [Shared-Agent-Configuration](Shared-Agent-Configuration/README.md)), which
  launches each agent recorded, with fixtures asked for, and checks the
  requests it sent.
- The context breakdown (LRC-REQ4) keeps the last `main` body in memory and
  reads neither.

The requirement:

- **On disk.** The root is the user's cache directory:
  `$XDG_CACHE_HOME/agent-harbor/request-capture` (default
  `~/.cache/agent-harbor/request-capture`) on Linux and the other Unix
  systems, `~/Library/Caches/agent-harbor/request-capture` on macOS, and
  `%TEMP%\agent-harbor\request-capture` on Windows, whose temporary
  directory is on disk. Never a RAM-backed `/tmp`. Not under Agent Harbor's
  state roots: a sandboxed agent cannot see those, and the agent reads the
  launch's CA copy from this directory. `llm-proxy.capture-dir` moves the
  root (`ah` exports it as `AH_REQUEST_CAPTURE_ROOT` at startup, so the
  launcher, the recorder and the daemon find a session's directory in the
  same place); `AH_REQUEST_CAPTURE_OUT_DIR` still names one launch's
  directory outright. The directories keep their `0700` and the files their
  `0600`.
- **No request bodies in `requests.jsonl` unless fixtures are asked for.**
  Each line of an ordinary session is the metadata record a granted session
  writes (wire, tool count, the body's length and SHA-256, the time; no
  body). Each inference request gets one line, a turn of a Responses
  WebSocket (its `response.create`, Codex's `generate: false` warm-up
  excepted) as well as an HTTP request. `llm-proxy.request-fixtures = true`, or `AH_REQUEST_FIXTURES=1` for
  one launch, makes the lines carry the whole request
  (`raw-tls-mitm-launch --request-fixtures`) and turns the per-request
  `plaintext/` writer on (`--plaintext-artifacts`); under a third-party grant that
  is refused like every raw-body sink.
- **No per-request files in an ordinary session.** The per-request
  `plaintext/` files (four per request) are written only when fixtures are
  asked for: an ordinary session writes a constant number of files whatever
  its length (the capture log, the request log, the CA copy and the ledgers).
  On 2026-12-10 about 190,000 such files, moved from `/tmp` to arch's
  `/home` by hand, exhausted its btrfs metadata and turned `/home`
  read-only, so moving the directory to disk must not move the file count
  with it. An ordinary session whose live events never reached the
  recording therefore has nothing for the fallback to rebuild them from; the
  recorder reports the loss.
- **Recovery bodies only while a reader may need them.** When the writer
  runs, an exchange's `plaintext/` files are removed once its events went to
  a connected recorder: the fallback reads them only for a session none of
  whose live events reached the recording. A session without a connected
  recorder keeps them, within the cap, for the fallback. A session with
  fixtures asked for keeps them too, within the cap, for the fixtures'
  readers (operator decision of 2026-12-13).
- **A cap per session.** The `plaintext/` bodies a session keeps, when the
  writer runs, are capped,
  2 GiB by default (`llm-proxy.capture-max-bytes`,
  `raw-tls-mitm-launch --capture-dir-max-bytes`). Past the cap the oldest
  exchanges are evicted first; each eviction is logged, as a line
  `{"outcome": "body_evicted", "seq": N, "bytes": B, "at_ms": T}` of
  `body-evictions.ndjson` beside `plaintext/` and in the wrapper's log. The
  fallback reports the requests it can no longer rebuild by `seq` and
  rebuilds the rest. The directory is measured each time another
  thirty-second of the cap has been written, so it exceeds the cap by at
  most that much plus the responses written since.
- **No delta or deduplicated storage.** A kept body is stored whole.
- **Retention.** A closed session's directory is removed 30 days after its
  last write (`llm-proxy.capture-retention-days`), by the next launch that
  opens a capture directory. A live session's directory is never removed:
  its launch holds it, and the sweep leaves a directory whose hold it cannot
  take over. On Unix the hold is a shared BSD lock on the directory. On
  Windows it is an open handle on the directory that does not share deletion,
  since the session's open files do not prevent their own deletion there. The
  sweep also leaves a directory written since it measured it: a launch writes
  into an old directory it takes up again before its proxy holds it. A launch
  whose hold a sweep refuses tries again for 5 seconds, and makes the directory
  again when the sweep removed it.
- **Only what a launch wrote.** A sweep looks at a directory only when it
  holds, directly in it, a file that only a launch writes: `captures.ndjson` in
  local mode; `remote-proxy-ca.pem`, `verified-proxy-ca.pem`,
  `relay-tunnels.jsonl` or `capture-session-request.json` in remote mode.
  Anything else under the root is neither counted nor removed. The root is
  still meant for captures alone.
- **One sweep at a time.** A sweep removes directories only while it holds a
  lock on `<root>/.sweep.lock`. A launch that finds the lock taken removes
  nothing and goes on.

The four `llm-proxy` keys apply only from the layers the operator controls
(the system and user configuration files, the environment and the command
line), as `persist-usage` does: a repository cannot move the directory, lift
the cap or turn request bodies on.

**Rationale.** Every launch paid for two copies of every body, in RAM on
hosts whose `/tmp` is a `tmpfs`, for a fallback that rarely runs and a
developer tool that runs by hand.

**Observation.** A launch's capture directory is under the cache directory;
an ordinary session of 10 requests and one of 60 leave the same number of
files, none of them in `plaintext/`, and no `body` in `requests.jsonl`; with
the plaintext writer on and no fixtures asked for, a session whose recorder
is connected leaves no `plaintext/` body; the same session with fixtures
asked for keeps its `plaintext/` bodies and every request body in
`requests.jsonl`, byte for byte; a session past its cap
keeps its newest bodies within the cap and logs the evicted ones; a closed
session's directory older than the retention period is gone after the next
launch.

<a id="lrc-req9"></a>

#### LRC-REQ9: The capture directories of a host are bounded in total `[status:proposed]`

The operator's decision of 2026-12-11: a configurable host-wide total cap on
request captures; when the total across all sessions exceeds it, the oldest
closed sessions' captures are evicted first, logged. ☐ Planned: milestone M2i
of the status-row plan.

LRC-REQ8 bounds one session (its recovery bodies at 2 GiB) and removes a
closed session's directory after 30 days. Many sessions can still add up: a
host that runs a hundred sessions with fixtures asked for could hold a hundred
times the per-session cap within the retention period.

- **A total cap.** The disk space of the capture directories under the root
  (`<root>/<agent>/<session>/`, LRC-REQ8) is capped in total,
  `llm-proxy.capture-total-max-bytes` (default 10 GiB; a design decision,
  reversible: room for several sessions at their per-session cap, and small
  beside a developer's disk), taken from the operator's layers like the other capture keys.
- **Who enforces it, and when.** Each launch that opens a capture directory,
  in local and in remote mode,
  after the retention sweep and before it creates its own directory, measures
  every session directory under the root. While the total is over the cap it
  removes whole closed sessions' directories, oldest last write first. Launches
  that start together remove no more than one of them would (LRC-REQ8's lock).
  A directory whose removal fails counts for what is left of it.
- **Live sessions are never evicted.** A session whose launch holds its
  directory (the hold of LRC-REQ8's retention) is skipped. When live
  sessions alone exceed the cap, nothing more is removed and the launch logs
  it. A live session's `plaintext/` stays bounded by its own cap; its request
  log, which holds whole bodies when fixtures are asked for, is not.
- **Nor is one that is starting.** The launcher creates the directory and
  writes into it before the proxy it starts takes the hold, so a directory
  written in the last 15 minutes is skipped too, held or not. A session closed
  that recently is evicted by a later launch; until then the total can stay
  over the cap by its size.
- **Logged.** Each eviction is logged with the directory, its size, its last
  write and the totals before and after.

**Rationale.** The per-session cap and the retention period bound each
session, not the host; the disk a host gives captures should be one number the
operator sets.

**Observation.** With a small total cap and several closed sessions, the next
launch removes the oldest closed sessions until the total is within the cap,
logs each removal, and leaves a live session in place even when it alone
exceeds the cap. A directory another launch has just created, which no proxy
holds yet, is left in place too.

<a id="lrc-req2"></a>

#### LRC-REQ2: The session cost counts every request once, across resets

(Operator, 2026-11-04.) A session's cost is the sum over its usage records of
each request's API-equivalent cost and of its plan cost
([Plan cost](Credentials-Management.md#mas-plan-cost)), kept as two figures. It
includes the main conversation, subagents, compaction calls and auxiliary
calls (titles, summaries), from the session's start, across compactions,
`/clear`, agent crashes and restarts, and never decreases. A conversation
resumed from an earlier session (`--resume`) also has a lineage total: the sum
over the chain of sessions it continues. It never reads the agent's own
counter. _Why_: Claude Code's ledger resets on `/clear` and restores on
`--resume` only from `cost-state` transcript entries, and Codex's totals
inherit a fork's parent; the proxy sees every request. _Observed_: a replayed
session with a `/clear` and a resume reports one monotone total equal to the
sum of its requests.

**Spending rate** (operator, 2026-11-05). A session's
spending rate, in each of the two figures, is the cost it incurred in a
trailing window of wall-clock time divided by the window, in dollars per hour.
The window is at most 5 minutes: 5 by default, settable down to 1
(`tui.status-bar.cost-rate-window`), so the rate tracks what the session is
doing now. Each request's cost is spread evenly over the time its response
streamed (from the first usage event to the final one), so a long response
raises the rate while it runs instead of as one spike when it completes, and a
short window does not swing with every completion. Idle time counts: an idle
session's rate falls to zero one window after its last response. A session
younger than the window divides by its age, with a floor of one minute. The
rate history is kept in 1-minute buckets over the session's life, for the
[cost popup](Session-Viewer-Status-Bar.md#cost-popup).

**As implemented (M5 of the status-row campaign, 2026-11-10).**
`ah_llm_cost::session_cost` builds the ledger from the session's
`UsageLedger` (each provider request once, LRC-REQ1):

- **API-equivalent cost** of a request: the provider's own dollars when its
  usage reports them (OpenRouter's `usage.cost`), verbatim; otherwise the
  price table times the usage with every multiplier of
  [Pricing parity](#pricing-parity). A request without usage, or of a model
  the table does not price, is unpriced: counted apart, in no figure.
- **Real cost**: a request served on an API key costs its API-equivalent
  cost ([Plan cost](Credentials-Management.md#mas-plan-cost)). The record says
  which it was by its window headers: a response served on a subscription
  plan carries the plan's windows (`anthropic-ratelimit-unified-*`,
  `x-codex-*`, or `ah-omitted-headers` in place of those a record gave up,
  LRC-REQ1), one served on an API key does not, so a proxy's record
  without them is an API key's. A transcript record carries no headers and
  cannot tell. A request served on a subscription plan costs its plan cost,
  from its account's estimate for its model class and speed mode (operator
  decision of 2026-11-23, M6b: `request_cost_with_plan` with the estimates of
  the plan-worth listing, `SessionCost::from_ledger_with_plans`); the real
  figure is then an estimate, marked `≈$`
  ([Segments](Session-Viewer-Status-Bar.md#segments)). A plan request whose
  series has no estimate (its account has no priced plan, or the listing has
  no row for its model class or mode, as a Claude plan's fast mode before it
  has observations) and a transcript
  request have no real cost; the real figure then uses their API-equivalent
  cost and is marked approximate (`~$`), which wins over `≈$`.
- **Basis counts** (`SessionCost::by_basis`, the usage summary's
  `cost.byBasis`): `apiKey`, `planEstimate` (a plan request with its plan
  cost), `planWithoutEstimate` (a plan request without one) and `unknown` (a
  transcript request). The hub's usage summary prices with the
  organization's plan-worth listing as the viewer does, so the two agree for
  the same records and the same listing.
- **Never decreasing**: the total is the sum over the de-duplicated records,
  so a `/clear`, a crash, a restart or a `--resume` inside the session,
  a replayed feed and a retried request change nothing. One correction can
  lower it: a record that replaces an estimated one (a cut stream's,
  LRC-REQ1) by the exact one.
- **Lineage total**: the chain is found by the agent's own session id.
  Claude Code keeps its session id on `--resume <id>` and `--continue`
  (a new one only with `--fork-session`) and reports it, with its running
  total, to its status line on every update; `ah agent status-line` forwards
  both to the recorder. Codex names its thread in its rollout's
  `session_meta` (`payload.id`, which `codex resume <id>` keeps), OpenCode
  its session in its session file or store row (`ses_…`, which
  `opencode --session <id>` keeps); the recorder reports the id of every
  session header its watcher reads (Claude Code, Codex, OpenCode, Goose,
  Gemini, Copilot, AntiGravity; a sub-agent's or forked thread's header,
  and an OpenCode session with a `parentID`, is not the session's) and Qwen
  Code's `sessionId`. Each
  becomes the session's `agent_session_report` event
  (`SessionAgentSessionReportEvent`, appended to the `SessionEvent` union),
  stamped with whether the launch resumed a conversation (`--resume`, `-r`,
  `--continue`, `-c`, `codex resume`, `codex exec resume`, OpenCode's
  `--continue`, `-c`, `--session` and `-s`). The viewer
  (`ah_tui::lineage`) searches the local daemon's durable session events for
  the earlier sessions that reported one of the session's native ids,
  follows the native ids those reported in turn (a `/clear` starts a new
  one), at most 16 sessions, each once, and sums their own `llm_usage`
  records. Every view resolves it: the live recorder and `ah session view`
  when the agent reports a new native id, the post-record viewer and the
  `.ahr` replay viewer from the recording's reports (its own session named by
  its usage records). An earlier session found without records (recorded
  before usage records existed), or a resumed launch for which no earlier
  session is found (another machine's, or a bare `.ahr` away from its
  daemon), makes the lineage partial; a session that was not resumed and
  continues nothing has none. Grok and the agents the recorder runs without
  a session watcher report no native id yet
  (issues/2026-11-10-grok-and-unwatched-agents-report-no-native-session-id-for-the-lineage-total.org).
  A continued Codex rollout or OpenCode session predates the launch, so the
  recorder's watcher reads it only under rule 4's exception for a session
  the launch's own arguments continue
  ([AHR-Event-Fusion.md § Native Session Ownership Invariant](AHR-Event-Fusion.md#native-session-ownership-invariant),
  rule 4, approved 2026-11-11). When the arguments name it
  (`codex resume <uuid>`, `codex exec resume <uuid>`,
  `opencode --session <id>` / `-s <id>` / `--session=<id>`), the recorder
  reports that id when the launch starts, with `source: launch-arguments`
  (`SessionAgentSessionReportEvent::source`; the others are `status-line`
  and `session-file`), stamped resumed. A launch that continues "the most
  recent session" (`codex resume --last`, `codex exec resume --last`,
  `opencode --continue` / `-c`) names no id in its arguments: the recorder
  names the session before spawn, as the agent picks it, from the sessions
  its native home held before the launch (none on a tie). Both kinds are
  then followed from their state at launch once the agent writes to them,
  so only the turns of this launch are ingested, and the followed session's
  header reports its id with `source: session-file`, stamped resumed. That
  is the only report of a `--last` / `--continue` launch, and it is made
  only once the named session is written to after the launch started: when
  the recorder's pick is not the session the agent continues (Codex also
  filters by account and model provider, which the recorder does not read),
  nothing is reported unless another process continues the named session
  during the recording, the trade-off rule 4 states. For an explicit id, it repeats the launch's report of
  the same id and is not recorded again.
- **The agent's own total** (Claude Code's `cost.total_cost_usd`, from the same
  report) is shown in the cost popup as the cross-check, never as a figure.
- **Spending rate**: a request's span is from its response's first usage
  event to its completion. The proxy that streams the response stamps the
  first chunk that opens a usage object (Anthropic `message_start`; OpenAI's
  `"usage":null` in `response.created` is none). The record already sent
  cannot say when that was: it carries only the send (`startedAtMs`) and the
  completion, and a viewer receives it once, at completion. A record
  without the time (a transcript's, a Codex WebSocket turn, a producer or a
  path that does not carry it) spreads from its send; one without a send
  time is a point at its completion. The session's start is when the live
  view attached its usage feed, else its first request. The window is
  clamped to 1 to 5 minutes. Neither wire that carries the time may change
  a shipped layout:
  - `SessionLlmUsageEvent` shipped in fleet pin 48a07b0ca (its 13-field SSZ
    layout is the `LlmUsage` line of the SSZ golden), so its layout is frozen
    ([Session-Events.md § Wire compatibility of the SSZ union](Session-Events.md#wire-compatibility-of-the-ssz-union),
    rule 2). The time is `firstUsageAtMs`, a key of the record's JSON form
    only, left out of its SSZ encoding: a reader of an older build ignores
    the key, and SSZ bytes are the pinned build's. It reaches the viewer
    wherever the record travels as JSON (the remote proxy's post, the hub's
    stream, a recording's events) or in process. It is not served as an
    event of its own: an older REST client ends its event stream at an event
    type it does not know
    (issues/2026-11-08-an-older-rest-client-ends-its-session-event-stream-on-the-new-agent-cache-report-event.org),
    and one would come with every request.
  - A runner's task-manager connection (its events to its daemon, and a
    REST-owned runner's to the REST executor's direct socket; SSZ): the
    runner sends a carrier, `SessionEvent::LlmUsageTiming` (request id,
    time; appended to the union), in a `SessionEventSeq` frame numbered 0
    just before the record. A reader of this build folds it into the record,
    which it stores and serves with `firstUsageAtMs`, and never stores,
    uploads or numbers the carrier itself. A reader that predates it drops a
    frame numbered 0 unread (the daemon's de-duplication), so it consumes no
    number and leaves no gap in the hub upload; a runner that predates it
    sends none, and its records spread from their send
    ([Daemon-Hot-Upgrades.md § Daemon Recording Aggregator](Daemon-Hot-Upgrades.md#daemon-recording-aggregator),
    "As implemented (M5)").
  - The local capture's notification socket: the recorder resolves
    `llm-api-proxy` apart from itself (`AH_LLM_API_PROXY_BIN`,
    `LLM_API_PROXY`, `PATH`), so the two may be different builds, and the
    shipped `LlmApiCall` layout is kept. The capture sends the time in a
    frame of its own (`LlmUsageTiming`, appended to the socket's union)
    before the call, and only to a recorder that declared it reads it
    (`AH_NOTIFICATION_USAGE_TIMING`, the notification endpoints it reads),
    because a recorder that predates the frame ends its connection on it. An
    older recorder nested in a newer one and reading its socket is not
    guarded
    (issues/2026-11-11-an-older-nested-recorder-loses-its-captured-llm-requests-to-a-newer-enclosing-recorders-usage-timing-frames.org).
- **Reading a recording**: a viewer counts each record in O(1) and builds
  the context breakdown and this ledger once per frame that reads them after
  a change, never once per record.

<a id="lrc-req3"></a>

#### LRC-REQ3: Context occupancy is the last main request

(Operator, 2026-11-04.) A session's context occupancy is its last `main`
request's `input + cache_read + cache_write + output` tokens over the context
window of the model that served it (the `[1m]` variants' 1M window included;
per-model windows from the model catalog, 200K when unknown). Subagent,
compaction and auxiliary requests do not change it; after a compaction it is
the size of the first request that follows. It replaces the sum of per-turn
`TurnComplete` counts, which over-counts across turns and, for Anthropic,
omits the cached prompt. _Observed_: a fixture where the turn sum and the last
request differ shows the last request.

**As implemented (M3 of the status-row campaign, 2026-11-09).**
`ah_llm_cost::occupancy` reads it off the session's `UsageLedger`:

- **The last main request** is the `main` record with the latest
  `completedAtMs` (ties: the one seen later) that reported usage; a main
  request whose response reported none (an error) does not replace it.
- **The size** is every input token, cached, written or not, plus the output
  (`UsageBreakdown::prompt` + `output`), in whole percent of the window,
  rounded, at most 100.
- **The window** is the price table's `context_window` column (filled for
  every Anthropic row from the provider's "Context window sizes by model",
  retrieved 2026-11-09), the price table being the model catalog the code
  has; a model id ending in `[1m]` has 1M; any other model 200K. The
  record's own `contextWindowTokens` (LRC-REQ1, "The effective context
  window") comes first when present, so a request that asked for the 1M
  window by a beta header on a 200K model is measured against 1M; the
  table is the fallback for a record without it
  (issues/2026-11-09-the-usage-record-does-not-say-when-a-request-ran-with-a-1m-context-window.org).
- **Compactions** are listed with the occupancy of the main request that
  completed last before each and first after it.

<a id="lrc-req4"></a>

#### LRC-REQ4: The context breakdown is computed on demand where the plaintext is

(Operator, 2026-11-05; approved by the operator on 2026-11-11.) The operator
decided that the breakdown is **not an event**, that its primary content is
**which files are still in the context, with their line ranges**, and that its
counts come from **real tokenizers run offline** (never a provider endpoint).
The endpoint, the format and the error cases below were delegated to the
specification.

When the viewer asks for it (the operator clicks `N% ctx` or opens the Agent
Activity view's `F2` sidebar), the component that holds the plaintext of the
session's last `main` request computes the **context breakdown** of that
request and answers it. The answer is a summary: token counts, labels, file
paths and line ranges. It never carries request or response text. It is
requested, computed and answered per ask, never per request, and it is never
carried on the session's event streams or written to a recording.

**Which request.** The last `main` request that completed with provider-reported
usage, the request whose figure `N% ctx` shows (LRC-REQ3). Its usage record
is the one the viewer already holds, so the answer names it by `requestId` and
the viewer can check that it describes the figure it shows. A `main` request
still in flight is not the subject; the holder keeps its body aside until its
usage completes.

**What it contains** (the wire form is
[REST API § Context Breakdown](REST-Service/API.md#context-breakdown)):

- **Parts.** A partition of the request's prompt into `system` (the system
  prompt), `tools` (tool definitions), `memory` (memory files such as
  `CLAUDE.md` and `AGENTS.md`, and the other reminders an agent injects with
  them) and `messages` (everything else the conversation carries, including
  tool results and attachments). Each part has its token count. The four sum
  exactly to the provider-reported prompt tokens of that request
  (`UsageBreakdown::prompt`: uncached, cache-read and cache-write input);
  the request's output tokens are reported beside them.
- **Tool sets.** The `tools` part divided by source: one `built-in` set (every
  tool whose name carries no server prefix) and one set per MCP server, named
  from the tool names by the agent's convention (Claude Code:
  `mcp__<server>__<tool>`, the convention the extractor of each other agent
  records beside its fixtures). A tool name no convention recognises is
  `built-in`. Each set has its token count and its number of tools.
- **Files still in context, with line ranges.** The primary content. Each file
  whose content is still present in the request, with the line ranges present
  (`src/foo.rs 1-200, 410-460`) and the tokens that content takes, as defined
  under [File attribution](#lrc-req4-files) below.
- **Other contributors.** The largest tool results and attachments, each named
  by its tool (or media type) and its turn number and never by its content,
  at most 10; and the tokens of the tool results that no extractor attributes
  to a file (`otherToolResults`).
- **Cache.** The cached, 5-minute-written, 1-hour-written and uncached shares
  from the request's usage; the cache lifetime in use and the **time remaining**
  until its expiry as the holder predicts it at the moment of the answer, from
  the cache observation of
  [Implementation status (EP14)](#implementation-status-ep14), as a duration
  (the holder does not see the viewer's clock; the answer also carries the
  holder's own clock for the viewer to correct for the answer's age); and the
  API-equivalent cost, in micro-dollars from the price table, of the next
  request of the same size if the cache went cold (the whole cacheable
  prefix rewritten at the write rate of the tier in use). The cost is absent,
  never 0, when the model is unpriced.
- **Compactions.** Not in the answer. The viewer derives them from the usage
  records whose role is `compaction` (the occupancy before and after each,
  `ah_llm_cost::compactions`), as it already does.

<a id="lrc-req4-files"></a>

**File attribution.** A per-agent extractor reads only what the latest
`main` request still contains, so content the agent dropped by compaction,
context editing or truncation is not listed. A tool result an agent replaced
with a placeholder no longer holds the file's content and attributes nothing.
The extractor pairs each tool call with its result (Anthropic `tool_use` and
`tool_result` blocks by `tool_use_id`; OpenAI Responses `function_call` and
`function_call_output` items by `call_id`) and attributes the call's tokens
(the call's input where it carries content, plus its result) to the file or
files the call concerns. The ranges are one-based, inclusive and merged where
they touch or overlap; the tokens of a file are the sum over its calls still
present, so a file read twice counts twice, since both reads occupy the
context. The recognised forms, each pinned by captured fixtures of the agent's
current version:

| Agent       | Recognised, with the ranges taken from                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ----------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Claude Code | `Read` (the line numbers its result prints, which are exact even when the result was cut at the tool's limits; the call's `offset` and `limit` only when the result prints none); `Edit`, `MultiEdit` and `NotebookEdit` (the numbered snippet the result prints); `Write` (the whole file, lines 1 to the content's last line); `Grep` (the `path:line` matches; `files_with_matches` output lists the file without ranges) and `Glob` (the paths, no ranges); `@`-mentioned files and the `Read` results Claude Code injects as reminders for them; memory files (`CLAUDE.md` and the files it imports) |
| Codex       | shell reads: `cat F`, `sed -n 'A,Bp' F`, `head -n N F`, `nl -ba F` with a `sed -n` filter, and `tail -n N F` (its range is unknown, so none is listed); `rg -n` and `grep -n` output; `apply_patch` (each file the patch names, no range, its tokens those of the patch and its result); `AGENTS.md` instructions. A command line is parsed with shell word-splitting, not a regular expression over the line; one it cannot parse is not attributed                                                                                                                                                      |
| OpenCode    | `read` (the numbered lines of its result, else its `offset` and `limit`), `edit`, `write`, `patch`, `grep` and `glob`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Any other   | none: its tool results are `otherToolResults`, and `@`-mentioned and memory files only where the agent injects them in a shape an extractor knows                                                                                                                                                                                                                                                                                                                                                                                                                                                         |

A tool result whose shape no extractor knows falls into `otherToolResults`.
Attachments (images and documents) are listed among the largest items by media
type and turn, since they have no path. A path is shown as the agent gave it,
absolute or relative, and is cut at 1024 bytes. The answer lists at most 200
files (the largest by tokens; the rest are summed in `filesOmitted`) and at
most 64 ranges per file (the rest are marked `rangesTruncated`).

**Counting.** Tokens are counted **offline, inside Agent Harbor's own software**
(operator, 2026-11-11, correcting the first decision of that day): no provider
endpoint is ever called to count tokens, whatever the credential in hand, and
no tokenizer data is fetched at run time. The tokenizer data is vendored or
fetched by the build (a Nix fixed-output fetch with a pinned hash, or a crate
that embeds it), never from the network while counting. By model family:

| Family                                                                       | Tokenizer                                                                                                                                                                    | Answer marked                                                                                                                                    |
| ---------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| OpenAI models with a published tiktoken encoding                             | tiktoken, locally: `o200k_base` or `cl100k_base` as tiktoken's model table names for the model                                                                               | exact for the tokenizer's own tokens (still reconciled to the provider's total)                                                                  |
| Gemini models                                                                | none bundled, by operator decision (2026-11-11): Gemini 2.0 and 2.5 share the Gemma 3 tokenizer, distributed under the Gemma Terms of Use, and nothing from Gemma is bundled | scaled estimate (see the next paragraph), so `estimated`, reason `no_tokenizer`                                                                  |
| Claude models                                                                | the best offline tokenizer available, the legacy Claude BPE vocabulary                                                                                                       | always `estimated`: Anthropic publishes no tokenizer for current Claude models, so the per-part counts are **proportional estimates, not exact** |
| Any other model, or a model of a family above with no tokenizer in the build | the scaled estimate: the text's characters divided by 4, rounded up                                                                                                          | `estimated`                                                                                                                                      |

Counting is the same for every family in one respect: a fragment (the system
prompt, the tool definitions, a file's content) is tokenized as text, framing
tokens ignored, and the sizes are then **reconciled to the provider-reported
prompt tokens of that request** (below), so for Claude and Gemini the
provider's total is exact and each part is the tokenizer's share of it, a
proportion, not a count. The answer says so: `counting.estimated` is `true` and
each part and file is marked `estimated` whenever the family's tokenizer is
not the provider's own. A count is never `exact` for a Claude model.

**Tokenizer sources** (verified 2026-11-11; the build pins each by version or
revision and hash, and a change of source or license is a spec change):

| Tokenizer                            | Source and version                                                                                                                                                                                                                                                                                                                                                 | License                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| tiktoken `o200k_base`, `cl100k_base` | the `tiktoken-rs` crate 0.12.1 (crates.io, `Cargo.lock` checksum `2aeff724…4cfa`), which carries the encodings of OpenAI's `tiktoken` compiled in (its `assets/*.tiktoken` are `include_str!`ed, so nothing is fetched)                                                                                                                                            | `tiktoken-rs` MIT (crates.io metadata); OpenAI `tiktoken` MIT, Copyright 2022 OpenAI, S. Jain (its `LICENSE`). Both compatible with bundling                                                                                                                                                                                                             |
| Legacy Claude BPE                    | `@anthropic-ai/tokenizer` 0.0.4 (npm, archive SHA-256 `197ba0ae…768f`), the `claude.json` vocabulary of `anthropics/anthropic-tokenizer-typescript`, vendored in `crates/ah-llm-cost/data/tokenizers/claude-legacy-bpe/` (file SHA-256 `58dad83d…62ad`) with its licence beside it; no fetch step exists, at build time or at run time                             | MIT, Copyright 2023 Anthropic, PBC (its `LICENSE` file; the package's `package.json` names `Apache-2.0` for it, and both are compatible with bundling). Its README states that "as of the Claude 3 models, this algorithm is no longer accurate, but can be used as a very rough approximation", which is why Claude's counts are proportional estimates |
| Counting libraries                   | `tiktoken-rs` 0.12.1 (direct dependency of `llm-api-proxy`) reads the OpenAI encodings and, through its `CoreBPE`, the legacy Claude vocabulary (NFKC-normalised first, as the npm package does); `rustc-hash` 2 supplies its map type. The counting code uses no `tokenizers` crate (the build holds one through `fastembed`, see the paragraph after this table) | MIT (`tiktoken-rs`), MIT (`rustc-hash`: MIT or Apache-2.0)                                                                                                                                                                                                                                                                                               |

A family whose tokenizer cannot be bundled under a compatible license falls
back to the scaled estimate and is marked so. **Gemini** falls back by operator
decision (2026-11-11): Google's Gemma 3 technical
report (arXiv 2503.19786) states that Gemma 3 uses the Gemini 2.0 tokenizer, and
the `google-genai` SDK's local tokenizer maps the Gemini 2.0 and 2.5 models to
the Gemma 3 tokenizer (`gemma_pytorch` revision `33b652c4`). That tokenizer is
distributed under Google's Gemma Terms of Use, which define "Distribution" of
Gemma and Model Derivatives and incorporate a prohibited-use policy, and the
operator chose not to bundle it. The tokenizer data directory
(`crates/ah-llm-cost/data/tokenizers/`) is a closed set: it holds its
`THIRD-PARTY.md` note and only the files the note's sections name (`file`,
`license-files`), each bundled tokenizer pinned by version or hash, so no
unlisted file, Gemma's or another's, enters it under any name. Neither
`ah-llm-cost` nor `llm-api-proxy` declares a SentencePiece reader
(`sentencepiece`, `tokenizers`) or a Gemma dependency in its manifest.
`tokenizer_data_tests` fails the build on an unlisted file, a Gemma or
SentencePiece file name, or such a dependency; every
Gemini model is counted by the scaled estimate, reconciled to the provider's
total and marked `estimated`. The build contains a SentencePiece-capable reader
through `ah-semantic-index`: `llm-api-proxy` reaches it via `ah-server` and
`ah-rest-server`, and it reaches `fastembed` and `tokenizers`, which depend on
`spm_precompiled`. That crate is a generic SentencePiece normalizer (Apache-2.0),
not Gemma tokenizer data; no Gemma tokenizer file is bundled, and the tokenizer
verification above checks the bundled data. Operator decision (2026-11-13): the transitive reader stays in the build,
through `fastembed` and `ah-semantic-index`, and the restriction of 2026-11-11
covers only shipping Gemma tokenizer data. The gate checks the counting crates'
data and manifests, as stated above; the transitive reader is not a counting
path and is not a Gemma tokenizer.
A model of a family above with no entry in tiktoken's model table (an OpenAI
model newer than the pinned crate) is estimated, with the reason
`unsupported_model`.

A computation counts the five whole-request fragments (the whole prompt,
system, tools, memory, messages), then each tool set, then every file and
other contributor; tokenizing is local and bounded only by the body's size
(16 MiB), and the whole computation stops at 30 seconds, after which any
fragment not yet counted is estimated from the counted fragment that contains
it and marked `estimated` with the reason `budget`. Counting makes no network
call and is not a session request: it yields no usage record, is not priced
into the session's cost and is not captured.

**Reconciliation.** The counted sizes of the four parts are scaled by one factor,
the provider's prompt tokens divided by the sum of the counts, and rounded by the
largest-remainder method so the parts sum to the provider's total exactly.
The tool sets, files and other contributors use the same factor, rounded
independently and clamped so that those inside a part never total more than the
part. The factor is reported (`scale`) so a count far from the provider's
is visible, and the provider's total is always the authority.

**Where it is computed, and what is held.** The plaintext lives at the proxy
that serves the request: the remote proxy for a remote-relay session (the
device never sees it) and the local capture wrapper (`llm-api-proxy`, the
process that runs the MITM) for a local-MITM session. The recorder and the
daemon are not holders: they ask the wrapper's owner-only channel. Only that component computes. It keeps, per live capture
session, in memory only, the body of the
latest completed `main` request and of the `main` request in flight: at most two
bodies of at most 16 MiB each per session, at most 256 MiB per proxy (the least
recently used session's bodies are evicted first), dropped when the capture
session ends and after 2 hours without a request. A request over the cap is not
held. Nothing derived from a body is persisted: not the body, not the
summary, not a file list, not to a recording, the hub's store, a log or a
metric. The computed answer is cached in memory per `(session, requestId)`
with the body and dropped with it; the cache-state and cost fields are
recomputed at each answer, since they depend on the time. Only the summary
leaves the component.

**Carrier and authorization.** A normal request and response, not an event:
`GET /api/v1/sessions/{id}/context-breakdown`. The hub (for a session served by
a remote proxy) or the local daemon (for a local-MITM session) forwards the
viewer's request to the place that holds the body, under the same owner rules
as the session's usage records (LRC-REQ1): a session the hub has a row for
answers its launcher on record, and a session with no row the owner its
records are bound to; anyone else gets `404`, as for the records. The proxy
holds no inbound channel from the hub: it long-polls the hub for pending
requests and answers them, with its service token ([REST API § Remote LLM
Proxy](REST-Service/API.md#remote-llm-proxy)). The hub does not store the
answer or log it.

**Implementation.**

- Local carrier: the capture wrapper serves an owner-only Unix socket at the path
  derived from the capture session id (`ah-context-channel`), the daemon's
  endpoint and the recorder's viewer ask it directly, and a wrapper that is gone
  answers `body_unavailable` with the reason `session_ended`.
- Hub carrier: the hub holds a bounded queue of asks per capture session; the
  proxy's long poll (`GET /api/v1/llm-proxy/context-requests`, at most 30 s)
  takes them and answers on `POST /api/v1/llm-proxy/context-requests/{id}`.
  Identical asks of one session are joined into one. An ask waits 60 s. A
  proxy is polling while one of its long polls waits, and for 45 s after its
  last poll ended (on its own or because the proxy went away); a hub with no
  proxy polling answers `503` at once. The 45 s is the hub's
  `context_poller_fresh` setting, which tests shorten.
- Limits: 4 outstanding asks per owner and 256 per organisation answer `429`;
  `refresh` is honoured once a minute per session, inside which the holder
  serves its cached answer.
- The `404` and `401` carry the problem `code` (`session_not_found`,
  `unauthorized`) like every other error of the endpoint.
- Counting: the tiktoken encoders count with `encode_ordinary` (special-token
  text in a prompt counts as text); an attached image is estimated from its
  declared dimensions; a total of zero counted characters yields `scale` 0.
- The window is decided where the request's headers are: the proxy puts the
  effective window on the usage record (`contextWindowTokens`), the breakdown
  reports it with `source` `record`.

**Cost.** An answer may take seconds, so the viewer shows a loading state and
the figures it already has (the occupancy, the cache shares and the
compactions, which come from the usage records) meanwhile; it asks again only
when the operator does, and a request completing while the popup is open marks
the figures stale rather than refreshing them.

**Errors** (REST API § Context Breakdown has the codes): the body is no longer
held (the capture session ended, or it was evicted, too large, or never
captured by this holder), the requested request is not the one held, the
holder is unreachable or times out, the caller is not the owner, too many
asks. A family with no tokenizer in the build is not an error: it is an
answer marked estimated.

_Why_: which files are in the context, and how much each takes, is what an
operator needs to decide what to drop or compact, and only the holder of the
plaintext can say. Computing it on demand keeps the per-request path free of
tokenizing and of a second record, and counting offline keeps the prompt's text
inside the holder. _Observed_: a captured Claude Code `Read`
with `offset` and `limit` yields exactly its line range; a file the agent has
since compacted away is not listed; a request that offers no tools has no
`tools` part; the parts of captured Claude Code and Codex requests sum to the
provider's prompt tokens; another user's request for the breakdown is
refused; no body, summary or path is in the recording or the hub's store.

### What can be trusted

| Source                                                                             | Gives                                                                                                                                                                                       | Use                                                                                                                                                                                                                                                                                                          |
| ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Provider `usage` per response, read by the proxy holding the plaintext             | Anthropic: uncached input, cache reads, 5-minute and 1-hour cache writes, output, server tool use, `service_tier`, `inference_geo`, `speed`. OpenAI: input, cached input, reasoning, output | **Ground truth** for tokens and billing. What was cached never has to be inferred: the response states what was read from and written to the cache. ChatGPT-plan traffic reports 0 cache writes; OpenAI bills no write premium, so cost is unaffected ([Prompt Caching](3rd-Party-Agents/Prompt-Caching.md)) |
| Provider-reported dollars                                                          | OpenRouter `usage.cost`; Codex's server-side thread estimates                                                                                                                               | Used verbatim as the API-equivalent cost where present. Anthropic and OpenAI return no dollar amount                                                                                                                                                                                                         |
| Price table × usage                                                                | API-equivalent cost                                                                                                                                                                         | Exact for API-key accounts, given the multipliers below                                                                                                                                                                                                                                                      |
| The agent's own counters (Claude Code `total_cost_usd`, Codex `total_token_usage`) | client-side totals                                                                                                                                                                          | A cross-check only (LRC-REQ2)                                                                                                                                                                                                                                                                                |
| Tokenizer counts (offline: tiktoken, legacy Claude BPE, the scaled estimate)       | sizes of prompt parts and files                                                                                                                                                             | Never billed; scaled to the provider's total (LRC-REQ4); a cut stream's output is estimated from characters (LRC-REQ1)                                                                                                                                                                                       |
| Agent transcripts                                                                  | provider usage per `requestId`                                                                                                                                                              | Trusted counts, incomplete; the fallback of LRC-REQ1                                                                                                                                                                                                                                                         |
| Window headers (`anthropic-ratelimit-unified-*`, `x-codex-*`)                      | per-account `used_percent`                                                                                                                                                                  | Ground truth for limits, per account, not per session ([Account-Limits-Dashboard.md](Account-Limits-Dashboard.md))                                                                                                                                                                                           |

### Pricing parity

The price table and `PriceTable::cost` apply every multiplier Claude Code's own
pricer applies (Claude Code 2.1.312), so the API-equivalent figure and the
agent's cross-check agree: 1-hour versus 5-minute cache-write rates, the
long-prompt tier above a prompt-size threshold, `inference_geo = "us"` at 1.1×,
fast-mode rates, and web-search requests per request. A row that cannot price a
request leaves it unpriced (absent, never 0), as above.

**As implemented (M5 of the status-row campaign, 2026-11-10).** Claude Code
2.1.312's pricer was read from its bundle (the cost function, its model
catalog's pricing tiers and its fast-mode table). `PriceTable::cost_with`
applies the same rules, the inputs read from the response's usage as the
record keeps it (`raw_provider_usage_json`: whole, or reduced to at least the
members read here, LRC-REQ1 "Records within the hub's bounds"):

- **Cache writes**: 1-hour writes (`cache_creation.ephemeral_1h_input_tokens`)
  at the 1-hour rate, the rest of `cache_creation_input_tokens` at the
  5-minute rate.
- **Long-prompt tier**: the row's `long_context` rates replace the base rates
  for the whole request when its prompt (uncached input, cache reads and
  writes) is more than `threshold_tokens` (Haiku 5.5: above 100,000).
- **`inference_geo = "us"`**: the provider block's
  `inference_geo_multipliers` (`us` 1.1) multiply every token rate, the
  long-context and fast ones included, not the web searches.
- **Fast mode** (`speed = "fast"`): the row's `fast` rates replace its base
  rates for the whole prompt, the cache multipliers on top. Opus 5.5, Opus 5
  and Opus 4.8 from the provider's "Fast mode pricing"; Opus 4.6 and 4.7
  ($30 / $150), which that page no longer lists, from Claude Code's own table.
  A fast request of a model without fast rates is priced at its standard
  rates, as Claude Code does.
- **Web search**: `server_tool_use.web_search_requests` times the provider
  block's `web_search_usd_per_request` ($0.01, "$10 per 1,000 searches").
- A stream's usage is merged with a later `null` keeping the earlier value
  (a `message_delta` does not erase `message_start`'s `inference_geo`), as
  Claude Code merges it. A `[1m]` model id is priced as its model.

## References

- `specs/Command-Execution-Tracing.md`
- `specs/AHR-Event-Fusion.md`
- `specs/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md`
- `crates/llm-api-proxy/src/mitm.rs`
- `crates/llm-api-proxy/src/notification_socket.rs`
- `crates/ah-command-trace-shim/`
- `crates/ah-tui/src/record.rs`
