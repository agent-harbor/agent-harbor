# Credential Switching Shim

> **Status:** ◐ Partially implemented — proposed 2026-10-26; implementation
> started 2026-10-27 on the operator's instruction to implement the shim
> "following the measured per-agent strategy" (M1′ excluded, Amp out of
> scope). ✓ Phase 1: the strategy table as data, the protocol, the shim's
> native-login writer, both ends of the channel over a byte stream, and the
> switch coordinator in the remote proxy's runtime switching with M1 for
> OpenCode and Goose. ☐ Phase 2: the shim process and its socket in
> `ah agent start`, the device relay carrying the channel, the launch
> changes M1 needs, and the real-agent verification
> ([§ Implementation](#implementation)). Until phase 2 no session has a
> shim, so every switch is still substituted (M6). _Serves:_
> [ACS-AREQ1](Credential-Switching.md#acs-areq1-rotation-does-not-depend-on-impersonating-a-closed-source-agent-where-its-measured-behaviour-allows).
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
  it wrote. It exits with the agent.
- **The shim channel** is a Unix socket in the session's private runtime
  directory (mode `0700`), created by `ah agent start`, accepted only by the
  proxy side of the session: the local proxy, or, in remote mode, the device
  relay, which forwards the session's orders from the proxy host on the
  connection it already holds for the capture session
  ([LLM-Request-Capture.md § Remote-mode launch](../LLM-Request-Capture.md#remote-mode-launch-device-relay)).
  Every message carries the capture session id and a per-session key handed
  to both ends at launch; a message for another session or without the key is
  refused and logged.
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
increases with every order of the session; the shim refuses an order that is
not newer than the newest it applied (`stale_generation`), so a delayed order
never undoes a newer switch. `path` is relative to the agent's configuration
root the launch chose (the session home, `CODEX_HOME`, `GROK_HOME`,
`GOOSE_PATH_ROOT`); the shim refuses an absolute path, a `.` or `..`
component, and a path with a symbolic link among its existing directories
(`path_escapes_root`, wherever the link points: the agent can re-point a
link in its own home at any time). Every step is relative to a handle on the
root and opens each directory without following a link, and the path is
walked that way again when the file is written, so a link swapped in after
the check fails the write instead of redirecting it. The root is never the
user's real home (the passwd entry's, which a redirected `HOME` does not
change) or a directory containing it: the shim refuses to start on one.
`mode` applies to a file that does not exist yet; an existing file keeps its
own. `merge` is `replace` (the default: the document is the whole file) or
`entries` (the document's top-level entries replace the file's entries of
those names, and the others are kept). `reason` starts with a stable code
(`wrong_session`, `bad_key`, `stale_generation`, `unsupported_method`,
`no_files`, `invalid_path`, `path_escapes_root`, `not_a_regular_file`,
`invalid_mode`, `not_an_object`, `io`, `bad_message`) and names paths only.
Every check runs before any file is written or any directory created, so a
refused order changes nothing.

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
   - **M1′**: it answers R with `401` in the provider's error shape, and
     only after `switched`. A `401` while the agent's file still holds A
     makes Claude Code and grok refresh A's login, spending A's rotating
     refresh token
     ([Credential-Switching.md Q1](Credential-Switching.md#open-questions)),
     so on `failed` or a passed deadline M1′ never sends the `401` (step 5).
   - **M2**: it serves R itself with B's credential (M6 for this one request);
     the next turn carries B.
4. It checks the retry (or the next turn's first request): when it carries
   B's credential the switch is **adopted**; when it still carries A's, it
   serves that request by substitution, records `switch_not_adopted` with the
   agent and version, and stops using the shim strategy for that version
   until it is measured again.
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
  protocol, before it writes.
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

## Failure handling

| Situation                                                     | Behaviour                                                                                           |
| ------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- |
| No shim connected (an older launch, a launch path without it) | Substitution (M6), as today                                                                         |
| `failed` or the deadline passes                               | Substitution for R; the reason is recorded                                                          |
| The retry still carries A                                     | Substitution for that request; `switch_not_adopted`; the version falls back to M6 until re-measured |
| The agent refreshes A's login while the order is in flight    | The proxy answers that refresh (it holds the login); the newer generation's file wins               |
| The agent exits                                               | The shim exits; the next launch is projected with the session's current account                     |

## Security

- Only the session's proxy side can order a write, and only inside the
  agent's configuration root; the channel key is per session and never
  written to the agent's environment.
- In remote mode the shim receives placeholders only, so a compromised agent
  sandbox learns no real credential through it.
- In local mode the shim writes the same credentials a local launch projects
  into the session home today, so it adds no new exposure.

## Verification

When phase 2 is implemented, each of these is an automated test with the
real agent binary (item 3 is already a unit test of the shim's writer,
`refused_orders_change_no_file`), in the probe's hermetic setup
([Credential-Switching-Measurement.md](Credential-Switching-Measurement.md)):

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
    otherwise (grok). The plan type has no variant that sends a `401`;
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
a `401` or a retryable error, the substitution cases), injection.rs
`a_switched_session_with_a_shim_is_answered_by_m1_and_its_adoption_logged`,
mitm.rs `a_local_answer_is_passed_on_as_built`; the probe's
`scripts/test_probe_agent_credential_switch.py` for the gate.

### Phase 2 (not implemented)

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

## Open questions

- **Q1 (for the operator):** approve this design before implementation.
  _Answered 2026-10-27_: the operator asked for the shim to be implemented
  following the measured per-agent strategy, without M1′ (Credential-Switching.md
  Q1 stays open) and without Amp.
- **Q2:** where the shim runs inside the sandbox profiles that make the
  agent's home read-only to anything but the agent (the session home is
  writable by the agent's user today, so the shim as the same user can write
  it).
- **Q3:** how long a `switch_not_adopted` version stays substituted. Phase 1
  keeps it for the proxy process's lifetime (in memory); a persisted mark
  until the version is measured again would survive restarts.
- **Q4:** OpenCode's placeholder in `auth.json` rather than
  `OPENCODE_AUTH_CONTENT` for remote-mode launches that have a shim
  (Phase 2), or OpenCode stays M6 in remote mode.
- **Q5:** whether a switch made before a request is sent (Q94's
  `known_limited`, Q95's unhealthy account) should order the shim too and
  answer that request with the retryable error, as on the fault path, or
  substitute it and leave the login to the next fault.
