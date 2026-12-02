# Credential Switching Shim

> **Status:** ◐ Partially implemented — proposed 2026-10-26; implementation
> started 2026-10-27 on the operator's instruction to implement the shim
> "following the measured per-agent strategy" (M1′ excluded, Amp out of
> scope). ✓ Phase 1: the strategy table as data, the protocol, the shim's
> native-login writer, both ends of the channel over a byte stream, and the
> switch coordinator in the remote proxy's runtime switching with M1 for
> OpenCode and Goose. ✓ Phase 2 (remote mode), 2026-10-28: the shim in the
> device relay `ah agent start` runs in the agent's place, its key on the
> relay's credential pipe, its authenticated link to the proxy, the plan
> per launch (the agent's version and how the launch delivers its login),
> and the real-agent verification. Remote-mode Goose sessions on a held
> ChatGPT login are switched by M1; remote-mode OpenCode stays substituted
> (M6), because the launch hands it its login in `OPENCODE_AUTH_CONTENT`,
> which OpenCode prefers to its file (Q4, measured). ✓ M1′ (remote mode),
> 2026-10-28, after the operator approved it ("Approve M1′",
> [Credential-Switching.md § Decisions](Credential-Switching.md#decisions)
> Q1): remote-mode Claude Code and grok sessions on held logins, on Linux,
> are switched by rewriting their placeholder login and answering the
> pending request with the measured `401` only after the shim's `switched`
> acknowledgement; checked with the real Claude Code 2.1.300 and grok
> 1.0.52 ([§ Implementation](#m1-implemented-2026-10-28-remote-mode)).
> ☐ Deferred: local mode, a switch without a pending request (Q5), and the
> placements of Q2 ([§ Implementation](#implementation)). _Serves:_
> [ACS-AREQ1](Credential-Switching.md#acs-areq1-the-proxy-touches-an-agents-auth-headers-only-where-that-agents-version-allows-it).
> Strategy per agent and version:
> [Credential-Switching.md § Selected strategy](Credential-Switching.md#selected-strategy),
> as data in `agent-credential-switching/strategy.toml`.

## Purpose

The shim makes a running agent switch accounts through the agent's own
login handling (methods M1, M1′, M2 and M4 of
[Credential-Switching.md § Methods](Credential-Switching.md#methods)), so the
proxy does not have to rewrite the agent's identity (M6). It is a small
Agent Harbor process that runs beside the agent, can write the agent's
native login files, and takes orders only from the proxy that serves the
session, over a channel of its own.

## Components

```text
          agent process ──HTTPS_PROXY──▶ relay / local proxy ──▶ proxy (switch decision)
               ▲                                                     │
   native login file                                                 │ switch order
               │                                                     ▼
          credential shim ◀══════════ shim channel (per session) ════╛
```

- **The shim** is started by `ah agent start` with the agent, in the same
  sandbox and with the same user and session home, before the agent. It owns
  no credential of its own: it writes what the proxy sends and reports what
  it wrote. It exits with the agent. In remote mode it is a task of the
  device relay ([§ Remote-mode link](#remote-mode-link)), the process
  `ah agent start` runs in the agent's place, which starts the agent and
  ends with it.
- **The shim channel** carries the protocol below between the shim and the
  proxy side of the session. In remote mode it is a connection of the
  relay's own to the proxy host, on the TLS trust and device credential the
  relay already uses for the capture session
  ([LLM-Request-Capture.md § Remote-mode launch](../LLM-Request-Capture.md#remote-mode-launch-device-relay)),
  upgraded to the shim protocol ([§ Remote-mode link](#remote-mode-link)).
  The design proposed a Unix socket in the session's private runtime
  directory between the shim and the relay; with the shim inside the relay
  that socket has no ends to join, and it would protect nothing: the agent
  runs as the same user, so a `0700` directory does not keep it out. The
  in-process channel leaves the agent nothing to connect to. (Local mode,
  where the proxy is a separate process, would need such a socket; it is
  deferred, [§ Implementation](#implementation).) Every message carries the
  capture session id and a per-session key handed to both ends at launch; a
  message for another session or without the key is refused and logged.
- **The switch coordinator** is the part of the proxy's runtime switching
  ([Remote-LLM-Proxy-Account-Selection.md](../Remote-LLM-Proxy-Account-Selection.md))
  that, instead of substituting the credential, orders the shim and then
  answers the pending request as the agent's strategy says.

## Protocol

One JSON object per line. The proxy sends:

```json
{
  "type": "switch",
  "session": "<capture session id>",
  "key": "<the session's shim key>",
  "generation": 7,
  "account": "<account id>",
  "method": "native-file",
  "files": [
    {
      "path": ".local/share/opencode/auth.json",
      "mode": "0600",
      "merge": "entries",
      "document": { "openai": { "...": "..." } }
    }
  ],
  "deadline_ms": 2000
}
```

and the shim answers with `{"type": "switched", "session", "generation",
"written": [{"path", "sha256"}]}` once every file is in place, or
`{"type": "failed", "session", "generation", "reason"}`. `generation`
increases with every order on the channel; the shim refuses an order that is
not newer than the newest it applied (`stale_generation`), so a delayed order
never undoes a newer switch. A channel's orders are applied one at a time,
each finished before the next is read, and a new channel of the session is
opened only after the old one has ended
([§ Remote-mode link](#remote-mode-link)), so no order of an old channel is
still being written when a newer channel's first order arrives. `path` is relative to the agent's configuration
root the launch chose (the session home, `CODEX_HOME`, `GROK_HOME`,
`GOOSE_PATH_ROOT`); the shim refuses an absolute path, a `.` or `..`
component, and a path with a symbolic link among its existing directories
(`path_escapes_root`, wherever the link points: the agent can re-point a
link in its own home at any time). Every step is relative to a handle on the
root and opens each directory without following a link, and the path is
walked that way again when the file is written, so a link swapped in after
the check fails the write instead of redirecting it. The root is never the
user's real home (the passwd entry's, which a redirected `HOME` does not
change) or a directory containing it, nor inside one of that home's own agent
login directories (`.claude`, `.grok`, `.codex`, `.gemini`, `.config/goose`,
`.config/opencode`, `.local/share/opencode`): the shim refuses to start on
one.
`mode` applies to a file that does not exist yet; an existing file keeps its
own. `merge` is `replace` (the default: the document is the whole file) or
`entries` (the document's top-level entries replace the file's entries of
those names, and the others are kept). `lock`, when present, names the
agent's lock file beside the login file (a plain name in the same
directory, grok's `auth.json.lock`): the shim holds it with an exclusive
`flock` while it merges and replaces the file, waiting up to 1.5 s for the
agent to release it, and merges an `entries` file again under the lock (the
agent may have rewritten it since the order was checked); a lock that is
not a plain name or not a regular file is refused before anything is
written. A shim that predates `lock` refuses such an order (`bad_message`),
so it is substituted. `reason` starts with a stable code
(`wrong_session`, `bad_key`, `stale_generation`, `unsupported_method`,
`no_files`, `several_files`, `invalid_path`, `path_escapes_root`, `not_a_regular_file`,
`invalid_mode`, `not_an_object`, `io`, `bad_message`) and names paths only.
Every check runs before any file is written or any directory created, so a
refused order changes nothing. An order names exactly one file, because one
rename is the only write that is atomic: a shim refuses an order with more
than one (`several_files`), so a failure can never leave a login half
replaced. A login that spans several files needs a protocol that stages and
publishes them as one generation before any writer sends such an order.

## Sequence

For a pending request R of session S that has to move from account A to
account B (A is limited, or A is **unhealthy** under decision Q95: a
provider `401` that persisted or that a second channel confirmed; a single
`401` moves nothing and needs no shim order, the proxy detours that one
request,
[Remote-LLM-Proxy-Account-Selection.md § Account health](../Remote-LLM-Proxy-Account-Selection.md#account-health)):

1. The coordinator selects B (the selection policy is unchanged), builds B's
   native login document in the agent's format, and sends `switch`.
2. It holds R until `switched` arrives or the deadline passes. Anti-halting
   keeps the agent waiting meanwhile.
3. By the agent's strategy:
   - **M1**: it answers R with the agent's retryable status (`529` for Claude
     Code's API shape, `503` otherwise), no `Retry-After`.
   - **M1′** (approved 2026-10-28,
     [Credential-Switching.md § Decisions](Credential-Switching.md#decisions)
     Q1): it answers R with `401` in the provider's error shape, and only
     after `switched`. A `401` while the agent's file still holds A makes
     Claude Code and grok refresh A's login, spending A's rotating refresh
     token, so on `failed` or a passed deadline M1′ never sends the `401`
     (step 5). The bodies are the ones the measurements faulted with:
     Anthropic's `{"type": "error", "error": {"type":
"authentication_error", "message": "OAuth token has expired."}}` for
     Claude Code, `{"error": {"message": "Your authentication token has
expired.", "type": "invalid_request_error", "code": "token_expired"}}`
     for grok.
   - Another request of S pending on A when the session moved (grok sends a
     title request beside its turn) is answered the same way (M1's
     retryable status or M1′'s `401`) without a second order, once the
     first order is acknowledged (event `switch_answered`): a second write
     would replace the token the agent may be re-reading.
   - **M2**: it serves R itself with B's credential (M6 for this one request);
     the next turn carries B.
4. It checks the retry (or the next turn's first request): when it carries
   B's credential the switch is **adopted**; when it still carries A's, it
   serves that request by substitution, records `switch_not_adopted` with the
   agent and version, and stops using the shim strategy for that version
   until it is measured again. Only requests the agent sent are checked,
   never the proxy's own replay of an earlier one. Claude Code's and grok's
   placeholders name no account, so B's credential there is the fresh
   placeholder token the order wrote (it carries a random `jti`). After M1′
   only the retry of a request the `401` answered is judged, recognised by
   the measurement probe's key (the model, the number of messages and the
   last one): grok 1.0.52 re-reads its login on a `401` to its turn, but
   sends the next title request with the old token after a `401` to its
   title request (observed with the real grok), so another request says
   nothing about the switch. A `401` the agent does not retry leaves the
   switch undecided, the session substituted, and the version not demoted.
5. On `failed` or the deadline, it serves R by substitution and records the
   reason.

Codex's M4 (an `app-server` `account/login/start` between turns) applies only
to a launch that embeds Codex through `app-server`, where the shim is the
embedding client's login call rather than a file writer. No Agent Harbor
launch embeds Codex that way today; until one does, Codex is M6.

## Writing a native login

- The document is the agent's own format, as its own login writes it, and the
  writer is the one the held-login placeholders already use
  (`ah_credentials::held_placeholder::PlaceholderDescriptor::native_login`):
  one place knows each agent's format.
- A file is replaced by writing a sibling temporary file with the target's
  mode and renaming it over the target, so the agent never reads a partial
  file. Entries the shim does not own in a shared file (another provider in
  OpenCode's `auth.json`, another scope in grok's `auth.json`) are kept.
- Where the agent locks its login file (grok's `auth.json.lock`, Amp's OAuth
  lock), the shim takes the lock the agent takes, with the agent's own lock
  protocol, before it writes. Implemented for grok: grok 1.0.52 holds a
  blocking `flock` on `auth.json.lock` (the strings "auth lock: acquired via
  blocking flock" and `xai-grok-login/src/manager/lock/flock_wait.rs` in its
  binary), and the order names that lock ([§ Protocol](#protocol), `lock`).
  Claude Code's `.credentials.json` is replaced by entry (`claudeAiOauth`),
  so an MCP server's login it keeps in the same file stays.
- The shim never deletes a login file and never writes outside the agent's
  configuration root.

## Remote mode

In remote mode the device never holds a real credential
([Remote-LLM-Proxy-Placeholder-Logins.md](../Remote-LLM-Proxy-Placeholder-Logins.md)).
The coordinator's document is then **B's placeholder login**: the same
non-secret shape, carrying B's non-secret identity (the ChatGPT account id,
the claude.ai account and organization ids the agent reads) and a fresh
placeholder token. The agent then describes account B in its own requests,
and the proxy injects B's real token for B's placeholder exactly as it
injects A's for A's today, without rewriting any field the agent produced.
That is the substitution ACS-AREQ1 removes: today the proxy replaces
`ChatGPT-Account-ID` on every Codex request because the placeholder names one
account for the whole session.

## Remote-mode link

The shim's channel in remote mode
(`llm_api_proxy::remote::shim_link`, `relay::ShimLink`):

1. **When a launch runs a shim.** `ah agent start` decides before it starts
   the relay (`plan_credential_shim`): the agent's measured strategy at the
   version it reports (`--version`, asked only of an agent with a
   native-login plan), for the way the launch delivers its login
   (`StrategyTable::lookup_for_delivery`), must write a native login; the
   shim must have a writer for the agent's login
   (`placeholder_switch_files`: OpenCode's and Goose's ChatGPT logins,
   Claude Code's claude.ai and grok's OIDC login); the agent's
   configuration root must be one the launch made (Goose's session-scoped
   `GOOSE_PATH_ROOT`, grok's session-scoped `GROK_HOME`, Claude Code's
   secure-storage directory); the relay must run where the shim may
   ([§ Sandboxes](#sandboxes)); and an M1′ plan runs on Linux only. Any
   other launch runs no shim, logs why (`strategy_substitution`,
   `login_in_environment`, `unmeasured_version`, `unknown_version`,
   `no_placeholder_login`, `no_native_login_writer`,
   `no_configuration_root`, `sandbox_placement_unsupported`,
   `windows_placement_unsupported`,
   `credential_error_platform_unsupported`), and its
   switches are substituted. A remote-mode OpenCode launch is
   `login_in_environment`: it is handed its placeholder in
   `OPENCODE_AUTH_CONTENT` (G5), which OpenCode prefers to a rewritten
   `auth.json` (Q4, measured), so an M1 order would spend a `503` on a
   switch it cannot see.
2. **The key.** `ah agent start` generates the session's key and puts it on
   the credential pipe the relay drains for the device token
   (`credential_shim_key`, beside `capture_session_id` and `token`), never in
   an argument, an environment variable or a file. The relay's options name
   the root, its layout (`home`, `goose-path-root`, `grok-home` or
   `claude-secure-storage`), the agent and its
   version (`--remote-proxy-credential-shim-*`).
3. **The link.** As it starts the agent, the relay opens a TLS
   connection to the proxy, trusting only the verified CA, and sends
   `POST /.well-known/agent-harbor/credential-shim` with its
   `Proxy-Authorization` (`Basic base64(capture_session_id:token)`),
   `Connection: Upgrade`, `Upgrade: agent-harbor-credential-shim/1` and the
   body `{"agent", "version", "root", "key"}`. The proxy authenticates it as
   every request (the token, then the capture session bound to the device
   and token) and refuses, attaching nothing: another method (`405`), no
   upgrade (`400` `remote_proxy_shim_upgrade_required`), a malformed body
   (`400` `remote_proxy_shim_bad_request`), another agent than the
   session's (`400` `remote_proxy_shim_agent_mismatch`), and an agent version
   whose strategy writes no native login (`409`
   `remote_proxy_shim_not_needed`). Otherwise it answers
   `101 Switching Protocols`, attaches the connection as the session's shim
   channel and records `shim_attached` in the session's events. The agent
   does not wait for the link: a switch before it is attached is
   substituted. The proxy does not know how the launch delivers the login
   (it trusts the authenticated device's plan), so it refuses only by agent
   and version; the delivery check is `ah agent start`'s.
4. **The end.** When the agent exits, the relay ends the shim and its
   connection; the proxy detaches the channel (`shim_detached`, reason
   `link_closed`) and substitutes the session's switches from then on. The
   proxy also ends the link when the session is closed (a revoked device
   token, `session_closed`). A link that fails while the agent runs is
   opened again (backoff 1-30 s) with a fresh writer, since the proxy
   numbers each attached channel's orders from 1; a final refusal (a `4xx`
   other than `408`/`429`, or a CA mismatch) stops it, and the session is
   substituted. A newer link of the same session replaces the older one,
   whose end then detaches nothing.
5. **Guest relays** (devcontainer and VM guests, G11) have no shim link
   (`DeviceRelay::credential_shim_link` is `None` for them): the guest
   agent's login is inside the guest, where no shim of the host runs, so
   such sessions are substituted. Nothing a guest or an agent sends a relay
   reaches the link's path: a relay answers anything but `CONNECT` with
   `405`, forwards a `CONNECT` to the proxy only for a provider host with
   its own head, and a guest tunnelling to the proxy's own address reaches
   it without the device token, which the shim path refuses like every
   proxied request.

## Sandboxes

- **No sandbox** and **the Linux namespace sandbox** (the default
  `ah <agent>` launch on Linux): the relay runs with the agent, as the same
  user, in the same mount namespace, so the shim inside it sees and writes
  the agent's configuration root exactly as the agent does. A posture that
  makes the root read-only to the agent makes it read-only to the shim too:
  the order fails (`io`) and the request is substituted. The shim never
  needs access the agent does not have, so Q2's question (a shim with
  access the agent lacks) does not arise here.
- **Every other sandbox** (macOS Seatbelt, a Windows job object): no shim
  (`sandbox_placement_unsupported`), the session is substituted. Q2 stays
  open for these.
- **macOS without a sandbox**: M1 runs as on Linux, but M1′ is not planned
  (`credential_error_platform_unsupported`): every M1′ measurement ran on
  Linux, and on macOS Claude Code reads the Keychain item named after its
  secure-storage directory before the file (decision Q40 of
  [Remote-LLM-Proxy-Placeholder-Logins.md](../Remote-LLM-Proxy-Placeholder-Logins.md)),
  so the file the shim rewrites is not what it re-reads on the `401`.
  Claude Code and grok are substituted there.
- **A native Windows host without a sandbox** (remote-mode decision Q97 of
  [Remote-LLM-Proxy-Launch.md](../Remote-LLM-Proxy-Launch.md#-native-windows-devices-decision-q97)):
  no shim either (`windows_placement_unsupported`), the session is
  substituted, because Q2 is open for Windows as a whole.
- **Devcontainer and VM guests**: no shim (guest relays have no link),
  substituted.

## Failure handling

| Situation                                                                                                        | Behaviour                                                                                           |
| ---------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| No shim connected (an older launch, a launch path without it, a placement without one, the link refused or down) | Substitution (M6), as today                                                                         |
| `failed` or the deadline passes                                                                                  | Substitution for R; the reason is recorded                                                          |
| The retry still carries A                                                                                        | Substitution for that request; `switch_not_adopted`; the version falls back to M6 until re-measured |
| The agent refreshes A's login while the order is in flight                                                       | The proxy answers that refresh (it holds the login); the newer generation's file wins               |
| The agent exits                                                                                                  | The shim exits; the next launch is projected with the session's current account                     |

## Security

- Only the session's proxy side can order a write, and only inside the
  agent's configuration root; the channel key is per session and never
  written to the agent's environment.
- In remote mode the shim receives placeholders only, so a compromised agent
  sandbox learns no real credential through it.
- In local mode the shim writes the same credentials a local launch projects
  into the session home today, so it adds no new exposure.

## Verification

Each of these is an automated test (item 3 is also a unit test of the
shim's writer, `refused_orders_change_no_file`); the real-agent ones run in
the probe's hermetic setup
([Credential-Switching-Measurement.md](Credential-Switching-Measurement.md)),
gated by `AH_TEST_REQUIRE_REAL_AGENTS=1` inside an isolated network
namespace ([§ Implementation](#implementation), Phase 2 tests):

1. For each agent and version whose strategy is M1, M1′ or M2, a session
   switched by the coordinator through the shim presents B on the retry (or
   the next turn), the provider never sees a rewritten identity field, and
   the turn completes.
2. A session whose agent does not adopt the switch falls back to substitution
   for that request and records `switch_not_adopted`.
3. An order for another session, without the key, with an absolute path, or
   with a stale generation is refused and changes no file.
4. In remote mode no real credential is written on the device.

## Implementation

### Phase 1 (implemented 2026-10-27)

- **The strategy as data.** `agent-credential-switching/strategy.toml` is
  [Credential-Switching.md § Selected strategy](Credential-Switching.md#selected-strategy)
  as rows of agent, inclusive version range and the measured methods of the
  pending and the next turn. `ah_credentials::switch_strategy` embeds it;
  `StrategyTable::lookup(agent, version)` plans:
  - a measured M1 row: write the login, answer with the row's retryable
    status (OpenCode and Goose: `503`);
  - a measured M1′ row (Claude Code, grok): never the `401`, because
    [Credential-Switching.md Q1](Credential-Switching.md#open-questions) is
    open. The next decision rule applies: M2 with the pending request
    substituted where the next turn adopts the login (Claude Code), M6
    otherwise (grok). The plan type has no variant that sends a `401`
    (superseded on 2026-10-28 by the operator's approval of M1′:
    [§ M1′](#m1-implemented-2026-10-28-remote-mode));
  - M6 rows (Codex, Gemini CLI, agy, Cursor Agent, Amp), and any agent or
    version no row covers (or an unknown version): substitution.
- **The shim's writer and protocol** (`ah_credentials::switch_shim`):
  `NativeLoginWriter` applies orders as [§ Protocol](#protocol) and
  [§ Writing a native login](#writing-a-native-login) say (atomic replace
  with the target's mode, entries merge, session, key and generation checks,
  root containment); `serve_shim_channel` is the shim's end of the channel
  over any byte stream, `LineShimChannel` the proxy side's.
  `placeholder_switch_files` builds the files of an order from the account's
  placeholder, with the writers of
  [Remote-LLM-Proxy-Placeholder-Logins.md](../Remote-LLM-Proxy-Placeholder-Logins.md):
  OpenCode's `openai` entry of `.local/share/opencode/auth.json` (merged by
  entry) and Goose's `chatgpt_codex/tokens.json` under `.config/goose` or
  `GOOSE_PATH_ROOT/config` (replaced). Only these logins' native-file switch
  was measured; every other login has no order.
- **The coordinator** (`llm_api_proxy::remote::switch_coordinator`), called
  by the remote proxy's `ConnectionInjection` after each switch on the fault
  path ([Remote-LLM-Proxy-Account-Selection.md § Runtime switching and wait-out](../Remote-LLM-Proxy-Account-Selection.md#runtime-switching-and-wait-out);
  Q95 decides when, the coordinator how). With a shim attached to the
  session (`RemoteProxyServer::attach_credential_shim`) and an M1 plan, it
  orders the shim, waits up to 2 s, and answers the request with the
  measured retryable error and no `Retry-After` (`ReplayDecision::Answer`,
  event `switch_ordered`). The first later request of the session that
  carries `ChatGPT-Account-Id` is the adoption check: the new account's id
  logs `switch_adopted`; another logs `switch_not_adopted` with the agent
  version, which is substituted until the proxy restarts. Every other case
  substitutes and logs `switch_substituted` with its reason (`no_shim` is
  not logged): `strategy_substitution`, `switch_not_adopted_before`,
  `no_native_login`, `no_distinct_identity` (a placeholder without its own
  account id names every account alike, so adoption could not be seen),
  `next_turn` (M2), `shim_failed`, `shim_deadline`, `shim_channel_failed`,
  `shim_agent_mismatch`.
- **The merge gate.** `just check-agent-credential-switch-coverage` also
  fails when a pinned or recorded version lies in no row of the table, and
  when a row's methods differ from what the decision rules of
  [Credential-Switching.md § Decision rules](Credential-Switching.md#decision-rules)
  derive from that version's records, or its `retryable_status` from the
  status the version was faulted with. The embedded table itself refuses a
  `retryable_status` that is not `429` or `5xx`, so no row can make M1's
  answer a `401`.

Tests: `ah-credentials` `switch_strategy` and `switch_shim` (fake OpenCode
and Goose login stores in temporary homes: the atomic rewrite, the kept
mode, the kept entries, every refusal changing nothing (no directory
created either), a link anywhere in the path refused, a link swapped in
between the check and the write not followed, the real home never a root,
no secret in a log line, a `Debug` or an answer, the channel over a socket
pair);
`llm-api-proxy` `switch_coordinator` (M1 with a real shim over a socket
pair, adoption and non-adoption, Claude Code and grok never answered with
a `401` or a retryable error (replaced by the M1′ tests of 2026-10-28), the
substitution cases), injection.rs
`a_switched_session_with_a_shim_is_answered_by_m1_and_its_adoption_logged`,
mitm.rs `a_local_answer_is_passed_on_as_built`; the probe's
`scripts/test_probe_agent_credential_switch.py` for the gate.

### Phase 2 scope (as planned with phase 1)

What phase 1 left for phase 2; the next section says what was done and what
is deferred.

- **The shim process and its channel in `ah agent start`**: the private
  runtime directory's socket, the per-session key handed to both ends (never
  to the agent's environment), the shim started before the agent with the
  agent's version and configuration root.
- **Remote mode transport**: the device relay accepting the shim's socket
  and carrying orders and answers on its connection to the proxy host, which
  attaches the channel to the capture session and detaches it when the
  channel closes.
- **Local mode.** The device's own LLM API proxy (`proxy.rs`) serves an
  agent through a base URL and presents the account's headers itself; the
  agent's own login never reaches it, so it has no pending request a native
  login could change. A local launch whose agent presents its own login
  (`HTTPS_PROXY` routing) needs the coordinator in that path first.
- **OpenCode's login delivery.** A remote-mode OpenCode launch hands the
  placeholder in `OPENCODE_AUTH_CONTENT`, which OpenCode 1.19 reads in place
  of `auth.json`, so a rewritten `auth.json` is not read: such a session's
  M1 would be `switch_not_adopted`. M1 for OpenCode needs the launch to
  write the placeholder to `auth.json` instead (Q4).
- **Claude Code's M2**: its order needs the files that carry the account's
  identity besides `.credentials.json` (`oauthAccount` in `~/.claude.json`,
  from which `metadata.user_id` is built); until it has them Claude Code's
  M2 plan substitutes (`no_native_login`).
- **Switches without a pending request.** A session moved before a request
  is sent (`known_limited`, or an account Q95 holds unhealthy) has no faulted
  request to answer with the retryable error; it is substituted (Q5).
- **[§ Verification](#verification) 1-4**, with the real agent binaries.

### Phase 2 (implemented 2026-10-28, remote mode)

- **The plan per launch** (`ah agent start`, `remote_llm_proxy`):
  `plan_credential_shim` as [§ Remote-mode link](#remote-mode-link) 1 says;
  the strategy lookup takes the login's delivery
  (`switch_strategy::LoginDelivery`): a login in the environment is
  `StrategySelection::LoginInEnvironment`, substituted, so no retryable
  answer is spent on a switch the agent cannot see.
- **The key handoff and the shim in the relay**
  (`relay::create_credential_fifo_with_shim_key`, `relay::ShimLink::serve`,
  `raw-tls-mitm-launch --remote-proxy-credential-shim-*`); `launcher.json`
  records the shim's agent, version, layout and root, never the key.
- **The link** on the proxy (`server.rs`, `serve_credential_shim`), attached
  to and detached from the switch coordinator
  (`SwitchCoordinator::detach_channel` detaches only the channel it
  attached), with the `shim_attached` / `shim_detached` events.
- **The measurement for Q4**
  ([Credential-Switching-Measurement.md § Login delivered in the environment](Credential-Switching-Measurement.md#login-delivered-in-the-environment)).
- **Deferred:**
  - **Local mode.** This spec defines no coordination for it: the device's
    own proxy presents the account's headers itself and has no pending
    request a native login could change (the scope above); a local
    launch whose agent presents its own login needs the coordinator in that
    path first, and a socket between the shim and that proxy.
  - **Claude Code's M2 writer** (`oauthAccount` in `~/.claude.json`): Claude
    Code runs no shim (`no_native_login_writer`) and stays substituted.
    _Superseded by [§ M1′](#m1-implemented-2026-10-28-remote-mode)._
  - **M1′** (Credential-Switching.md Q1; _implemented 2026-10-28 after its
    approval, [§ M1′](#m1-implemented-2026-10-28-remote-mode)_), Amp (out
    of scope).
  - **Q3** (the not-adopted mark is still per proxy process), **Q5**
    (a switch before the request is sent is substituted), **Q2** for the
    sandboxes other than the Linux namespace sandbox.

Tests:

- `ah-credentials` `switch_strategy`:
  `a_login_in_the_environment_is_substituted`,
  `only_agents_with_a_native_login_plan_are_asked_their_version`.
- `llm-api-proxy` `tests/credential_shim_link.rs` (the real `serve-remote`,
  the real relay's link and shim, a Goose login store; Verification 1, 3
  and 4 over the link): the switch is ordered, answered `503`, the file
  rewritten (mode kept, a placeholder only) and adopted, and the shim
  detached when its link ends; an order with another key or for another
  session is refused, substituted, and changes no file; the link is refused
  for an unknown token, another device's session, another agent, an
  unmeasured version and a request without the upgrade; a guest relay has
  no link and cannot reach the path. Relay unit tests: the key on the
  credential pipe.
- `ah-cli` unit tests (`remote_llm_proxy::tests::credential_shim`): the plan
  per agent, version, delivery, root and placement, the macOS/Windows
  sandbox falling back to substitution.
- `ah-cli` `held_login_remote_launch_e2e`:
  `e2e_a_switched_goose_session_adopts_its_new_login_through_the_credential_shim`
  (the real `ah agent start` with a Goose stand-in reporting 1.50.1: the
  shim attached at the session's `GOOSE_PATH_ROOT`, the `503`, the retry on
  the new account, `switch_adopted`, `shim_detached` after the agent exits,
  the key in no argument, environment or file, no issued token on the
  device).
- Real agents (gated by `AH_TEST_REQUIRE_REAL_AGENTS=1`, inside
  `unshare -rn` with only `lo` up and an inner `unshare -U` mapping back to
  the caller's ids; isolated homes, vanilla settings; run 2026-10-28 with
  OpenCode 1.19.0 and grok 1.0.52):
  - Verification 1 and 4, `llm-api-proxy`
    `credential_shim_real_opencode.rs`
    `real_opencode_reading_its_auth_json_adopts_a_switch_written_by_the_shim`:
    OpenCode reading its `auth.json`, behind the real relay with the shim,
    retries the `503` on the account the shim wrote; the provider sees the
    new account id as OpenCode sent it; no issued token on the device.
  - Verification 2,
    `real_opencode_with_its_login_in_the_environment_does_not_adopt_and_is_substituted`:
    OpenCode handed `OPENCODE_AUTH_CONTENT` keeps the old account;
    `switch_not_adopted` with `agent_version 1.19.0`, the retry substituted,
    the turn completed.
  - `ah-cli` `e2e_real_opencode_remote_launch_is_switched_by_substitution_without_a_wasted_503`
    (the production remote launch: no shim, no `503`, the turn completed on
    the other account) and
    `e2e_real_grok_is_never_answered_with_m1_prime_on_a_switch` (no shim,
    no `401` or `503` to grok, the turn completed on the other account;
    replaced on 2026-10-28 by `e2e_real_grok_is_switched_by_m1_prime`).
  - Goose is not installed on the measuring host; its M1 path is covered by
    the stand-in and the fake login stores above.

### M1′ (implemented 2026-10-28, remote mode)

After the operator approved M1′ on 2026-10-28 ("Approve M1′",
[Credential-Switching.md § Decisions](Credential-Switching.md#decisions)
Q1):

- **The strategy.** `strategy.toml` names a `credential_status` (`401`) on
  the M1′ rows (Claude Code 2.1.140-2.1.300, grok 0.2.82-1.0.52) and on no
  other; the embedded table refuses a credential status on any row that does
  not select M1′, an M1′ row without one or with another than `401`, and a
  `401` as any row's `retryable_status`
  (`StrategyTableError::CredentialStatus`, `::Status`). The lookup plans
  `PendingTurnPlan::NativeFileCredentialError { status: 401 }` for those
  versions and substitution outside them. The coverage gate checks the
  row's credential status against the status the version's `401` records
  were faulted with, as it checks `retryable_status`.
- **The writers** (`switch_shim::placeholder_switch_login`): Claude Code's
  `claudeAiOauth` entry of `.credentials.json` in its secure-storage
  directory (layout `claude-secure-storage`, the directory
  `CLAUDE_SECURESTORAGE_CONFIG_DIR` names; merged by entry), and grok's
  `https://auth.x.ai::<client>` entry of `auth.json` in its session
  `GROK_HOME` (layout `grok-home`; merged by entry, under grok's `flock` on
  `auth.json.lock`). Both write B's placeholder, never a credential, with a
  fresh access token carrying a random `jti`: the token is the switch's
  identity (`SwitchIdentity::Bearer`), since neither placeholder names an
  account (Q27, Q40). `oauthAccount` in `~/.claude.json` is not written:
  the placeholder has no account identity to put there, and the measured
  switch rewrote `.credentials.json` alone (Claude Code re-read it on the
  `401` whatever `~/.claude.json` said).
- **The plan per launch** (`plan_credential_shim`): Claude Code and grok on
  a held login run a shim rooted at the directory the launch wrote their
  placeholder into, on Linux only (`credential_error_platform_unsupported`
  elsewhere, [§ Sandboxes](#sandboxes)).
- **The coordinator** (`switch_coordinator`): for an M1′ plan it orders the
  write, waits for `switched` for that very order (an answer to another
  generation is not one), and only then answers the request with the
  measured `401` (`credential_error_answer`; event `switch_ordered`, reason
  `native_file_credential_error`). Any other outcome substitutes the
  request (`shim_failed`, `shim_channel_failed`, `shim_deadline`) and sends
  no `401`. Orders of a session are serialized; another request switched to
  the same account while the order is pending is answered the same way
  without a second order (`switch_answered`). The adoption check judges the
  retry of each answered request ([§ Sequence](#sequence) step 4) as the
  agent sent it: the hook runs once per agent request
  (`UpstreamRequestHooks::observe_agent_request`), never on a replay.
  An acknowledgement answers only the switch it was given for: the pending
  switch is cleared before every new order, so once a later order replaced
  the file (even one the shim refused or did not answer in time) a switch
  back to the first account orders again, and its `401` waits for that new
  acknowledgement.
- **The shared secure-storage directory.** Claude Code sessions on the same
  placeholder share its secure-storage directory (Q43 of
  [Remote-LLM-Proxy-Placeholder-Logins.md](../Remote-LLM-Proxy-Placeholder-Logins.md)),
  so one session's switch rewrites the file another session's Claude Code
  reads. That does not move the other session to account B: every
  placeholder is served with its own session's account, so which
  placeholder an agent carries never decides the account it is sent on
  (Q94, Q95 and Q98 select per session). It could only mislead the adoption
  check, when another session's switch or a launch replaces the login
  between this session's order and its agent's re-read. The coordinator
  therefore remembers (as SHA-256 digests) the bearer tokens the session's
  agent presented before the order: a retry carrying one of them did not
  re-read its login (not adopted); a retry carrying the token the order
  wrote, or one the session never presented, re-read the file (adopted),
  so another writer never demotes a version.
- **Q95.** The `401` replaces the provider's answer to the faulted request
  inside the proxy (`ReplayDecision::Answer`); no hook that records health
  sees it, so it is never evidence about any account's health.
- **The agent's refresh.** Should the agent refresh after the `401` (it does
  not while the placeholder in the file is a year from expiry), the remote
  proxy's held-login refresh answers it for the session's current account,
  B (`auth_host`), with a placeholder; nothing reaches the provider.

Tests:

- `ah-credentials` `switch_strategy`:
  `claude_code_and_grok_get_m1_prime_only_in_their_measured_ranges`,
  `no_other_agent_is_planned_a_credential_error`,
  `only_an_m1_prime_row_may_carry_the_401`; `switch_shim`:
  `claude_m1_prime_rewrites_its_oauth_entry_atomically_and_keeps_the_rest`,
  `grok_m1_prime_rewrites_its_entry_under_groks_lock`,
  `the_shim_waits_for_groks_lock_and_merges_what_grok_wrote_under_it`,
  `a_lock_outside_the_files_directory_or_not_a_file_is_refused`,
  `m1_prime_logins_are_written_only_for_their_agent_and_layout`,
  `the_m1_prime_answer_has_the_measured_shape`,
  `retries_share_a_fingerprint_and_side_requests_do_not`.
- `llm-api-proxy` `switch_coordinator`:
  `claude_code_and_grok_are_switched_by_m1_prime_and_adopt_it`,
  `the_401_waits_for_the_shims_acknowledgement`,
  `without_the_acknowledgement_m1_prime_substitutes_and_sends_no_401`,
  `a_second_request_of_the_same_switch_is_answered_without_a_new_order`,
  `an_m1_prime_switch_is_judged_on_the_retry_of_the_answered_request`,
  `a_stale_acknowledgement_never_answers_a_later_switch`,
  `a_login_another_writer_put_in_the_file_is_no_evidence_against_adoption`,
  `unmeasured_claude_code_and_grok_versions_get_no_401`.
- `ah-cli` unit tests (`remote_llm_proxy::tests::credential_shim`):
  `claude_code_and_grok_run_a_shim_for_m1_prime_on_linux`,
  `m1_prime_is_substituted_off_linux_and_outside_the_measured_versions`.
- `ah-cli` `held_login_remote_launch_e2e` (the real `ah agent start`, the
  real relay, shim and `serve-remote`):
  `e2e_a_switched_claude_code_session_adopts_its_new_login_by_m1_prime` and
  `e2e_a_switched_grok_session_adopts_its_new_login_by_m1_prime` (stand-ins
  reporting 2.1.300 and 1.0.52 that read their login file before every
  attempt: the shim attached at the placeholder directory, the login
  rewritten, the `401` with the measured body, the retry on the new
  placeholder adopted and served on the other account, no health record,
  grok's refresh after the `401` answered by the proxy for the new account
  and never forwarded, no issued token on the device).
- Real agents (gated by `AH_TEST_REQUIRE_REAL_AGENTS=1`, inside
  `unshare -rn` with only `lo` up and an inner `unshare -U` mapping back to
  the caller's ids; every home and configuration variable the agent gets
  checked to be under the test's temporary directory before it starts;
  vanilla settings; the simulated provider only): run 2026-10-28 with
  grok 1.0.52 (`e2e_real_grok_is_switched_by_m1_prime`) and Claude Code
  2.1.300 (`e2e_real_claude_code_is_switched_by_m1_prime`): the turn's
  request met the limit, the agent got the `401`, retried the turn about a
  second later with the placeholder the shim wrote (`switch_adopted`) and
  completed it on the other account; no health record, nothing tunnelled
  around the proxy. The checks limit only the turn's request (it carries
  one of the agent's tool names): when grok's title request met the limit
  instead, grok did not re-read its login for it, which is what made the
  adoption check judge retries only.

## Open questions

- **Q1 (for the operator):** approve this design before implementation.
  _Answered 2026-10-27_: the operator asked for the shim to be implemented
  following the measured per-agent strategy, without M1′ (Credential-Switching.md
  Q1 stays open) and without Amp.
  _M1′ approved 2026-10-28_ (Credential-Switching.md Q1, "Approve M1′"):
  implemented for remote mode, [§ M1′](#m1-implemented-2026-10-28-remote-mode).
- **Q2:** where the shim runs inside the sandbox profiles that make the
  agent's home read-only to anything but the agent (the session home is
  writable by the agent's user today, so the shim as the same user can write
  it). _Partly settled by phase 2 for the Linux namespace sandbox_: the shim
  runs inside the relay, in the agent's own sandbox, with exactly the
  agent's access ([§ Sandboxes](#sandboxes)). Open for macOS Seatbelt and
  Windows, which run no shim.
- **Q3:** how long a `switch_not_adopted` version stays substituted. Phase 1
  keeps it for the proxy process's lifetime (in memory); a persisted mark
  until the version is measured again would survive restarts.
- **Q4 (for the operator):** OpenCode's placeholder in `auth.json` rather
  than `OPENCODE_AUTH_CONTENT` for remote-mode launches that have a shim
  (Phase 2), or OpenCode stays M6 in remote mode. _Measured 2026-10-27_
  ([Credential-Switching-Measurement.md § Login delivered in the environment](Credential-Switching-Measurement.md#login-delivered-in-the-environment)):
  OpenCode 1.19.0 prefers `OPENCODE_AUTH_CONTENT` to a rewritten
  `auth.json` for the whole session (every retry kept the old account; with
  the file alone the first retry carried the new one). Until the operator
  decides, a remote-mode OpenCode launch keeps `OPENCODE_AUTH_CONTENT` and
  runs no shim (`login_in_environment`, M6), so no `503` is spent; with the
  file delivery, the real-agent check shows M1 adopted on the first retry.
- **Q5:** whether a switch made before a request is sent (Q94's
  `known_limited`, Q95's unhealthy account) should order the shim too and
  answer that request with the retryable error, as on the fault path, or
  substitute it and leave the login to the next fault.
