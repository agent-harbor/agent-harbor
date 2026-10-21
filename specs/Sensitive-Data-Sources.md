# Sensitive Data Sources

## Overview

Agent Harbor accumulates the user's most sensitive personal data: transcripts of
web LLM conversations (backfilled from every signed-in account), recordings and
event logs of coding sessions, and, through the chat and e-mail adapters,
messages from Slack, Telegram, Matrix and e-mail. To malware running as the user,
that store is a goldmine of captured credentials and private context. To an
agent, parts of it are useful context, but only when the user wants that agent,
and the LLM account behind it, to see them.

This spec treats each such store as a **sensitive data source**: a resource that
is either available to an agent session or not. Availability comes from three
mechanisms acting together:

- the **launch grant**: the execution profile or launch names the source;
- the source's **LLM governance**: which providers and accounts may receive its
  content, reusing the repository routing model of
  [Credentials-Management.md § Repository-Scoped Provider and Account Routing](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions-);
- the **sandbox**: it removes every other path to the data.

Human access goes through the daemon too, and the daemon applies authentication,
per-principal read budgets, step-up confirmation, secret masking and an audit
log, whichever surface asks.

How the data is stored and encrypted at rest is specified in
[Encrypted-Chat-History-Database.md](Encrypted-Chat-History-Database.md). This
spec covers who may read it.

Related specs: [Execution-Profiles.md](Execution-Profiles.md) (grants),
[Sandbox-Profiles.md](Sandbox-Profiles.md),
[Credential-Threat-Model.md](Credential-Threat-Model.md) (T4, T5),
[Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md),
[Inbound-Agent-Policies.md](Inbound-Agent-Policies.md),
[Configuration.md](Configuration.md).

## Implementation Status

| Component                                            | Status | Notes                                                                                                                      |
| ---------------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------- |
| Chat/session history store and REST endpoints        | ⚠     | Exist, but `/api/v1/chat-history/*` is unauthenticated on the default loopback daemon; see [Current state](#current-state) |
| Data-source configuration and grants                 | ☐      | [Planned Changes](#planned-changes)                                                                                        |
| Composition with repository provider/account routing | ☐      | Depends on RAR4–RAR6                                                                                                       |
| Sandbox hiding of data-source stores                 | ⚠     | Agent Harbor's state is hidden in every profile (SDS1); mail and chat client stores are not yet                            |
| Daemon authentication, session capability tokens     | ☐      | Only manager launches get `AH_SDK_TOKEN`, and an unauthenticated daemon ignores its absence                                |
| Step-up, read budgets, masking, audit                | ☐      |                                                                                                                            |

## Authoritative Requirements

Stated by the developer on 2026-10-16.

### SDS-AREQ1: Defend against same-user malware harvesting the store, with balance

The threat to address is trojan-horse software running as the user that treats
Agent Harbor's data as a store of captured secrets and private context, either by
reading its files or by calling its APIs and driving its UIs. The risk is moderate
and the mitigations will never be perfect, so each control must buy real friction
for such software without making everyday use painful. Observed: a process
running as the user that is not an Agent Harbor binary, and holds no grant,
cannot read conversation content from the files or bulk-download it from the
API without a user-visible confirmation.

### SDS-AREQ2: Data sources are resources a session either has or doesn't

Chat history, coding-session history, and the user's e-mail and messaging
history (Slack, Telegram and similar) are each a resource that is either
available in an agent session or not. Observed: a session launched without a
grant for a source gets no content from it on any path.

### SDS-AREQ3: Sources can be restricted to providers, accounts, or self-hosted models

The user can restrict each source to specific LLM providers, specific accounts,
or self-hosted models. A self-hosted model is a custom provider: an LLM API URL.
Observed: a session whose LLM account is outside a source's allowed set cannot
read the source, and a session that has read it cannot later move to such an
account.

### SDS-AREQ4: Sandbox profiles and these settings act in concert

Sandbox profiles, launch grants and per-source LLM restrictions compose into one
effective policy. No one of them can widen what another narrows. Observed: a
granted source stays unreachable when the session's sandbox profile hides it,
and a sandbox that allows the network still gives no path to a
source it was not granted.

### SDS-AREQ5: The daemon grants agents scoped credentials

The daemon issues each session it spawns a credential that names the sources
granted to it. Data endpoints refuse callers that present neither such a
credential nor an authenticated human UI session, including on loopback.

### SDS-AREQ6: Read budgets prevent a full dump; step-up raises them

The daemon limits how much content any one principal can read in a time
window. Exceeding the limit requires a step-up confirmation (2FA-like:
user presence or a password) before the budget is raised.

### SDS-AREQ7: Credentials are masked in responses, on every surface

Responses mask secrets (API keys, tokens, passwords) found in content. A step-up
grant lifts the masking. The UIs show the masked form, so driving a UI and
scraping the screen yields no more than the API.

### SDS-AREQ8: Optional password for every history access path

The user can configure every human access path to history to require a password
or equivalent step-up, not only the bulk paths.

### SDS-AREQ9: Agents get search and clean transcripts, not extraction work

Agent Harbor reads the history of popular communication tools through its own
adapters. These adapters reuse the abstractions that already govern live chats,
e-mail threads and forum threads. Agents never deal with the technicalities of
extracting messages. They get powerful search and clearly extracted transcripts
through Agent Harbor's delivery surfaces (CLI commands, an MCP server). The
safety controls of this spec decide what is reachable in a session. Rationale:
extraction is hard, platform-specific and credential-bearing, and every agent
repeating it would be slower and less safe. Observed: an agent finds and reads a
Slack thread, an e-mail thread and a web LLM conversation with one search
command and gets normalized transcripts, without touching any platform API or
local store.

### SDS-AREQ10: Other sensitive resources are modelled as directories

Resources other than communication history are modelled as directories for
now, for example a notes vault, a finance folder, or exported documents. A
directory source is hidden from every session unless granted, and the same LLM
governance applies to it. Rationale: a directory plus the agent's own
intelligence covers nearly everything else, without per-format adapters.
Observed: a session
without the grant cannot list or read a directory source, and a
granted one sees it at its usual path, read-only unless granted write access.

### SDS-AREQ11: Authenticated endpoints: the harness holds the credential, the agent sends the queries

A session can be handed a port to a database or an RPC service. The harness
authenticates to the service and the agent only issues queries or calls over
the port. Rationale: agents need to work with credentialed services without
ever holding the credential. Observed: a granted session queries a database
through a local port, while the credential appears nowhere in the session's
environment, files or traffic.

### SDS-AREQ12: Whatever the UI displays is assumed to be extracted

`[status:proposed]`

Same-user malware is assumed to be able to capture the screen and run OCR on
it, so anything an Agent Harbor UI displays can be extracted. The goal is not
to prevent that, which is impossible on an ordinary desktop, but to make a
**full extraction** slow, visible and incomplete: displaying content costs read
budget like fetching it, secrets stay masked unless revealed one at a time, and
every reveal is audited. Observed: an automated loop that pages through the
history in the GUI exhausts the principal's read budget at the same point as
the equivalent API loop, and gets masked secrets throughout.

## Current state

What exists today, stated plainly so the planned work is measured against it:

- `GET /api/v1/chat-history/sessions/:id` returns decrypted transcripts.
  `crates/ah-rest-server/src/handlers/chat_history.rs` takes only `State`.
  The tenant middleware grants tenant zero with role `owner` to every caller
  when neither `AH_API_KEY` nor `AH_JWT_SECRET` is set, and that is the
  default for a loopback daemon (`crates/ah-cli/src/daemon/runtime.rs`).
- Since SDS1 the history master key is read from the OS store first and is
  kept only there on macOS and Windows; Linux uses a `0600` key file only when
  configured or without a Secret Service. There is no fallback key: history
  endpoints answer `503 history-unavailable` when the key cannot be loaded. See
  [Encrypted-Chat-History-Database.md § Key storage](Encrypted-Chat-History-Database.md#key-storage)
  and § Known Defects.
- Since SDS1 every sandbox profile hides Agent Harbor's own state: the daemon
  and CLI databases, key files, `recordings/` and the credential `vault/`
  (`crates/ah-domain-types/src/agent_harbor_state.rs`; see
  [Session availability](#session-availability-three-conditions-all-required)).
  Mail and chat client stores are not hidden yet.
- On macOS, a sandbox profile with networking enabled can reach the daemon's
  loopback port. The Seatbelt network rule is all or nothing.

## Design

### Data sources

A data source is a named store the daemon can serve content from:

| Kind               | Content                                                                                         |
| ------------------ | ----------------------------------------------------------------------------------------------- |
| `llm-chat-history` | Web LLM conversations (backfilled or interactive) and `ah ask` consultations                    |
| `session-history`  | Coding-session transcripts, events, `.ahr` recordings                                           |
| `messages`         | Messages received or sent through the chat adapters (Slack, Telegram, Matrix, Zulip, WhatsApp)  |
| `email`            | Messages through the e-mail adapter                                                             |
| `directory`        | A directory tree on the host (notes, documents, exports), served by the sandbox, not the daemon |
| `endpoint`         | A database or RPC service reached through a harness-authenticated local port                    |

A source can be **partitioned by account**, so that, for example, the history of
a company LLM account and a personal one, or a work mailbox and a private one,
carry different policies. A partition is addressed as `<kind>:<partition>`, where
the partition is the provider account or mailbox (`llm-chat-history:gemini:alice@corp.example`).
A partition inherits its source's policy and may only narrow it.

### History adapters on the conversation model

Agent Harbor already models live conversations across networks:

- `ConversationalChannel` in
  [External-Conversation-Routing.md](External-Conversation-Routing.md#conversationalchannel-abstraction-backend)
  covers chat rooms, issue trackers and code-review threads, normalized to
  `InboundMessage` and `BoundedThread`.
- Its `ConversationUnit` distinguishes a chat room's sliding window from an
  issue's, page's or e-mail's bounded thread.
- `CommunicationChannel` ([Communication-Channels.md](Communication-Channels.md))
  covers e-mail and the other delivery channels.
- The agent tool surface (`chat_search_messages`, `chat_recent_history`) is
  already uniform across networks, with Agent Harbor's buffered
  `channel_messages` store as the fallback.

History adapters are the read-only, historical side of the same model. A
**history adapter** enumerates the conversations of one account on one platform
and fetches each one in full. It emits the same normalized shapes, extended with
what history needs:

- **`Conversation`**: the conversation's platform identity, `ConversationUnit`,
  title or subject, participants, and first and last activity times as
  reported by the platform.
- **`HistoryMessage`**: an `InboundMessage` plus its author role (self, other
  human, bot, LLM), the platform timestamp, edits, reply/thread parent,
  reactions summary, and attachment references with extracted text.
- **Sync cursor**: per adapter account. It lets backfill run incrementally,
  in the e-mail-client style of
  [Encrypted-Chat-History-Database.md § 6](Encrypted-Chat-History-Database.md#6-background-llm-chat-history-backfill-state-machine).

Adapters, grouped by how they reach the data:

| Family                     | Platforms                                                 | Access                                                                                                 |
| -------------------------- | --------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| Web LLM chats              | ChatGPT, Claude, Gemini, Grok                             | Existing browser automation in managed profiles (`ah chat-history backfill`)                           |
| Team chat                  | Slack, Discord, Microsoft Teams, Zulip, Matrix            | Platform API with a user token where the platform allows it, else an export archive                    |
| Personal messaging         | Telegram, WhatsApp, Signal, Apple Messages                | User-account API (Telegram), export archives, or the local client store read by the daemon on the host |
| E-mail                     | Gmail, Outlook, Fastmail, any IMAP                        | Provider API or IMAP, reusing the e-mail adapter's credentials                                         |
| Forums and issue trackers  | GitHub and GitLab issues, discussions, reviews; Discourse | The existing `ConversationalChannel` adapters' `fetch_thread`, run as backfill                         |
| Agent Harbor's own history | Coding sessions, `ah ask` consultations                   | Native                                                                                                 |

Each adapter is a library crate with a deterministic test double, following
the adapter mock contract of
[External-Conversation-Routing.md](External-Conversation-Routing.md#adapter-mock-impl-contract).
Adapters run inside the daemon, or in a helper it spawns, never inside agent
sandboxes. They write into the page-encrypted history store, one data source
per family and one partition per account. Extraction quality is the adapter's
job: rendering rich text to Markdown, threading replies, resolving user ids to
names, and extracting attachment text.

### Directory sources

Everything that is not communication history is a directory source:

```toml
[data-sources."directory:finance"]
path = "~/Documents/Finance"
agent-access = "granted"
allowed-accounts = ["custom:home-llm"]   # only the self-hosted model may read it
writable = false
```

A directory source differs from the conversation sources only in how it is
delivered. The sandbox delivers it rather than the daemon:

- Every directory source is in the session's hidden path set, unless the
  session holds a grant for it.
- A granted directory is exposed at its own path, read-only unless
  `writable = true` and the grant requests write access.
- The grant, `agent-access`, and LLM-governance rules are the ones above. A
  session that is granted a directory adds it to its governing set when the
  session starts, because the daemon cannot observe which files the agent
  reads.
- Budgets, masking and per-read audit do not apply, since reads do not pass
  through the daemon. The audit log records the grant and the session instead.
- Search over a directory is the agent's own tools (`rg`, its file reading).
  No indexing is required.

On platforms without per-path hiding for the agent's sandbox kind, a directory
source can only be `agent-access = "never"`. Granting it there fails at launch
with a diagnostic rather than exposing it unprotected.

### Authenticated endpoints

An endpoint source hands a session a port to a credentialed service. The
harness holds and presents the credential. The agent only speaks the protocol:

```toml
[data-sources."endpoint:analytics-db"]
protocol = "postgres"                # postgres | mysql | redis | http | grpc | tls
upstream = "db.internal.example:5432"
credential = "vault:analytics-readonly"   # a credential reference, never a value
agent-access = "granted"
allowed-accounts = ["custom:home-llm"]
read-only = true
allowed-operations = ["SELECT *", "EXPLAIN *"]   # glob allowlist, as in [sudo] allowed-commands
allow-dynamic = true                 # the agent may request more; a human approves
read-budget = { rows-per-hour = 50000, bytes-per-hour = "20MiB" }
```

Two designs carry over directly:

- From [Restricted-Sessions-and-Credential-Isolation.md § Mechanism B](Restricted-Sessions-and-Credential-Isolation.md#mechanism-b--secret-out-of-the-browser-injected-at-an-egress-proxy):
  the secret stays outside the agent's domain and is injected at the egress
  point.
- From the sudo broker ([Configuration.md § `[sudo]`](Configuration.md#sudo-section)):
  an allowlist arms the endpoint, and `allow-dynamic` lets the agent request an
  operation outside it at runtime. The request goes to the Approval Bus, and an
  unanswered request fails closed.

**Delivery.** For a granted endpoint, the daemon starts a **protocol-aware
broker** outside the sandbox. It listens on a session-local port or Unix
socket, and the sandbox allows exactly that port. The session gets the
connection URL without a secret (`AH_ENDPOINT_ANALYTICS_DB_URL=postgres://127.0.0.1:41733/analytics`).
The broker:

1. accepts only connections from the session (its token, or the socket's peer
   credentials);
2. authenticates upstream with the credential: the database password or
   SCRAM exchange, a bearer header for HTTP and gRPC, or a client certificate
   for `tls`;
3. enforces `read-only` by protocol means (Postgres
   `default_transaction_read_only`, a statement classifier, HTTP method
   allowlists) and `allowed-operations` per statement or call;
4. counts rows and bytes against the budget, and records every statement or
   call in the audit log.

**Opaque protocols.** The `tls` protocol forwards an opaque stream and can only
inject a client certificate. It cannot enforce read-only, operation allowlists
or budgets. Configurations that set those keys on a `tls` endpoint are
rejected.

**LLM governance.** Query results flow into the conversation, so the first use
of an endpoint adds it to the session's governing set, as for conversation
sources. The broker sees each use, so this happens lazily, unlike a directory.

### Delivery to agents

Agents read history only through Agent Harbor. Every surface goes through the
same daemon endpoints, so the session token, grants, LLM governance, budgets,
masking and audit of this spec apply uniformly:

- **CLI:** `ah history` lists granted sources, searches, and shows
  conversations and threads. It lets an agent search all granted sources with
  one command, filter by source, partition, participant and time, and print a
  conversation as a normalized Markdown transcript or JSON. `ah chat-history`
  becomes the `llm-chat-history` view of it.
- **MCP server:** `ah mcp history` exposes the same operations as tools
  (`history_search`, `history_get_conversation`, `history_get_thread`,
  `history_list_sources`). It runs with the session's token, so an agent that
  speaks MCP gets the same view as the CLI.
- **Live-channel tools:** `chat_search_messages` and `chat_recent_history`
  search history as well as the live buffer when the session holds a grant
  for the corresponding source.

Search is the FTS5 index of the encrypted history store (words and substrings),
ranked by relevance and recency. Results return conversation-level hits with
message snippets. The planned semantic index
([Semantic-Index.md](Semantic-Index.md)) adds meaning-based search over the
same store.

### Configuration

```toml
[data-sources.llm-chat-history]
agent-access = "granted"            # never | granted
allowed-providers = ["anthropic", "custom:home-llm"]
allowed-accounts = ["claude:personal"]
human-access = "step-up"            # open | step-up | locked
masking = true
read-budget = { sessions-per-hour = 20, bytes-per-hour = "2MiB" }

[data-sources."llm-chat-history:gemini:alice@corp.example"]
allowed-accounts = ["google:corp"]  # narrows the source policy for this partition

[data-sources.email]
agent-access = "never"

[llm-providers.home-llm]            # a self-hosted model is a custom provider
base-url = "http://inference.local:18081/v1"
api = "openai-compatible"
```

- **`agent-access`**: `never` means no session can be granted the source.
  `granted` means only sessions whose launch grants it.
- **`allowed-providers`, `allowed-accounts`**: the LLM governance of the
  source, in the vocabulary of `[repo.llm-policy]`. Custom providers are
  referenced as `custom:<id>` and defined under `[llm-providers.<id>]`.
- **`human-access`**: `open` means an authenticated UI session reads within the
  budget. `step-up` means every content read needs a live step-up grant
  (SDS-AREQ8). `locked` means the source key is wrapped by the user's
  passphrase and is unavailable until unlocked (see
  [Encrypted-Chat-History-Database.md § Lockable history key](Encrypted-Chat-History-Database.md#lockable-history-key)).
- These keys are security-critical (`policy_floor.rs`). Repository and
  workspace layers may only narrow them. Only user and organization layers may
  widen them.

### Session availability: three conditions, all required

A session `S` can read source `D` only when all three hold:

1. **Grant.** `D` is in the session's `data-sources` grant. This is a new
   execution-profile grant field, intersected like `capabilities` and
   `credential-refs`. An unset grant grants nothing. Sub-sessions narrow from
   their parent.
2. **Source policy.** `D.agent-access = "granted"`.
3. **LLM governance.** The session's associated account is in the source's
   allowed set. Reading `D` adds it to the session's governing set, exactly as
   reading a repository adds it to `HistoryExposedRepos(S)` in the routing
   model. From then on, `AllowedAccounts(S)` is the intersection that includes
   `D`. Credential switching, forks and sub-sessions stay within it. An empty
   intersection fails closed with `disjoint-data-source-policy`, naming the
   source.

**The sandbox removes every other path.** All profiles hide a
`sensitive-data` path set:

- Agent Harbor's state: the daemon database (`daemon.sqlite`) and CLI state
  database (`state.db`) with their SQLite companions, the key files
  (`chat-history.master.key`, `sandbox-capability.key`), the vault, recordings.
  ✓ Delivered by SDS1 on Linux (sandbox-core masks each existing entry),
  macOS (Seatbelt deny rules) and Windows (the AgentHarborFS blacklist), and in
  every resolved `SandboxSpec` (`resolve_sandbox_spec` step 6). The set names
  entries inside Agent Harbor's directories, not the directories, so the
  daemon socket under `$AH_HOME` stays reachable, and a session's own
  read-write `recordings/<session>/artifacts` carve-out stays writable.
- The local stores of the mail and chat clients the adapters use.

The daemon's loopback port is reachable from a session only through the
session's capability token. On Linux this is the existing per-port exception.
On macOS the Seatbelt network rule gains a loopback-port carve-out, and
profiles without network get only the daemon's Unix socket. A profile cannot
un-hide the `sensitive-data` set. That is the "act in concert" rule of
SDS-AREQ4: grants decide what the daemon serves, and the sandbox guarantees the
daemon is the only way in.

### Daemon authentication

Data endpoints never accept the unauthenticated tenant-zero fallback, even on a
loopback daemon. Principals:

| Principal           | How it authenticates                                                                                                                                                            |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Agent session       | A **session capability token** injected at launch (generalizing `AH_SDK_TOKEN` to every session). It lists the granted sources and the session id, and expires with the session |
| Electron GUI        | A token handed over IPC when the GUI starts or attaches to the daemon                                                                                                           |
| WebUI in a browser  | A one-time login URL printed or opened by `ah webui --open`, exchanged for an `HttpOnly`, `SameSite=Strict` session cookie                                                      |
| CLI and TUI (macOS) | Connection over the daemon's Unix socket. The daemon checks the peer's code signature from its audit token and accepts an Agent Harbor binary signed by the same team           |
| CLI and TUI (other) | A step-up grant obtained interactively, held by the daemon and referenced by a short-lived client token                                                                         |

A same-user process that is not an Agent Harbor binary can still get in by
completing a step-up. That requires the user, which is the visible friction
SDS-AREQ1 asks for.

### Step-up

A step-up grant is a short-lived (default 15 minutes) elevation bound to one
principal. Methods, configured by `step-up-methods`:

- **OS user presence:** Touch ID or the login password through
  `LocalAuthentication` on macOS, Windows Hello on Windows. Another process
  cannot fake it.
- **Passkey:** WebAuthn, the same backend as the vault's `passkey` unlock.
- **History passphrase:** the fallback on Linux, and required for `locked`
  sources.

A grant raises the principal's read budget and satisfies
`human-access = "step-up"`. Lifting masking is a separate, per-item grant with
its own small budget ([Display is disclosure](#display-is-disclosure)), so one
step-up does not unmask a whole conversation on screen.

### Read budgets

The daemon tracks content reads per principal in a sliding window: session
transcripts fetched, search snippets returned, bytes served. Defaults are sized
for interactive browsing. Over budget, content requests return
`step-up-required`. The UIs turn that into a prompt. An agent session never gets
a step-up: its budget is what its grant says. Budgets are separate from the
request-rate limiter, which counts requests, not content.

### Masking

Before content leaves the daemon, secrets are replaced with typed placeholders
(`[masked: api-key …1a2b]`). Masking reuses the detectors of
[Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md) plus high-entropy
token heuristics. Masking is applied server-side for every principal, so the
WebUI, Electron, TUI and CLI all show the masked form. A per-item unmask grant
returns that one value unmasked, for that principal only, for a short time
([Display is disclosure](#display-is-disclosure)). Agent sessions always get
masked content.

### Display is disclosure

The UIs are a read path like any other (SDS-AREQ12):

- **Display is charged like a fetch.** Showing a conversation, a message, a
  search result preview or a list row with content snippets is charged to the
  principal's read budget exactly as the API fetch of the same content would
  be. Over budget, the UI shows titles and metadata only, with the
  step-up prompt.
- **Unmasking is per item, short-lived and separately budgeted.** Step-up
  reveals one masked value (one secret in one message), not a whole
  conversation. The revealed value is shown for a short time (default 30
  seconds) and then masked again, and it is not left on screen when the view
  changes. Unmask grants have their own small budget (default 10 per hour),
  separate from the read budget. Copying a revealed value to the clipboard is
  audited, and the clipboard is cleared after a timeout where the OS allows it.
- **Capture exclusion is cheap friction, not protection.** Windows that show
  revealed secrets set `WDA_EXCLUDEFROMCAPTURE` on Windows
  (`SetWindowDisplayAffinity`) and `setContentProtection(true)` in Electron on
  macOS. On Windows this blanks the window in most capture APIs. On recent
  macOS versions ScreenCaptureKit-based capture is not reliably blocked by it,
  so it is weaker there. Neither stops a camera or a process that reads the
  window's memory. They are applied because they cost nothing and defeat
  casual screen scrapers.
- **OS capture permissions differ.** macOS requires the Screen Recording
  permission (TCC) for any process that captures other apps' windows, and the
  user sees and grants it. Wayland compositors require a portal consent
  dialog per capture session. Windows and X11 have no such gate: any process of
  the user can capture the screen silently. Budgets, masking and audit are
  therefore the controls that apply on every platform. The OS permission is an
  extra obstacle where it exists, and `ah health` reports which applies.
- **The screen activity archive does not launder content.** It excludes Agent
  Harbor windows by default, or, when the user opts in, stores their entries at
  the sensitivity of the source they show
  ([Screen-Activity-Archive.md § SAA-AREQ9](Screen-Activity-Archive.md#saa-areq9-the-archive-cannot-launder-agent-harbor-content-past-its-controls)).

### Audit

Every content read appends a record to the hash-chained policy decision log
(`crates/ah-local-db/src/policy_decision_log.rs`): principal, source and
partition, item ids, bytes, whether masking was lifted, and the grant used.
`ah audit data-sources` and the WebUI show recent reads. A burst near the budget
raises a notification through the notification channel.

## Planned Changes

- ✓ Fix the key-handling defects and hide Agent Harbor's state in all sandbox
  profiles (SDS1).
- ☐ Page-level encryption of the history and daemon databases
  ([Encrypted-Chat-History-Database.md § Planned Changes](Encrypted-Chat-History-Database.md#planned-changes))
  (SDS2–SDS4).
- ☐ Daemon authentication for data endpoints; session capability tokens for every
  session (SDS5).
- ☐ Step-up, read budgets, masking and audit (SDS6).
- ☐ Data-source configuration, the `data-sources` grant, and composition with
  repository routing, including custom providers (SDS7).
- ☐ The history conversation model, `ah history` CLI and `ah mcp history`
  server for agents, over the LLM-chat and session-history sources (SDS8).
- ☐ History adapters for team chat, personal messaging, e-mail, and forums and
  issue trackers (SDS9).
- ☐ Authenticated endpoints: protocol-aware brokers for databases and RPC
  services, with allowlists, dynamic approval, budgets and audit (SDS10).

Milestones: [milestones/2026-10-16-Sensitive-Data-Sources.milestones.org](../milestones/2026-10-16-Sensitive-Data-Sources.milestones.org).

## Open Questions

- **Custom provider identity.** The routing model's provider vocabulary is a
  closed enum without self-hosted endpoints. SDS-AREQ3 needs `custom:<id>`
  providers there too. The routing campaign (RAR4–RAR6) must decide whether to
  add it there or here.
- **Linux CLI step-up caching.** Without code-signature checks, a step-up grant
  held by a CLI client can be replayed by malware that reads the client's
  memory or token for the rest of the grant's lifetime. The proposal accepts
  this as bounded by the grant lifetime and the budget.
- **Masking false negatives.** Masking cannot find every secret. It is
  defence-in-depth behind authentication and budgets, not a guarantee.

## Key Integration Tests

Planned (see the milestones file for exact names):

- An unauthenticated loopback request for a transcript is refused. The same request with a GUI token succeeds and is audited.
- A session launched without a grant gets `403` for a source. One launched with the grant but an account outside the source's allowed set fails closed with `disjoint-data-source-policy`.
- After reading a source restricted to account A, a credential switch to account B is refused for that session.
- A sandboxed agent cannot open `daemon.sqlite` or the key file, and with network allowed still cannot reach the daemon port without its token.
- The third transcript fetch over a budget of two returns `step-up-required`. After a step-up it succeeds, unmasked.
- Paging through history in the WebUI with a scripted browser exhausts the read
  budget after the same amount of content as the equivalent API loop.
- A per-item unmask reveals one value, re-masks it after the timeout, and is
  refused beyond the unmask budget; each reveal and each clipboard copy appears
  in the audit log.
