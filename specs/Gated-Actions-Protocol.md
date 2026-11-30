---
title: Gated Actions Protocol
status: Draft
last_updated: 2026-12-01
---

# Gated Actions Protocol (GAP)

<!-- cspell:words idempotency idempotent unreachability elicit elicitation preflight sandboxed namespaced stdin bytecode canonicalization backchannel ciba httpapi examplectl -->

> **Status:** ☐ Proposed 2026-12-01. **approval: pending.** A vendor-neutral
> open standard, written in this repository so that it can be reviewed here and
> then moved to a neutral home (decision GP1). Agent Harbor's own gate is one
> host of it ([Agent Harbor as a host](#agent-harbor-as-a-host)), and the
> normative sections do not depend on Agent Harbor.
> Tracked in [2026-12-01-Gated-Actions-Protocol.milestones.org](../milestones/2026-12-01-Gated-Actions-Protocol.milestones.org).
> It follows from [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors),
> which gates tools that know nothing of a gate, by maps kept by the host.

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are used as in
[RFC 2119](https://www.rfc-editor.org/rfc/rfc2119) and
[RFC 8174](https://www.rfc-editor.org/rfc/rfc8174).

## Summary

Coding agents run command-line tools and MCP servers in a sandbox, and the
person or organization behind the agent wants a say before one of those tools
does something that cannot be undone: sends a message, spends money, deletes
data. Today each host that wants that say has to learn every tool from outside
(a map of HTTP routes, of command lines, of MCP tool names, as in
[Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors)),
and each tool is gated differently or not at all.

GAP is the contract that lets the **tool** meet the **host** half way, so the
industry can move to it gradually instead of one host rewriting everything.

**Its centre is dynamic gating**: a tool asks before an individual side effect,
the host may answer that the request is **held** until a person approves it on
demand, and the tool's caller later sends the identical request again and gets
the result, exactly once. Everything else in this document exists to make that
exchange possible and safe:

1. the **core exchange**: ask, and get `allow`, `deny` or `held`; for `held`, a
   proposal id, the identical re-send that collects the result, exactly-once
   replay and an idempotency key (the `428` semantics of the
   [drop-in gate](Department-SaaS-Connectors.md#drop-in-gated-executors));
2. a tool **discovers** that it runs under a gating host (one environment
   variable and a socket the sandbox hands it);
3. a tool **declares** its operations and their classes (`read`, `write`,
   `money`, `forbidden`), in an MCP tool annotation extension or in a CLI
   manifest, readable without running the tool;
4. a tool **never holds the credentials**: the host injects a placeholder it
   substitutes at the network edge, or performs the call itself; and a tool MAY
   **request a narrow, short-lived credential** from its host as part of the same
   exchange, which a host with a vendor able to mint one issues at once for an
   unattended capability, or after approval for a held one;
5. a tool **without a host runs as today**, unchanged;
6. hosts and tools are checked by a **conformance suite**, with a reference
   implementation.

A tool that adopts GAP needs no per-tool map in a host. A tool that does not
adopt it is still gated by the host's own maps, as before.

## Goals

- A small contract (one environment variable, one JSON endpoint, one
  declaration format) that a tool author can implement in a day.
- Safe by construction when the tool is wrong or hostile: a tool's declaration
  can only make a host stricter, and a tool that holds no credential cannot
  act outside the host.
- Works in a sandbox: no ambient network, no shared filesystem, no terminal, no
  human on the tool's side of the call.
- No behaviour change when no host is present.
- Reuses what exists: MCP tool annotations, HTTP status and header semantics,
  OAuth and OpenID Connect concepts for the decoupled approval.

## Non-Goals

- A policy language. Who may approve what, with which limits, is the host's
  business; GAP carries the facts a policy needs (operation, class, amount,
  arguments) and the answer.
- An authentication protocol for people. The host decides who approves and how.
- Replacing MCP elicitation, OAuth or any protocol cited in
  [Prior art](#prior-art). GAP composes with them.
- Sandboxing. A host that wants a boundary needs the tool's credentials to be
  absent from the sandbox ([Credentials the tool never holds](#credentials-the-tool-never-holds)).

## Terms

| Term          | Meaning                                                                                                                           |
| ------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| **tool**      | A command-line program or an MCP server that can cause side effects.                                                              |
| **host**      | The process that runs the tool's session and decides consent: an agent runner, a sandbox launcher, an MCP client, an egress gate. |
| **approver**  | The person or policy behind the host that decides a held operation. Not the tool and not the agent.                               |
| **operation** | A named kind of action a tool can perform (`example.refunds.create`), with a class.                                               |
| **class**     | `read`, `write`, `money` or `forbidden` ([Classes](#classes)).                                                                    |
| **call**      | One attempt to perform an operation with given arguments.                                                                         |
| **held**      | The host did not decide yet; the same call may be sent again later.                                                               |

## Prior art

GAP reuses these and says where each stops short. Versions are the ones read
for this draft.

| Prior art                                                                                                                                                                                                                                                        | What GAP takes from it                                                                                                                                                                             | Why it is not enough alone                                                                                                                                                                                         |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| [MCP tools](https://modelcontextprotocol.io/specification/2025-06-18/server/tools) and its [schema](https://modelcontextprotocol.io/specification/2025-06-18/schema): `ToolAnnotations` (`readOnlyHint`, `destructiveHint`, `idempotentHint`, `openWorldHint`)   | The vocabulary and the place: GAP's MCP binding reads the hints and adds a namespaced `_meta` member.                                                                                              | The hints are advisory ("clients MUST consider tool annotations to be untrusted unless they come from trusted servers"), carry no amount and no consent call, and a tool without annotations is not marked unsafe. |
| [MCP elicitation](https://modelcontextprotocol.io/specification/2025-06-18/client/elicitation) (and URL mode, added in [2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/changelog))                                                         | The three-way answer (accept, decline, cancel) and the rule that a person decides through the client; a host that is an MCP client may realize `held` as an elicitation to the approver.           | It is the server asking the _session's user_ for input, forbids sensitive data, has no hold, no idempotency and no exactly-once effect, and cannot be used when the approver is not the session's user.            |
| [OAuth 2.0 Step Up Authentication Challenge, RFC 9470](https://www.rfc-editor.org/rfc/rfc9470.html)                                                                                                                                                              | The shape "refuse with a machine-readable challenge, the client acts, retries the same request".                                                                                                   | It is about the strength and age of a user's authentication, not about one action's consent.                                                                                                                       |
| [OAuth 2.0 Rich Authorization Requests, RFC 9396](https://www.rfc-editor.org/rfc/rfc9396.html)                                                                                                                                                                   | The shape of a fine-grained action description (`type`, `actions`, `locations`, `identifier`), which GAP's `operation` and `arguments` follow.                                                     | It authorizes a token at an authorization server, not a call at run time by the party that holds no token.                                                                                                         |
| [OAuth 2.0 Token Exchange, RFC 8693](https://www.rfc-editor.org/rfc/rfc8693.html)                                                                                                                                                                                | The request vocabulary for a narrower credential: the resource it is for, the scope, and a short lifetime; "an exchanged token may be more narrowly scoped" than the one exchanged.                | It issues a token to a client that holds one; GAP's tool holds none, the decision may need a person, and the request is tied to one operation and its idempotency key.                                             |
| [OpenID Client-Initiated Backchannel Authentication, CIBA Core 1.0](https://openid.net/specs/openid-client-initiated-backchannel-authentication-core-1_0.html) and [OAuth 2.0 Device Authorization Grant, RFC 8628](https://www.rfc-editor.org/rfc/rfc8628.html) | Decoupled approval by a person on another device: an opaque request id, `interval`, `binding_message`, and the poll errors `authorization_pending`, `slow_down`, `expired_token`, `access_denied`. | They issue tokens; they have no notion of an operation, an amount or an exactly-once effect.                                                                                                                       |
| [428 Precondition Required, RFC 6585](https://www.rfc-editor.org/rfc/rfc6585.html)                                                                                                                                                                               | The status for "this request is held; resubmit it": a 4xx that clients do not retry, with a body that "SHOULD explain how to resubmit the request successfully".                                   | A status only; it names no protocol for the decision.                                                                                                                                                              |
| [The Idempotency-Key HTTP header field, draft-ietf-httpapi-idempotency-key-header-09](https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/)                                                                                               | The key, its semantics (same key and payload repeats the outcome; a different payload is `422`; a repeat while processing is `409`) and expiry.                                                    | An Internet-Draft, not yet an RFC, and about a vendor's API, not about a gate in front of it.                                                                                                                      |
| [git credential helpers](https://git-scm.com/docs/gitcredentials) (and the `SSH_AUTH_SOCK` agent convention)                                                                                                                                                     | Precedent that a tool finds a credential-holding or credential-performing agent through the environment, and never holds the secret.                                                               | They hold and hand out credentials; they decide no consent and have no classes.                                                                                                                                    |

## Discovery

A host that supports GAP sets these variables in the environment of every
process of the session it gates, and no others are needed:

| Variable                 | Meaning                                                                                                                             |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------- |
| `GATED_ACTIONS_ENDPOINT` | Where the host listens: `unix:<absolute path>` (preferred) or `http://127.0.0.1:<port>/`. Absent or empty means **no host**.        |
| `GATED_ACTIONS_TOKEN`    | Optional. A bearer token for the session, sent as `Authorization: Bearer`. A host that authenticates the peer another way omits it. |
| `GATED_ACTIONS_VERSIONS` | Optional. The versions the host supports, space-separated (`1`). A tool uses the highest it also supports.                          |

The token, when present, identifies the **session**, not the tool, and carries
no authority beyond asking the host: an agent that reads it learns nothing it
could not already do. A tool MUST NOT put the token in a command line, a log,
a file or a child process's argument list, and MUST NOT forward the variables
to a child process that is not itself a gated tool.

A tool opens one connection per call (HTTP/1.1, JSON bodies, UTF-8). A unix
socket in the sandbox's filesystem is the sandbox-friendly form: the sandbox
mounts one path, no network is opened, and a host MAY authenticate the peer by
the socket's credentials alone. `GET /gated-actions/v1` on the endpoint returns the
host's description:

```json
{
  "gap": "1",
  "host": { "name": "example-host", "version": "1.4.0" },
  "features": ["hold-wait", "perform", "inject", "mint"],
  "limits": { "max_arguments_bytes": 262144, "max_wait_seconds": 25 },
  "on_unreachable": "deny"
}
```

`features` lists what the host supports of the optional parts below. A tool
that needs a feature the host does not list falls back to the nearest
mandatory behaviour (a tool that wants `perform` and finds only `inject` asks
for `inject`) or refuses the operation; it never skips the consent call.

## The core exchange: hold, approve, resume

Before a tool performs a side effect it MUST ask the host. This exchange is the
core of GAP: the host can decide at once, or hold the request for a person to
approve **on demand**, and the exchange then resumes exactly once. A `read` operation
MAY skip the call when the host's description lists `read` as unconditional
(`"reads": "allow"`); otherwise it asks as for any operation.

`POST /gated-actions/v1/consent` with a JSON body:

```json
{
  "request_id": "6f1c0c9e-5b0d-4c5b-9c1e-2f0f6c3f7a10",
  "tool": { "name": "examplectl", "version": "2.3.0", "digest": "sha256:..." },
  "operation": "example.refunds.create",
  "class": "money",
  "arguments": { "amount": 4200, "currency": "usd", "charge": "ch_123" },
  "files": [{ "path": "$.receipt_path", "sha256": "..." }],
  "idempotency_key": "refund:ch_123:4200",
  "summary": "Refund $42.00 on charge ch_123",
  "wait_seconds": 10,
  "credential": {
    "resource": "charge:ch_123",
    "permissions": ["refunds:write"],
    "ttl_seconds": 300
  }
}
```

| Member               | Rule                                                                                                                                                                                                                                               |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `request_id`         | A fresh UUID per attempt; for logs and correlation only.                                                                                                                                                                                           |
| `operation`, `class` | The tool's declaration. The host re-derives both from its own knowledge and uses the stricter ([Trust](#trust-and-classification)).                                                                                                                |
| `arguments`          | The call's arguments as a JSON object, with `sensitive` paths replaced by `"<sensitive>"`, at most `max_arguments_bytes`. The host decides from these and shows these to the approver.                                                             |
| `files`              | The digests of files the call reads, so the call that is approved is the call that runs.                                                                                                                                                           |
| `idempotency_key`    | Required for `write` and `money` (the [Idempotency-Key](https://datatracker.ietf.org/doc/draft-ietf-httpapi-idempotency-key-header/) semantics). Stable across retries of the same call; chosen by the tool, or a hash of operation and arguments. |
| `summary`            | Optional one sentence by the tool. Never trusted for display.                                                                                                                                                                                      |
| `credential`         | Optional: a request for a narrow credential ([Credential requests](#credential-requests-optional)). Absent, the exchange decides consent only.                                                                                                     |
| `wait_seconds`       | Optional: how long the tool will wait for a decision before it accepts a `held` answer; the host MAY wait up to its own `max_wait_seconds` (the `Prefer: wait` idea of [RFC 7240](https://www.rfc-editor.org/rfc/rfc7240#section-4.3)).            |

The host answers with one of three decisions:

```json
{ "decision": "allow", "grant": "g_...", "expires_in": 300, "credentials": "mint", "credential": { "kind": "bearer", "value": "...", "expires_at": "2026-12-01T12:05:00Z", "permissions": ["refunds:write"], "resource": "charge:ch_123", "single_use": false } }
{ "decision": "deny",  "code": "forbidden", "reason": "policy" }
{ "decision": "held",  "proposal": "prop_...", "state": "pending", "retry_after": 15, "expires_in": 86400 }
```

- **allow.** The tool may perform exactly this call (the `grant` binds the
  operation, the arguments' canonical digest, the files' digests and the
  idempotency key) within `expires_in` seconds, with the credentials arrangement
  the host names ([Credentials](#credentials-the-tool-never-holds)). A grant is
  single-use for `write` and `money`.
- **deny.** The tool MUST NOT perform the call. `code` is one of `forbidden`,
  `denied` (an approver said no), `expired`, `cancelled`, `policy`,
  `idempotency_conflict`, `invalid` or `rate_limited`. A `deny` is final for
  this key and arguments until `expires_in` (if given).
- **held.** The host has not decided. The tool returns control to its caller
  with a **held result** and does not perform the call. The caller (usually an
  agent) sends **the identical call again** later.

### Held, and the re-send

The semantics are those of the 428 the HTTP gate sends
([Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors),
"What a held write returns to the waiting client"):

1. **Held is not an error the tool retries by itself.** A tool MUST NOT loop
   on `held`; it reports it, with the proposal id, to its caller. Bounded
   waiting is the host's: when `wait_seconds` is given the host may hold the
   connection for up to its limit and answer `allow` or `deny` if the approver
   decides in that time.
2. **The re-send collects the result.** The caller sends the identical call
   (same operation, arguments, files and idempotency key). The host answers by
   the call's state: `held` again (no second proposal), `allow` (approved; the
   grant is issued once, and the tool now performs the call), `deny` (rejected,
   cancelled, expired), or, when the host performs the call itself, the
   recorded result of an approved call.
3. **Exactly once.** For a given idempotency key the effect happens at most
   once: a repeated call with the same key and the same arguments returns the
   recorded outcome (and, for `allow`, the same grant until it is used); the same
   key with different arguments is `deny` with `idempotency_conflict`. A call whose
   outcome is unknown (the tool crashed after `allow`) is reported to the tool as
   `held` with `state: "ambiguous"`, and the host never re-sends it.
4. **Polling errors** are those of
   [OAuth device authorization](https://www.rfc-editor.org/rfc/rfc8628.html): a
   host MAY answer a re-send faster than `retry_after` with `rate_limited`
   and a larger `retry_after`, and the state names are `pending`, `approved`,
   `denied`, `expired`, `cancelled` and `ambiguous`.

### Presenting a held result

The tool turns `held` into the idiom of its surface, so that a caller that
knows nothing of GAP still understands:

| Surface                      | Held result                                                                                                                                                                                         |
| ---------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| CLI                          | exit status `75` (`EX_TEMPFAIL`), a stderr line naming the proposal and saying to run the same command again after it is decided; the same facts as a JSON object when the tool was asked for JSON. |
| MCP tool                     | a tool result with `isError: true`, a text content saying the call is held and to call it again, and `_meta["io.gated-actions/v1"] = { "held": { "proposal": "...", "state": "pending" } }`.        |
| HTTP (a tool serving an API) | `428 Precondition Required` with `Ah-Proposal-Id`-style header `Gated-Actions-Proposal` and a body with the same members.                                                                           |

A host that is an MCP client MAY, when the approver is the session's own user,
realize a `held` decision by an [MCP elicitation](https://modelcontextprotocol.io/specification/2025-06-18/client/elicitation)
to that user and answer the consent call with the result; this is an
implementation of the host's approval step and changes nothing on the wire.

## Operations and classes

### Classes

| Class       | Meaning                                                                                                            | Default host behaviour (a host MAY be stricter, never looser) |
| ----------- | ------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------- |
| `read`      | Observes state and changes nothing outside the tool.                                                               | allow                                                         |
| `write`     | Changes state outside the tool, or sends something to a third party, and has no monetary amount.                   | held until the approver decides                               |
| `money`     | A `write` that moves or commits money (a charge, a refund, an invoice, a payout). Carries an `amount`.             | held, routed by amount                                        |
| `forbidden` | The tool declares that it must not perform this in a gated session (an irreversible bulk delete, a wire transfer). | deny                                                          |

A tool MAY add `effects`, a list of the reversible-or-not facts a policy may
want: `irreversible`, `external-message`, `publishes`, `deletes`, `bulk`. They
inform the approver and the policy; they never lower a class. A class or effect
outside this list is written `x-<vendor>-<name>` and a host that does not know
it treats the operation as `write`.

### The operation record

An operation is described by this JSON object (the **operation record**); both
bindings below carry it:

```json
{
  "operation": "example.refunds.create",
  "class": "money",
  "title": "Refund a charge",
  "effects": ["irreversible"],
  "idempotent": true,
  "amount": { "path": "$.amount", "unit": "minor", "currency_path": "$.currency" },
  "sensitive": ["$.card_token"],
  "files": ["$.receipt_path"]
}
```

| Member       | Rule                                                                                                                                                                                                             |
| ------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `operation`  | Required. A dotted identifier of 2 to 5 segments of ASCII lowercase letters, digits, `_` and `-`. Reverse-domain or vendor-prefixed to avoid collisions (`vendor.service.resource.verb`).                        |
| `class`      | Required. One of the four classes.                                                                                                                                                                               |
| `title`      | Optional human-readable name. The host does not trust it for display ([Security considerations](#security-considerations)).                                                                                      |
| `idempotent` | Optional, default false. True when repeating the call with the same idempotency key has the effect of one.                                                                                                       |
| `amount`     | Required for `money`, forbidden otherwise. A path into the call's arguments (the restricted form `$.a.b`, no wildcards), the `unit` (`major` or `minor`) and a `currency` (ISO 4217 code) or a `currency_path`.  |
| `sensitive`  | Optional paths whose values the host MUST NOT log or show beyond a fixed placeholder; they are passed to the host only when `perform` or `inject` needs them ([Credentials](#credentials-the-tool-never-holds)). |
| `files`      | Optional paths naming files the call reads; the host receives their contents' digests ([The core exchange](#the-core-exchange-hold-approve-resume)).                                                             |

### MCP binding

A server declares the record under the `_meta` member of each tool in its
`tools/list` answer, with the key `io.gated-actions/v1` (MCP reserves
reverse-domain prefixes for such use), beside the standard `annotations`:

```json
{
  "name": "create_refund",
  "inputSchema": { "type": "object" },
  "annotations": { "readOnlyHint": false, "destructiveHint": true, "idempotentHint": true },
  "_meta": {
    "io.gated-actions/v1": {
      "operation": "example.refunds.create",
      "class": "money",
      "amount": { "path": "$.amount", "unit": "minor", "currency_path": "$.currency" }
    }
  }
}
```

A host that finds no `_meta` member derives a class from the annotations and
**only tightens**: `readOnlyHint = true` gives `read`; `destructiveHint` true or
absent with `readOnlyHint` false or absent gives `write`; a tool with no
annotations is `write`. A tool whose `_meta` class is `read` but whose
annotations say `readOnlyHint = false` is `write`. A tool the host cannot
classify is `forbidden` under a strict host policy and `write` otherwise.

### CLI binding

A command-line tool declares its operations in a **manifest**, readable without
running the tool and without side effects:

1. `<tool> --gated-actions-describe` (a flag, or a `gated-actions describe`
   subcommand, whichever the tool's grammar allows; one of the two MUST exist)
   prints the manifest to standard output and exits `0`. It is answered without
   a network call, without credentials and without a host.
2. A tool MAY also ship the same document as a file,
   `share/gated-actions/<tool>.json`, beside its binary, so a host can read it
   without executing anything. A host prefers the file.

```json
{
  "gap": "1",
  "tool": { "name": "examplectl", "version": "2.3.0" },
  "global_flags": [{ "flag": "--profile", "arity": 1 }],
  "commands": [
    { "argv": ["invoices", "list"], "operation": "example.invoices.list", "class": "read" },
    {
      "argv": ["refunds", "create"],
      "operation": "example.refunds.create",
      "class": "money",
      "flags": [
        { "flag": "--amount", "arity": 1, "arg": "$.amount" },
        { "flag": "--currency", "arity": 1, "arg": "$.currency" }
      ],
      "amount": { "path": "$.amount", "unit": "minor", "currency_path": "$.currency" }
    }
  ]
}
```

A command lists the argument words that select it, the flags it accepts (with
their arity and the path the flag's value takes in the call's arguments), and
the operation record's members. A host that sees an `argv` the manifest does not
cover treats it as `forbidden`. The manifest is a **declaration**, not a
guarantee: a host that cannot trust the tool classifies from its own map.

## Credentials the tool never holds

A tool that adopts GAP at its full level (L2, [Conformance](#conformance-and-reference-implementation))
holds no credential for the services it acts on. The host takes one of three
roles, named in the `allow` decision (`"credentials"`):

- **`perform`.** The tool sends the host a description of the one request or
  command to perform (`POST /gated-actions/v1/perform`: method, URL, headers
  without credentials, body, or `argv` and files) together with the `grant`, and
  the host performs it with its credential and returns the response. The tool
  never sees a secret, nor a placeholder.
- **`mint`.** The host gives the tool a **narrow, short-lived credential** that
  the vendor itself recognises ([Credential requests](#credential-requests-optional)),
  for tools that cannot use a placeholder (a client that signs its requests with the
  secret, a gRPC client). Of the three it exposes the most, and a host offers it only
  where the vendor can narrow the credential to the operation.
- **`inject`.** The host gives the tool **placeholders** for the credentials it
  needs, and an egress path (a proxy, a socket) on which the host replaces a
  placeholder by the secret only on a request that matches the grant's host and
  operation. The tool performs the call itself, through that path, with the
  placeholder where the credential would go. A placeholder is not a secret and
  is useless outside the host's path.

A tool MUST NOT read a credential from its own configuration, a keychain or a
file when `GATED_ACTIONS_ENDPOINT` is set and the operation is of class `write`
or `money`; it asks the host. (A tool run without a host keeps using its own
credentials as today: [Without a host](#without-a-host).)

An `allow` that the tool cannot use (it needs `perform` and the host offers
`inject`, or the reverse) is reported as `deny` with `invalid` by the tool to its
caller, never worked around by using a credential of the tool's own.

## Credential requests (optional)

A tool that cannot use `perform` or `inject` MAY add a `credential` request to the
consent call and receive a narrow credential from its host. It is the same
exchange, not a second one: for a `read` operation or an unattended capability the
host answers `allow` with the credential at once; for a held one, `held`, the
re-send after the approval, and then `allow` with the credential, exactly once. A
host that cannot mint answers `allow` without a `credential` member, or `deny` with
`invalid`, and the tool uses `perform` or `inject`, or refuses.

```json
"credential": {
  "resource": "repo:example/widgets",
  "permissions": ["contents:read"],
  "ttl_seconds": 600,
  "single_use": false
}
```

- `resource` and `permissions` are the tool's own terms for what it needs and are
  advisory; the host maps them to what the vendor can mint and issues **no more than
  it approved**, possibly less. The reply says what it issued (`resource`,
  `permissions`, `expires_at`, `single_use`), as a person approving would read it.
- The reply's `kind` names how the tool uses it: `bearer` (a token for an
  `Authorization` header), `env` (a named variable and its value), or a vendor kind
  the host and the tool agree on (`aws-session`, `gcp-access-token`).
- The credential is time-bounded, and single-use only where the vendor offers one.
  A host says which in `single_use`, never claims a bound it cannot enforce, and for a
  held request tells the approver that approval grants what the narrowed credential
  can do within its lifetime.
- The tool MUST keep the credential in memory, use it only for the granted
  operation, MUST NOT write it to a file or a log, MUST NOT pass it to a process other
  than the vendor's own tool it is about to run, and MUST discard it when the call ends.
  The host revokes or lets it lapse when the session ends.
- The shape follows OAuth Token Exchange ([RFC 8693](https://www.rfc-editor.org/rfc/rfc8693.html):
  `resource`, `scope`, a requested lifetime, and a token narrower than the one the
  client holds); a host MAY implement a request by token exchange with the vendor.

## Without a host

When `GATED_ACTIONS_ENDPOINT` is unset or empty, **a tool behaves exactly as it
does today**: it makes no call, prints no warning, reads its own credentials,
and its exit statuses and output are unchanged. The manifest flag
(`--gated-actions-describe`) still works. This is the compatibility promise that
lets a tool adopt GAP without a flag day.

When the variable is set but the host cannot be reached (connection refused,
no answer within 10 seconds, a malformed answer), the tool uses the host's
announced `on_unreachable` setting, or `deny` when it never read one: it MUST
fail closed for `write`, `money` and unclassified operations, and MAY proceed
for `read`. It MUST say that it refused because the host was unreachable, and
MUST NOT fall back to its own credentials.

A tool's own interactive confirmation (`--yes`, a prompt) is not consent under
GAP and does not replace the call; it may remain, since it is the tool's
existing behaviour.

## Trust and classification

A tool's declaration is an **assertion**, and a host never takes it as looser than its own
knowledge:

1. The host's effective class of an operation is the **strictest** of the tool's declared
   class, the class the host derives from MCP annotations, the class its own
   maps give (a host that also gates by route or command maps applies them
   too), and the class its policy assigns to that tool or publisher. The
   order from loosest to strictest is `read`, `write`, `money`, `forbidden`.
2. An operation the host has never seen from a tool it does not trust is, at
   most, `write`, whatever the tool declares, until a person or a policy marks it.
3. A host that knows the operation's real behaviour from its own map and finds the
   tool declared a lower class SHOULD record the mismatch and MAY refuse the
   tool.
4. The boundary against a tool that lies is credential custody, not the
   declaration: a tool that holds no credential cannot perform a `write` the
   host did not enable.

## Security considerations

- **A fake host.** A hostile process in the sandbox can set `GATED_ACTIONS_ENDPOINT`
  for a child it starts and answer `allow`. That grants nothing: the tool holds no
  credential, and the real host is the only party that injects or performs. A tool
  SHOULD take the endpoint from its own inherited environment, not from a
  file or argument.
- **Confused deputy.** The host renders what the approver sees from `operation`, the
  structured `arguments` and the amount, never from `summary` or `title`.
- **Time of check and use.** The grant binds the digest of the arguments and files; a
  tool that changes either after `allow` is refused by the host when it performs or
  injects.
- **Secrets in arguments.** `sensitive` paths are redacted before the call. A tool MUST
  NOT put a secret in `arguments` otherwise.
- **Replay.** A grant is single-use for `write` and `money`, expires, and is bound to
  the session; the idempotency key makes a repeated call return the same outcome.
- **Denial of service.** A host rate-limits per session, caps pending proposals, and
  caps `arguments` at `max_arguments_bytes`.
- **Privacy.** The consent call sends the call's arguments to the host and to
  the approver; a tool for sensitive data marks its `sensitive` paths and a
  host stores them as little as it can.

## Conformance and reference implementation

### Conformance levels

| Level | A tool that...                                                                                                                    | A host that...                                                        |
| ----- | --------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| L0    | declares its operations (MCP `_meta`, or the CLI manifest) and nothing else; a host gates it from the declaration alone.          | reads declarations and gates by class without the tool's cooperation. |
| L1    | L0, and asks the consent call before every `write`, `money` and unclassified call, and presents `held` as the surface table says. | serves the consent call, with allow, deny, held and the re-send.      |
| L2    | L1, and holds no credential for the services it gates: it uses `perform`, `inject` or a `mint` credential request.                | L1, and performs, injects or mints.                                   |

### The suite

The conformance suite is a set of language-neutral test vectors and two
runners:

- **Vectors** (`conformance/vectors/*.json`): for each rule of this document, a
  request and the required answer: discovery (variable absent, empty, malformed,
  unreachable), classification (annotations to class, strictest-wins, an unknown
  operation), the consent call (allow, deny, held, every deny code), the re-send
  (held again, then allow, then the recorded result; a different payload under one
  key), `ambiguous`, `sensitive` redaction, the grant's binding (changed arguments
  refused), and the no-host behaviour.
- **A host test kit** runs the vectors against a host's endpoint, with a fixture
  tool, and reports pass or fail per rule.
- **A tool test kit** runs a tool under a fixture host that records every request
  and every environment, and checks: no call without the variable, no credential
  read when a host is present, `held` presented as specified, exit statuses and
  output unchanged without a host.

### Reference implementation

An open-source implementation, under the same license as this document
(decision GP2), contains: the wire types and the client library (Rust, with
bindings for Python and TypeScript, so a tool author does not hand-write the
HTTP), a fixture host and a fixture tool for the kits, a CLI shim that wraps an
existing tool with a manifest and asks the consent call for it (so a tool can
be adopted at L1 without changing its code), and an MCP stdio wrapper that does
the same for a server. Its location is decision GP1.

## Agent Harbor as a host

Agent Harbor's gate is a host of this protocol, so a tool that adopts GAP needs no
route, command or tool map in Agent Harbor. The mapping:

| GAP                            | Agent Harbor                                                                                                                                                                                                                                                        |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Endpoint and token             | The launch mounts a unix socket (the gate service of the CLI drop-ins) into the sandbox and sets `GATED_ACTIONS_ENDPOINT`; the HTTP gate's listener is the endpoint for tools that go through the egress broker.                                                    |
| `read`                         | A `read_only` tool of the connector policy, capability by the host's class-level entry (below).                                                                                                                                                                     |
| `write`, `money`               | A `write_gated` operation: held as a proposal, routed by the capability model, the approver chain and the amount's envelope.                                                                                                                                        |
| `forbidden`                    | A `forbidden` tool.                                                                                                                                                                                                                                                 |
| Held, re-send, `428`           | The proposal store and the fingerprint of [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors); the idempotency key is the proposal's.                                                                                                  |
| `perform`, `inject` and `mint` | The call's broker with executor credentials (`perform`), the session broker's placeholders (`inject`), and the credential tiers A and B of [Credential strategy and dynamic gating](Department-SaaS-Connectors.md#credential-strategy-and-dynamic-gating) (`mint`). |
| Declarations                   | The gateway reads MCP `_meta` and annotations in place of a `[[gate_mcp_tools]]` map; the command-line gate service reads the manifest in place of a `[[gate_commands]]` map.                                                                                       |

For an operation a tool declares that no Extension's `[connector_policy]` lists,
the host uses **class-level capabilities** (`gap.read`, `gap.write`,
`gap.money`) of the capability model, so an administrator sets one policy for every
GAP tool (for example: reads unattended, writes and money held) and may set one for a
named tool. The tool's declared class can only tighten the registry's, as the
[Trust](#trust-and-classification) rules say. A tool that is also covered by an
Extension's maps is gated by the stricter of both.

This section is the only part of this document that names Agent Harbor.

## Decisions

All **approval: pending**.

- **GP1: where the standard lives.** (a) This repository now, then a neutral
  repository under an open foundation once it has a second implementer
  (proposed). (b) A neutral repository from the start: faster to be seen as
  neutral, slower to review here. (c) Propose it to the MCP project as an
  extension and keep it only for CLIs: the largest audience for the MCP half,
  and it ties GAP to that project's release process.
- **GP2: license.** Apache-2.0 for the code and CC BY 4.0 for the document
  (proposed), so tool authors and hosts of any license can adopt it.
- **GP3: the class vocabulary.** The four classes of the operator's request
  (`read`, `write`, `money`, `forbidden`, proposed), against a generic
  `write` with an `amount` member (no `money` class): simpler, and a policy that
  wants money treats an amount as the signal.
- **GP4: who performs, by default.** `inject` (proposed: the tool performs with a
  placeholder, as most SDKs and CLIs need) or `perform` (the host performs: the
  tool is simplest and the host sees every byte, at the price of a request
  description a tool must produce).
- **GP5: transport.** HTTP/1.1 with JSON on a unix socket (proposed: works in
  every sandbox and for every language) against JSON-RPC (the MCP idiom).
- **GP6: credential requests in version 1.** Optional members of the core exchange
  (proposed), against a later extension: the core is useful without them, and
  minting is where hosts differ most.
- **GP7: the first adopters.** One CLI and one MCP server we do not own,
  approached before the document is final, to test that a tool author can
  implement it in a day.

## Cross-References

- [Drop-In Gated Executors](Department-SaaS-Connectors.md#drop-in-gated-executors): the host that gates tools that do not adopt GAP.
- [Approval Proposals](Department-SaaS-Connectors.md#approval-proposals), [Capabilities and Grant Bundles](Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls): the machinery Agent Harbor's host reuses.
- [Extensions](Extensions.md): how a tool and its manifest are distributed.
