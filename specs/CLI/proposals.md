# AH CLI: Proposals (`ah proposals`)

[← Back to CLI Overview](README.md)

---

> **Status:** ✓ Implemented (2026-11-05, Department SaaS Connectors M3). Behaviour
> is specified in
> [Department-SaaS-Connectors.md](../Department-SaaS-Connectors.md#read-only-default-vs-write-gated-tool-policies);
> the server side is
> [REST-Service/API.md](../REST-Service/API.md#proposals-write-gated-connector-tool-calls).
> Approved 2026-11-28 by operator (relayed by fm-mgr), not built
> (2026-11-16, revised 2026-11-24): `list` shows
> each proposal's capability in place of its approval category, its context
> (`session` or `trigger`) and who settled it (`person`, `grant:<id>` or
> `policy:<id>@<revision>`), with `--capability <NAME>`, `--context` and
> `--settled-by` filters, and `show` prints the capability, its grant bundle,
> the condition that selected it and the settlement
> ([Department-SaaS-Connectors.md → Capabilities and Grant Bundles for Connector Tool Calls](../Department-SaaS-Connectors.md#capabilities-and-grant-bundles-for-connector-tool-calls)).
> Revised 2026-11-27 to the operator's answers of that day (relayed by
> fm-mgr), not built: `ah extensions connector-gateway` refuses to start
> without a non-blank `--session`, and a launch refuses any connector without
> a session id
> ([Every connector call has a session](../Department-SaaS-Connectors.md#every-connector-call-has-a-session)).
> Revised 2026-11-28 to the operator's answer of that day (relayed by
> fm-mgr), not built: a launch with no session id obtains one from the
> daemon, which registers a full server session in the launch's workspace
> (a session the server holds, whose effective policy the gateway reads;
> operator, 2026-11-28 (relayed by fm-mgr)), more than a direct
> `ah <agent>` launch registers today, and refuses the connector only when
> no daemon answers or the daemon registers no session. The proposal's capability is a tool capability, for
> a write as for a read
> ([Capability sets](../Department-SaaS-Connectors.md#capability-sets-families-connectors-and-tools)).

A write-gated tool of a Department SaaS connector (a Stripe refund, a QuickBooks
journal entry, a CMS post, a DocuSign envelope) is never run by the agent that
calls it. The [Connector Tool Gateway](#ah-extensions-connector-gateway) holds
each call as a **proposal**: a Markdown artifact in the workspace
(`departments/<dept>/outbox/…/prop_<ULID>.md`) and a record in the server's
database (its proposal store), routed to the approvers of its category
(`spend.approve`, `publication.approve` or `legal.approve`) and announced with a
`DraftApproval` notification. These commands list, show, approve and reject
proposals.

Every command goes through the server's `/api/v1/proposals` endpoints and takes
the shared REST client flags. `approve` is the only command with an external
effect; it runs on the server, once, under the proposal id as the idempotency
key, and a replay is refused.

## ah proposals list

```text
ah proposals list [OPTIONS]

DESCRIPTION
  One row per proposal, oldest first: its id, its status (`pending`, `rejected`,
  or `approved/<execution state>`), its department, approval category, amount in
  USD (`-` when the tool has none) and tool.

OPTIONS
  --department <DEPT>        Only proposals of this department (`finance`,
                             `marketing`, `legal`, ...)
  --status <STATUS>          Only proposals in this state: `pending`, `approved`
                             or `rejected`
  --server <NAME|URL>        The server to talk to (default: this machine's daemon)
  --json                     A JSON array of the proposal objects (REST
                             `Proposal`)
```

With no proposals the list is empty and stderr says so.

## ah proposals show

```text
ah proposals show <PROPOSAL_ID>

DESCRIPTION
  One proposal in full: the connector and tool, the approval category and
  amount, the workspace artifact, the approval route (the escalation chain and
  the level approvers were told at), the decision, any escalations, where the
  effect stands (with its receipt once it ended), and the exact payload that is
  sent to the connector if the proposal is approved, and the target the
  approval approves (Department-SaaS-Connectors.md § Approval Proposals, "The
  approved target"; proposed, not built). `--json` prints the REST `Proposal`
  object. Only the session the proposal is bound to and the people who may
  decide it can read it; anyone else gets "not found" (REST-Service/API.md
  § Proposals, "Who may read"; proposed, not built).

  The receipt of an executed call carries the connector's whole answer
  (`execution.receipt.response` in `--json`), so this is how a session reads
  the result of a call that ran only on approval, such as a QuickBooks read
  or a WordPress.com read
  (Department-SaaS-Connectors.md § Approval Proposals, "What the session
  receives"; M4, operator option 4, approved 2026-11-21 by operator, relayed
  by fm-mgr; this paragraph approved 2026-11-23 by operator (relayed by
  fm-mgr); the WordPress.com example M5, operator option 2, approved
  2026-11-23 by operator (relayed by fm-mgr), pending).

OPTIONS
  --json                     Print the REST `Proposal` object instead of text
  --server <NAME|URL>        The server to talk to (default: this machine's daemon)

ARGUMENTS
  <PROPOSAL_ID>              The proposal id, `prop_` and a ULID
```

## ah proposals approve

```text
ah proposals approve <PROPOSAL_ID> [OPTIONS]

DESCRIPTION
  Approve a proposal and execute the held tool call once, with the proposal id
  as its idempotency key, through the server's shared operation executor
  (Graph-Workflows.md): the call is sent to the integration action the operator
  registered under the tool's name, or, when none is registered, to the
  connector's stdio MCP server, which the server starts for the call from its
  own Extension store, in a new sandbox with the requesting session's sandbox
  profile and with the connector's executor credentials only through a broker
  (Department-SaaS-Connectors.md § Approval Proposals, "The stdio executor").
  The execution receipt is appended to the proposal artifact and printed.

  Only a person in the category's escalation chain, or holding its grant, may
  approve; approving a spend also needs a `[spend]` envelope that covers the
  amount. A request over the caller's envelope is refused and escalated to the
  next chain level whose envelope covers it, never approved. An executed or
  rejected proposal is refused, and nothing is sent again. Approving an approved
  proposal again resumes only an unfinished effect: a retryable send that never
  left, or an ambiguous or lapsed claim after its recovery rules
  (Department-SaaS-Connectors.md § Approval Proposals, "Execution").

  An unauthenticated owner is recognised by the local approver credential
  (`approver.token` in the connector proposal directory beside the database of
  this machine's running daemon, as its PID file advertises it). The daemon
  creates it when it starts; the command only reads it, and sends it only to
  that daemon, never to another server (`--server` naming another server sends
  no credential, and that server decides on its own sign-in). Aimed at this
  daemon with no credential readable, the command fails and says so. The
  directory is hidden from every sandbox, so run from inside one the command
  cannot present it and is refused; decide from the owner's own shell or sign in
  to the server. `reject` needs the same.

  The decision is recorded even when the call then fails, and the command exits
  non-zero: `failed` with a retryable send that never left (approve again to
  retry), `failed` when the connector refused the call (not retried), and
  `ambiguous` when the call may have reached the connector and no answer came
  back, or a gateway in front of it answered `502`, `503` or `504` (not re-sent,
  because that could do the effect twice). A stdio connector that never
  answered `initialize` is `failed` and retryable; one that exited or went
  quiet after the call was written is `ambiguous`, and is re-sent only when the
  connector declares the tool `idempotent`.

OPTIONS
  --note <TEXT>              A note recorded with the decision
  --server <NAME|URL>        The server to talk to (a `[servers.<name>]` catalog name or
                             a URL); default: this machine's daemon

ARGUMENTS
  <PROPOSAL_ID>              The proposal id, `prop_` and a ULID
```

## ah proposals reject

```text
ah proposals reject <PROPOSAL_ID> --note <REASON>

DESCRIPTION
  Reject a proposal. It will never run. The reason is recorded with the decision
  and in the proposal artifact. The same people may reject as may approve, with
  no spend-envelope requirement.

OPTIONS
  --note <REASON>            Why it is rejected (required)
  --server <NAME|URL>        The server to talk to (default: this machine's daemon)

ARGUMENTS
  <PROPOSAL_ID>              The proposal id, `prop_` and a ULID
```

## ah extensions connector-gateway

The Connector Tool Gateway's interceptor. The launch path wraps every connector's
stdio MCP server in it, so every MCP call the agent makes to the connector passes
through the connector's `[connector_policy]`; it is run by hand only to test a
policy. A process that bypasses the MCP route is bounded by the credentials the
session's broker holds, not by the gateway
(Department-SaaS-Connectors.md § What each effect does to a connector call,
"Credential withholding").

```text
ah extensions connector-gateway --extension <NAME> [OPTIONS] -- <COMMAND> [ARGS]...

DESCRIPTION
  Run the connector's real MCP server (COMMAND) as a child and sit between it and
  the agent on stdio. The agent's messages are read as JSON and re-serialized, so
  the server sees exactly what the policy decided on. Each `tools/call` is
  decided by the Extension's `[connector_policy]`:

    read-only tools    forwarded to the real server and run immediately
    write-gated tools  NOT forwarded: held as an approval proposal by the server
                       (`POST /api/v1/proposals`), and the agent receives the
                       structured result { "status": "proposal_queued",
                       "proposal_id": ..., "artifact_path": ... } so its session
                       finishes cleanly
    forbidden tools    refused with a tool error; the real server never sees the
                       call. A tool no tier lists is refused too (an unclassified
                       tool fails closed), and so is a connector whose
                       `forbidden_tools` is `["*"]` for everything it does not
                       list as read-only

  The server's output reaches the agent unchanged, except its answers to the
  agent's `tools/list` requests: those list only the tools the policy
  classifies read-only or write-gated (forbidden and unclassified tools, and
  under `forbidden_tools = ["*"]` everything not read-only, are removed), on
  every page, with `nextCursor` kept and each kept tool object as the server
  wrote it. An answer the gateway cannot filter (not JSON, over 16 MiB, no
  `result.tools` array) is replaced by a JSON-RPC error and none of it is
  relayed; at most 32 `tools/list` requests may be pending, and a batch
  containing one is refused (the full rules are in
  `specs/Department-SaaS-Connectors.md`, "The interceptor"). A server line over
  16 MiB is not relayed. A call to a hidden tool is still refused when made.
  An agent line that is not JSON, or
  not UTF-8, gets a parse error and is not forwarded; a line over 16 MiB is
  refused while it is read, without being buffered; the proxy goes on with the
  next line after each; a batch that contains a `tools/call` or a
  `tools/list` is refused; a `tools/call` without an id is dropped. The gateway refuses to start
  when the Extension is not installed, is not a `saas-connector` or declares no
  `[connector_policy]`: a gateway without a policy would be no gateway. It only
  interposes on a stdio MCP server; a connector that declares an `http` or `sse`
  one cannot be launched. An agent may list the documents a write-gated call cites
  in `params._meta["ah.supportingDocuments"]`; they appear in the proposal.

  A write-gated call is held only for a session the server knows and that is
  still live: the server takes the proposal's workspace, and the organization
  context that routes it, from its own record of that session, never from the
  gateway. The gateway refuses to start without a non-blank `--session`, and
  a launch that would start any connector without a session obtains one from
  the daemon, and is refused only when it cannot. (Amended 2026-11-28 by the
  capability model, approved by operator (relayed by fm-mgr).) A connector's
  credentials reach the session only as `ah_broker_ref:<svc>:<cred>`
  placeholders, which the session's egress broker substitutes outside the
  sandbox (Department SaaS Connectors M7d), so a connector with write-gated
  tools that declares a credential launches on the local and REST launch
  paths; a launch path that would put the credential into the sandbox in
  cleartext refuses it (`specs/Department-SaaS-Connectors.md`, "The
  interceptor").

  In a `third-party-no-store` session a read-only or write-gated call whose
  `arguments` carry an `[AH_TKN_<12 hex>]` placeholder (connector data the
  session's LLM proxy tokenized) is refused with a tool error and is neither
  forwarded nor held: nothing in that session can restore the placeholder. A
  forbidden call is refused as before.

OPTIONS
  --extension <NAME>         The connector Extension whose policy governs the
                             tools
  --session <ID>             The requesting session, which every held proposal
                             is bound to: the server writes the proposal into
                             the workspace it recorded for that session. Both
                             launch paths pass the launch's session id.
                             Required: without it the gateway does not start
                             (amended 2026-11-28)
  --session-trust-class <CLASS>
                             trusted-local | third-party-no-store. The launch
                             passes third-party-no-store under a third-party
                             grant. AH_THIRD_PARTY_GRANT in the gateway's
                             environment is a floor: without the flag it
                             decides, and trusted-local under a grant refuses
                             to start
  --server <NAME|URL>        The server that holds the proposals (default: this
                             machine's daemon)
```

## ah extensions connector-call (internal)

_(Department SaaS Connectors M7e; approved 2026-11-21 by operator, relayed by
fm-mgr.)_

```text
ah extensions connector-call --plan <FILE>

DESCRIPTION
  Internal, hidden from help: the server's approved-call executor starts it,
  once per attempt, to run the stdio MCP server of the connector whose held
  call was approved (Department-SaaS-Connectors.md § Approval Proposals, "The
  stdio executor"). The plan is a JSON file the server wrote, from its own
  Extension store, into a private run directory inside the connector
  proposal directory, which every sandbox hides: the connector, its declared
  command, arguments and environment, its executor credentials (names and
  variables, never secrets), its allowed hosts and the requesting session's
  sandbox profile.

  The command starts an egress broker bound to the executor credentials (the
  vault passphrase comes on the launch-secrets descriptor; the command never
  prompts), then the connector's server in a new Linux sandbox with the
  session's profile, a private home and temporary directory in the run
  directory, the placeholders, the broker's proxy and CA, and a network that
  reaches only the broker. The server's standard streams are this command's,
  so the server talks MCP to the connector directly. It exits with the
  connector server's status. On a host without a Linux sandbox it refuses,
  and the attempt is recorded as dispatch_failed.

OPTIONS
  --plan <FILE>              The call's plan, an absolute path in its run
                             directory
```
