# Credential Switching Shim

> **Status:** ☐ Proposed 2026-10-26 — a design only, awaiting the operator's
> approval; nothing of it is implemented. _Serves:_
> [ACS-AREQ1](Credential-Switching.md#acs-areq1-rotation-does-not-depend-on-impersonating-a-closed-source-agent-where-its-measured-behaviour-allows).
> Strategy per agent and version:
> [Credential-Switching.md § Selected strategy](Credential-Switching.md#selected-strategy).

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
  "generation": 7,
  "account": "<account id>",
  "method": "native-file",
  "files": [
    {
      "path": ".claude/.credentials.json",
      "mode": "0600",
      "document": { "claudeAiOauth": { "...": "..." } }
    }
  ],
  "deadline_ms": 2000
}
```

and the shim answers with `{"type": "switched", "session", "generation",
"written": [{"path", "sha256"}]}` once every file is in place, or
`{"type": "failed", "session", "generation", "reason"}`. `generation`
increases with every order of the session; the shim ignores an order older
than the newest it applied, so a delayed order never undoes a newer switch.
`path` is relative to the agent's configuration root the launch chose (the
session home, `CODEX_HOME`, `GROK_HOME`); the shim refuses an absolute path
or one that leaves that root.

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

When it is implemented, each of these is an automated test with the real agent
binary, in the probe's hermetic setup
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

## Open questions

- **Q1 (for the operator):** approve this design before implementation.
- **Q2:** where the shim runs inside the sandbox profiles that make the
  agent's home read-only to anything but the agent (the session home is
  writable by the agent's user today, so the shim as the same user can write
  it).
