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

| Component                                                         | Status | Notes                                                                                                                                                                                                                                                                          |
| ----------------------------------------------------------------- | ------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Chat/session history store and REST endpoints                     | ✓      | `/api/v1/chat-history/*` requires a data credential since SDS5; see [Current state](#current-state)                                                                                                                                                                            |
| Data-source configuration and grants                              | ⚠     | SDS7: implemented and verified on Linux; Windows does not hide directory sources yet ([as implemented](#data-sources-grants-and-routing-as-implemented-sds7))                                                                                                                  |
| Composition with repository provider/account routing              | ✓      | SDS7: the governing set, row-level switch and binding gates, the proxy switcher, forks; custom providers in the vocabulary ([as implemented](#data-sources-grants-and-routing-as-implemented-sds7))                                                                            |
| Sandbox hiding of data-source stores                              | ⚠     | Agent Harbor's state is hidden in every profile (SDS1); directory sources since SDS7 on Linux and macOS; mail and chat client stores since SDS9; personal browser profiles on Linux only (SDS28)                                                                               |
| Daemon authentication, session capability tokens                  | ✓      | SDS5: verified on Linux and, for the code-signature and Seatbelt parts, on macOS CI ([as implemented](#daemon-authentication-as-implemented-sds5))                                                                                                                             |
| Step-up, read budgets, masking, audit                             | ⚠     | SDS6: implemented and verified on Linux; the macOS and Windows user-presence prompts are pending CI ([as implemented](#step-up-budgets-masking-and-audit-as-implemented-sds6))                                                                                                 |
| Authenticated endpoints (database and RPC brokers)                | ⚠     | SDS10: PostgreSQL, HTTP, gRPC and `tls` brokers, implemented and verified on Linux; macOS type-checked only, no Windows sandbox path ([as implemented](#authenticated-endpoints-as-implemented-sds10))                                                                         |
| History conversation model, `ah history`, `ah mcp history`        | ⚠     | SDS8: per-source `/api/v1/history/*`, FTS5 search, sync cursors, the CLI, the MCP server and the live chat tools, verified on Linux through the real sandbox; macOS and Windows not run ([as implemented](#history-conversation-model-and-delivery-as-implemented-sds8))       |
| History adapters (Slack, e-mail, GitHub, exports, Apple Messages) | ⚠     | SDS9: the `messages`, `email` and `forums` sources, one partition per account, run by the daemon with vault credentials; verified on Linux against platform doubles (no live account); several platforms outstanding ([as implemented](#history-adapters-as-implemented-sds9)) |

## Requirements

Stated by the developer on 2026-10-16.

### SDS-REQ1: Defend against same-user malware harvesting the store, with balance

The threat to address is trojan-horse software running as the user that treats
Agent Harbor's data as a store of captured secrets and private context, either by
reading its files or by calling its APIs and driving its UIs. The risk is moderate
and the mitigations will never be perfect, so each control must buy real friction
for such software without making everyday use painful. Observed: a process
running as the user that is not an Agent Harbor binary, and holds no grant,
cannot read conversation content from the files or bulk-download it from the
API without a user-visible confirmation.

### SDS-REQ2: Data sources are resources a session either has or doesn't

Chat history, coding-session history, and the user's e-mail and messaging
history (Slack, Telegram and similar) are each a resource that is either
available in an agent session or not. Observed: a session launched without a
grant for a source gets no content from it on any path.

### SDS-REQ3: Sources can be restricted to providers, accounts, or self-hosted models

The user can restrict each source to specific LLM providers, specific accounts,
or self-hosted models. A self-hosted model is a custom provider: an LLM API URL.
Observed: a session whose LLM account is outside a source's allowed set cannot
read the source, and a session that has read it cannot later move to such an
account.

### SDS-REQ4: Sandbox profiles and these settings act in concert

Sandbox profiles, launch grants and per-source LLM restrictions compose into one
effective policy. No one of them can widen what another narrows. Observed: a
granted source stays unreachable when the session's sandbox profile hides it,
and a sandbox that allows the network still gives no path to a
source it was not granted.

### SDS-REQ5: The daemon grants agents scoped credentials

The daemon issues each session it spawns a credential that names the sources
granted to it. Data endpoints refuse callers that present neither such a
credential nor an authenticated human UI session, including on loopback.

### SDS-REQ6: Read budgets prevent a full dump; step-up raises them

The daemon limits how much content any one principal can read in a time
window. Exceeding the limit requires a step-up confirmation (2FA-like:
user presence or a password) before the budget is raised.

**Amended 2026-11-05 (proposed, pending approval by the operator).** The
operator decided, in these words:

> "The 'Confirm it is you to keep reading your history' screen is now hitting
> on every task transition. I think we should make sure this screen is not
> displayed when accessing data from the agent harbor app (the defensive
> mechanism was intended for third-party apps that try rapidly dump
> information). Going to a next task every second or so is perfectly fine user
> activity."

The Agent Harbor app's own reads, made by an authenticated first-party UI
session at human pace, never show the step-up prompt. They are charged to a
separate navigation budget, counted per page view, whose ceiling is sized for
continuous navigation. Over that ceiling a first-party read is paced
(`429 read-budget-exhausted` with a retry time), not prompted. Third-party
principals keep this requirement as written: exceeding their budget requires a
step-up, and agent sessions and REST credentials never step up. The design, its
alternatives and what it gives up are in
[§ First-party navigation](#first-party-navigation-proposed-sds-req6-amendment).

### SDS-REQ7: Credentials are masked in responses, on every surface

Responses mask secrets (API keys, tokens, passwords) found in content. A step-up
grant lifts the masking. The UIs show the masked form, so driving a UI and
scraping the screen yields no more than the API.

### SDS-REQ8: Optional password for every history access path

The user can configure every human access path to history to require a password
or equivalent step-up, not only the bulk paths.

### SDS-REQ9: Agents get search and clean transcripts, not extraction work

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

### SDS-REQ10: Other sensitive resources are modelled as directories

Resources other than communication history are modelled as directories for
now, for example a notes vault, a finance folder, or exported documents. A
directory source is hidden from every session unless granted, and the same LLM
governance applies to it. Rationale: a directory plus the agent's own
intelligence covers nearly everything else, without per-format adapters.
Observed: a session
without the grant cannot list or read a directory source, and a
granted one sees it at its usual path, read-only unless granted write access.

### SDS-REQ11: Authenticated endpoints: the harness holds the credential, the agent sends the queries

A session can be handed a port to a database or an RPC service. The harness
authenticates to the service and the agent only issues queries or calls over
the port. Rationale: agents need to work with credentialed services without
ever holding the credential. Observed: a granted session queries a database
through a local port, while the credential appears nowhere in the session's
environment, files or traffic.

### SDS-REQ12: Whatever the UI displays is assumed to be extracted

`[status:proposed]`

Same-user malware is assumed to be able to capture the screen and run OCR on
it, so anything an Agent Harbor UI displays can be extracted. The goal is not
to prevent that, which is impossible on an ordinary desktop, but to make a
**full extraction** slow, visible and incomplete: displaying content costs read
budget like fetching it, secrets stay masked unless a step-up lifts masking for
the grant, and every reveal is audited. Observed: an automated loop that pages
through the history in the GUI exhausts the principal's read budget at the same
point as the equivalent API loop, and gets masked secrets throughout.

**Amended 2026-11-05 (proposed).** A first-party UI session is not held to the
third-party budget, so the observation above holds for third-party principals
only. A same-user loop that drives the app's own UI session is held to the
first-party navigation ceiling instead: it is still charged per page view,
still gets masked secrets, and is still audited, but it reaches the ceiling
without a step-up prompt. The same-user threat is therefore bounded by that
ceiling and the audit alert, not by the prompt, for a process that uses an
app launch path. See [§ First-party navigation](#first-party-navigation-proposed-sds-req6-amendment).

### SDS-REQ16: A sandboxed macOS workload cannot read the user's Keychains

_Approved 2026-12-01 by ZK (measure the Keychain reach against a throwaway -dev item)._

No macOS sandbox profile lets a workload read the user's Keychains: the
directory `~/Library/Keychains` of the account (from the password database)
and of `HOME` is denied to every profile `ah agent start` and `ah sandbox`
launch, network allowed or not. The daemon key and Agent Harbor's other
secrets are items of the file-based login Keychain, and a workload can run
`security` or `ah` itself, which the items' access lists trust, so hiding the
Agent Harbor state directories is not enough. Rationale: with the key in
reach, a workload could decrypt `daemon.sqlite` without any grant, which
would defeat SDS3 on macOS, and release keying on macOS is switched on only
when the key is out of reach. A workload loses Keychain-backed helpers with it
(git's Keychain credential helper, `gh`'s token); an agent's own login is projected into
its managed home as a file, so the agents are unaffected. Observed (measured
2026-12-01 on m3, macOS 26.5.1, against an item of a throw-away `-dev` Keychain
created beside the login Keychain and deleted afterwards; the login Keychain
and the real `agent-harbor.*` items were not touched): before the change, an
`ah agent start` workload with the network allowed read the item and could
open the Keychain file, and with the network denied it could still open the
file but not read the item; `ah sandbox` reached neither, because its profile
already denied `$HOME/Library/Keychains`. After the change, no cell reads the
item or opens the file. Test: `ah-cli`
`macos_sandbox_agent_harbor_state::a_keychain_item_is_out_of_a_sandboxed_workloads_reach`
(ignored by default: it writes into `~/Library/Keychains`) and
`sandbox::tests::user_keychains::every_macos_profile_denies_the_users_keychains`.

## Current state

What exists today, stated plainly so the planned work is measured against it:

- `GET /api/v1/chat-history/sessions/:id` returns decrypted transcripts.
  Before SDS5 the tenant middleware granted tenant zero with role `owner` to
  every caller when neither `AH_API_KEY` nor `AH_JWT_SECRET` is set, the
  default for a loopback daemon. Since SDS5 the data endpoints refuse that
  path and require a session token, a UI credential or a validated REST
  credential ([as implemented](#daemon-authentication-as-implemented-sds5)).
  Since the Fleet-Session-Archive FSA5 follow-up the session search
  (`/api/v1/search/sessions`, `/api/v1/sessions/{id}/excerpt`) is a
  `session-history` data endpoint too. The rest of the loopback REST API still
  takes it, including a session's `/events`, `/conversation` and `/recording`
  routes, which serve one recording's events.
- Since SDS6 every content read through those endpoints is charged to the
  principal's read budget, masked, and recorded in the hash-chained audit log;
  a human over budget, or reading a `human-access = "step-up"` source, steps up
  first ([as implemented](#step-up-budgets-masking-and-audit-as-implemented-sds6)).
  The CLI's `ah chat-history` reads still open the store directly outside a
  session. Since Fleet-Session-Archive FSA11 a multi-tenant server charges,
  masks and audits its session search too, per organization and user
  ([§ "Read budgets on a multi-tenant server"](#read-budgets-on-a-multi-tenant-server)).
- Since SDS8 agents read history only through the daemon, one source at a
  time: `ah history`, `ah mcp history` and the live chat tools call
  `/api/v1/history/*` with the session's token, and the conversation model
  sits behind a store seam SDS3 replaces
  ([as implemented](#history-conversation-model-and-delivery-as-implemented-sds8)).
- Since SDS1 the history master key is read from the OS store first and is
  kept only there on macOS and Windows; Linux uses a `0600` key file only when
  configured or without a Secret Service. There is no fallback key: history
  endpoints answer `503 history-unavailable` when the key cannot be loaded. See
  [Encrypted-Chat-History-Database.md § Key storage](Encrypted-Chat-History-Database.md#key-storage)
  and § Known Defects.
- Since SDS1 every sandbox profile hides Agent Harbor's own state: the daemon
  and CLI databases, key files, `recordings/` and the credential `vault/`
  (since 2026-11-13 also the credential registry's `credentials/keys/` and
  `credentials/temp/`, and the remote-server API keys `keys/*.apikey` beside
  the user configuration; since 2026-11-25 on Linux and macOS also the
  daemon's `daemon.sock`, `acp.sock` and `server.pid` in each state root,
  and since 2026-11-27 the Background Process's `ah-background.sock` and
  `ah-background.lock` beside them)
  (`crates/ah-domain-types/src/agent_harbor_state.rs`; see
  [Session availability](#session-availability-three-conditions-all-required)).
  Since SDS9 the local stores of the mail and chat clients are hidden too
  ([as implemented](#history-adapters-as-implemented-sds9)).
- On macOS, a sandbox profile with networking enabled could reach the daemon's
  loopback port, because the Seatbelt network rule was all or nothing. Since
  SDS5 the default launcher denies the daemon's main REST port in such
  profiles (pending macOS CI).

## Design

### Data sources

A data source is a named store the daemon can serve content from:

| Kind               | Content                                                                                                            |
| ------------------ | ------------------------------------------------------------------------------------------------------------------ |
| `llm-chat-history` | Web LLM conversations (backfilled or interactive) and `ah ask` consultations                                       |
| `session-history`  | Coding-session transcripts, events, `.ahr` recordings                                                              |
| `messages`         | Team chat and personal messaging read by the history adapters (Slack, Discord, Telegram, WhatsApp, Apple Messages) |
| `email`            | Mailboxes read by the history adapters (Gmail, Outlook, IMAP)                                                      |
| `forums`           | Forum, issue-tracker and code-review threads read by the history adapters (GitHub, GitLab; SDS9)                   |
| `directory`        | A directory tree on the host (notes, documents, exports), served by the sandbox, not the daemon                    |
| `endpoint`         | A database or RPC service reached through a harness-authenticated local port                                       |

A source can be **partitioned by account**, so that, for example, the history of
a company LLM account and a personal one, or a work mailbox and a private one,
carry different policies. A partition is addressed as `<kind>:<partition>`, where
the partition is the provider account or mailbox (`llm-chat-history:gemini:alice@corp.example`).
A partition inherits its source's policy and may only narrow it.

### Who holds the history vault's keys

The history of the `llm-chat-history` source is readable wherever the keys
that open it are held. The holders:

- **Each host's own keys.** A host's history key and daemon key stay in its
  OS store, or in the key file its policy allows
  ([Encrypted-Chat-History-Database.md § Key storage](Encrypted-Chat-History-Database.md#key-storage),
  [§ Who loads the daemon key](Encrypted-Chat-History-Database.md#who-loads-the-daemon-key)).
  They never leave the host.
- **Every device of the user's vault.** Each device enrolled in the vault
  holds the UMK, which unwraps the vault's identity keys, so each can open a
  history bundle sealed to the vault
  ([Encrypted-Chat-History-Database.md § Moving history between devices](Encrypted-Chat-History-Database.md#-moving-history-between-devices-ah-chat-history-export--import),
  "Recipient: the vault, not a device").
- **The hub, as a device of the vault** (HSS-REQ10,
  [Hub-Synced-Session-Search.md](Hub-Synced-Session-Search.md#hss-req10-the-hub-joins-the-history-vault-as-a-device)).
  A hub that indexes synced chats holds the vault's identity keys, opens the
  sealed bundles it is sent and indexes their chats in plaintext, so it can
  read every chat synced to it. It refuses a bundle of another vault, and
  every bundle while its vault is locked or absent, and then writes
  nothing. At rest the chats it stores are protected only by its disk
  encryption (LUKS2 under HA). The reads of those chats on the hub are
  governed as every read of the source is, by authentication, budgets,
  masking and audit (below). _Approved 2026-12-08 by ZK (does the hub
  join the history vault as a device)._

Each database key, the hub's included, needs an escrow outside its
database's directory before any at-rest conversion runs
([SDS-REQ15](Encrypted-Chat-History-Database.md#sds-req15-a-database-key-is-escrowed-outside-its-databases-directory-before-a-conversion-runs)).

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
allowed-accounts = ["custom:home-llm"]   # only the self-hosted model may read it; the session's egress is confined to match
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

### Secret files a setting names

A setting may name a file that holds a key, a token, a passphrase or a
credential: `[servers.<name>] api-key-file`, `[[llm-provider]] api-key-file`,
`AH_VAULT_PASSPHRASE_FILE` and others. The file can be anywhere the person
chose, so the set of such files is a rule, not a list of paths
(`ah_config_types::secret_files`):

- **Configuration keys.** Every key of the configuration it is given, at
  any depth, whose name ends in `file` or `path` and holds one of the words
  `key`, `token`, `secret`, `passphrase`, `password`, `credential` or
  `credentials` (`-` and `_` alike), and `remote.key`. A CA certificate
  (`ca-cert-file`) is not a secret file.
- **The enrollment registry.** Each enrollment's `identity-key` in the
  registry `ah login` writes, which is not part of the configuration.
- **Variables.** Those the daemon, a server or the launcher reads outside
  every sandbox (`AH_API_KEY_FILE`, `AH_VAULT_PASSPHRASE_FILE`,
  `AWS_SHARED_CREDENTIALS_FILE`, …), and those the launch passes to the agent
  (`ANTHROPIC_API_KEY_FILE`, `OPENAI_API_KEY_FILE`, `GH_TOKEN_FILE`, …). Unit
  tests hold the rule and both lists against every `…_file` and `…_path`
  field of the configuration types and every such variable name in the code:
  a new one is matched, listed, or excluded with its reason.
- **Expansion.** A value is expanded as its reader expands it: `~` and `~/`
  for the server catalog, the LLM provider presets and the forge import;
  `~/` only for the semantic index; nothing for the rest. The home is the
  person's, never an agent's managed home.
- **Hard links.** A file with more than one name is reported by the names of
  its settings and the count of names, never by its path or content.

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
allowed-providers = ["anthropic", "google", "custom:home-llm"]
allowed-accounts = ["claude:personal", "google:corp"]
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
  (SDS-REQ8). `locked` means the source key is wrapped by the user's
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

**Egress of a governed source.** A source whose `allowed-accounts` or
`allowed-providers` narrows the LLMs that may read it is granted only to a
session whose sandbox profile confines network egress to those LLMs' endpoints
and an explicit allowlist. A grant to a session with wider egress is refused,
naming the source and the profile, unless the grant carries
`accept-open-egress = true`. That flag is shown at the grant and audited with
it, and it says that the session can send the source's content outside its
allowed LLMs. This is how SDS-REQ4's "no one of them can widen what another
narrows" holds for egress: the sandbox profile cannot widen, through the
network, what the source's LLM governance narrows. ☐ Not built (SDS29 in the
[milestones](../milestones/2026-10-16-Sensitive-Data-Sources.milestones.org)).

**The sandbox removes every other path.** All profiles hide a
`sensitive-data` path set:

- Agent Harbor's state: the daemon database (`daemon.sqlite`) and CLI state
  database (`state.db`) with their SQLite companions, the key files
  (`chat-history.master.key`, `sandbox-capability.key`), the vault, recordings,
  the credential registry's key files (`credentials/keys/`) and its login
  acquisition directory (`credentials/temp/`), and the
  remote-server API keys `ah server add` stores beside the user configuration
  (`keys/<name>.apikey`, in every directory a user `config.toml` can live in).
  A stored key authenticates as the user to a model provider or to an Agent
  Harbor server, outside the governed path; the daemon and the launcher read
  them outside the sandbox, and a session gets an account only by projection.
  ✓ Delivered by SDS1 on Linux (sandbox-core masks each existing entry, and
  since 2026-11-27 each state root whole),
  macOS (Seatbelt deny rules) and Windows (the AgentHarborFS blacklist, and on
  the host's own paths access-control denies against the sandbox's restricted
  token, each state root whole, since SEC-699:
  [Local-Sandboxing-on-Windows.md § 5.3.1](Sandboxing/Local-Sandboxing-on-Windows.md#531-agent-harbors-state-on-the-host-is-hidden-by-the-kernel)),
  and in every resolved `SandboxSpec` (`resolve_sandbox_spec` step 6). The set names
  entries inside Agent Harbor's directories, not the directories, so the
  daemon socket under `$AH_HOME` stays reachable (until 2026-11-25, see the
  note below), and a session's own
  read-write `recordings/<session>/artifacts` carve-out stays writable.
  _Note (2026-11-25):_ on Linux and macOS the set also names the daemon's
  endpoints in every state root, `$AH_HOME` included: its control socket
  (`daemon.sock`), its ACP socket (`acp.sock`) and its PID file
  (`server.pid`). The reason above for leaving the root's socket reachable no
  longer holds. A sandboxed workload is handed only the task-manager socket
  (☐ planned, [SBP-REQ8](Sandbox-Profiles.md#sbp-req8-whether-a-sandboxed-agent-may-start-or-steer-sessions-is-a-permission-of-its-profile):
  also a socket of the launcher's that passes on only the requests its profile
  allows),
  and an `AH_HOME` daemon binds that socket in its own
  `$AH_HOME/run/task-manager/` leaf, which the launch carries
  ([Auto-Daemonization.md](Auto-Daemonization.md) AD-REQ10); the root still
  holds the transition path `task-manager.sock` for older clients, which is
  left visible on macOS. A workload that could connect to a visible
  `daemon.sock` (an `AH_HOME` such as `~/.agent-harbor`, which no hidden
  directory covers) could ask the daemon to repoint the MCP configuration of
  every session it prepares next. On Linux the entries were covered like the
  others above, so only while they existed when the sandbox started: a daemon
  that started, or restarted, after that bound sockets the sandbox did not
  cover. Since 2026-11-27 the Linux sandbox hides each state root itself
  behind an empty tmpfs (the daemon's socket fallback directory
  `~/.local/share/agentharbor` counts as one, and so does the launch's
  daemon directory when it lies in a root; the launcher creates a missing
  root first, unless another user owns its location or the location is not
  writable) and carries across only what the launch hands the workload in it
  (the `run/task-manager/` leaf, or the transition socket alone when that is
  the socket the launch hands over; the agent's managed home;
  `$AH_HOME/config.toml`), so it covers an endpoint whenever the daemon binds
  it. Roots and carried paths are compared with symbolic links resolved. The
  set also names the Background Process's `ah-background.sock` and
  `ah-background.lock` beside `server.pid` since that date. `/`, a root the
  launch grants itself, a root that is the user's `HOME` or contains it, an
  `AH_HOME` that is the workload's `HOME`, a root the launcher skipped, and a
  daemon directory outside every root keep the entry-by-entry hiding, so an
  endpoint created in one of them after launch is visible. Also not covered:
  an endpoint an override moves out of the state roots (`AH_SOCKET_DIR`,
  `AH_DAEMON_CONTROL_SOCK`, `--control-sock`, `AH_DAEMON_PID_FILE`,
  `AH_BACKGROUND_LAUNCHER_SOCK`, `AH_BACKGROUND_INSTANCE_LOCK`), the
  `/tmp/io.agentharbor` socket fallback when the private `/tmp` is disabled
  (`tmpfs_size = "0"`), a daemon directory inside a carried path (logged), a
  root the host renames or removes during the session, and late scoped
  directories in a carried `run/task-manager/`
  ([Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
  §5.2, §5.4.1). On macOS the
  Seatbelt deny rules also refuse a Unix-socket connect to each hidden path,
  with the network allowed too. Windows, whose control socket cannot attest
  its peer, is unchanged. The control socket refuses the same requests to a
  sandboxed peer on its own ([Halt-Discovery.md § "Investigation of silent
  sessions"](Halt-Discovery.md#investigation-of-silent-sessions)), so either
  half closes the path. Tests:
  `test_sandbox_hides_the_daemon_endpoints_of_a_visible_state_root`,
  `test_sandbox_hides_daemon_endpoints_bound_after_it_starts`,
  `test_sandbox_hides_a_root_whose_transition_socket_it_carries`,
  `test_sandbox_hides_state_roots_absent_at_launch`,
  `test_sandbox_hides_a_symlinked_state_root_whole_and_carries_resolved_grants`
  and `test_sandbox_keeps_a_daemon_directory_outside_the_state_roots_visible`
  (sandbox-core, Linux),
  `the_default_sandbox_hides_the_daemon_endpoints_of_a_visible_ah_home`
  (`crates/ah-cli/tests/macos_sandbox_agent_harbor_state.rs`, macOS) and
  `test_a_sandboxed_launch_cannot_reach_the_endpoints_of_a_visible_ah_home_daemon`
  (`tests/e2e-tests/launcher-commands/tests/launcher_acp_recorded_route.rs`,
  Linux, a real `AH_HOME` daemon).
  With the daemon database hidden, a session's notification readers (its
  hook, Active Proxy note, own monitor and TUI injection) reach its queue
  only through the drain endpoints the launcher binds outside the sandbox:
  `ah agent start`'s sandbox arms and `ah sandbox --session-id` do so on
  Linux and macOS alike ([Agent-Notification-Channel.md § "Who hosts
  it"](Agent-Notification-Channel.md)).
- The local stores of the mail and chat clients the adapters use.
  ✓ Delivered by SDS9 in the same set (`crates/ah-domain-types/src/client_stores.rs`,
  joined in `agent_harbor_sensitive_paths_on_host`), and the exports and
  stores a history account names are hidden like a directory source the session
  is not granted ([as implemented](#history-adapters-as-implemented-sds9)).
- The person's web browser profile directories, on every platform (on Linux
  Firefox's and its forks' profiles, Chromium's, Chrome's, Brave's, Edge's,
  Vivaldi's and Opera's user data directories, GNOME Web's and qutebrowser's,
  with their Flatpak and Snap homes; on macOS and Windows the same browsers'
  profile and user data directories, and Safari's data on macOS), each hidden
  whole: their cookie stores hold the
  signed-in WebUI's `ah_ui_session` cookie, which reads every session's
  history here, and the person's sessions with every other site. Browser
  caches and the browsers automation tools download (Playwright's
  `~/.cache/ms-playwright`) stay visible, so an agent can run a browser, just
  not on the person's own profile. _(Operator decision of 2026-11-19, relayed
  by fm-mgr, recorded in Department SaaS Connectors M6; in the same set, `crates/ah-domain-types/src/browser_stores.rs`, joined in
  `agent_harbor_sensitive_paths_on_host`; the list is in
  [Local-Sandboxing-on-Linux.md § 5.2](Sandboxing/Local-Sandboxing-on-Linux.md).
  Wording agent-proposed, needs the SDS owner's acknowledgement.)_

The daemon's loopback port is reachable from a session only through the
session's capability token. On Linux this is the existing per-port exception.
On macOS the Seatbelt network rule gains a loopback-port carve-out, and
profiles without network get only the daemon's Unix socket. A profile cannot
un-hide the `sensitive-data` set. That is the "act in concert" rule of
SDS-REQ4: grants decide what the daemon serves, and the sandbox guarantees the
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
SDS-REQ1 asks for.

#### Daemon authentication as implemented (SDS5)

The decisions below settle what the table above leaves open. They are
implemented in `crates/ah-rest-server/src/data_auth.rs` (the REST side),
`crates/ah-server/src/rpc/server.rs` (credential minting on the control socket)
and `crates/ah-ipc/src/peer.rs` with `crates/ah-ipc/src/codesign.rs` (peer
attestation).

**Data endpoints.** A data endpoint is a REST path that serves content of a
data source. Today these are `/api/v1/chat-history` and everything under it,
which serves two sources at once: `llm-chat-history` and `session-history`;
and `/api/v1/account-limits` and everything under it, which serves the
`account-limits` source (account names, plan tiers and credential expiry;
[Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) § REST API).
The `GET` and `HEAD` requests of `/api/v1/credentials` and everything under
it are data endpoints of the same `account-limits` source: since
Account-Limits-Dashboard AL7 they serve the daemon's credential registry
(account names, credential kinds and expiry, enrolled factor labels,
browser-session origins and each account's `limits_summary`), the same
account data as `/api/v1/account-limits`, and a separate source would grant
the same names twice. The `GET` and `HEAD` requests of the session search,
`/api/v1/search/sessions` and `/api/v1/sessions/{id}/excerpt` (exactly these
two paths, so no other route under `/api/v1/sessions/` is classified), are
data endpoints of the `session-history` source: they serve the full text of
every recorded session through the session index, the coding-session entries
of the chat history store
([Fleet-Session-Archive.md](Fleet-Session-Archive.md) §4). Their reads are
charged, masked and audited as SDS6 describes for the history reads, a search
as one snippet per hit and an excerpt as one transcript, in both deployment
modes: a multi-tenant server applies the same defenses per organization and
user ([§ "Read budgets on a multi-tenant server"](#read-budgets-on-a-multi-tenant-server),
Fleet-Session-Archive FSA11). The session's other
routes (`/events`, `/conversation`, `/recording`) are not data endpoints yet
and keep the tenant-zero path (Current state). A request with any other
method on the credentials tree is not a
data endpoint: it keeps the owner model of
[Credential-Automation.md](Credential-Automation.md) M12, and the daemon's
registry-backed provider refuses every such action (`400`). A data credential
admitted on these reads carries the cooperative `X-User-Id` as its owner, as
the unauthenticated single-user path does, because the M12 handlers scope by
it. Every future source endpoint registers its path prefix, sources and, for
a read-only tree, the read methods in the same classifier
(`data_endpoint_sources`). On a single-user daemon a data endpoint
accepts only these credentials, and answers `401` with problem type
`data-auth-required` when none is present:

| Credential                              | Principal     | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| --------------------------------------- | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `Authorization: AhSessionToken <token>` | Agent session | Accepted only when the token lists **every** source the endpoint serves (both, for the unified chat-history endpoint; at least one on the per-source history tree of SDS8, which then serves only what the token lists); otherwise `403 data-source-not-granted`                                                                                                                                                                                                                                                                                                                |
| `Authorization: AhUiToken <token>`      | Electron GUI  | Minted over the control socket (below). Also decides connector proposals on a single-user server (operator decision Q, Department-SaaS-Connectors.md § Approval Proposals)                                                                                                                                                                                                                                                                                                                                                                                                      |
| Cookie `ah_ui_session`                  | WebUI         | Set by the one-time login exchange; accepted on data endpoints only, for `GET` and `HEAD` only (and on the two account limits refresh `POST`s with `Sec-Fetch-Site: same-origin` and `X-AH-Requested-With: webui`, pending the SDS owner's decision: Account-Limits-Dashboard.md § Open Questions 1), and refused when `Sec-Fetch-Site` is present and is neither `same-origin` nor `none`. Under the same two headers it also decides connector proposals on a single-user server (operator decision Q); the sandbox hides the browser profiles that keep a copy of it (above) |
| `ApiKey` or `Bearer` REST credential    | REST client   | Only when REST authentication is configured (`AH_API_KEY`, `AH_JWT_SECRET`), so the tenant middleware has validated it. Without it such a header proves nothing and is refused                                                                                                                                                                                                                                                                                                                                                                                                  |

An `AhSdkToken` is not a data credential: it names a task, not granted
sources, and the SDK route allowlist already refuses data endpoints. A
multi-tenant deployment keeps its own authentication (hosted cookie, JWT),
which never falls back to tenant zero; it refuses the three local credentials
above. Its data principal is the REST caller the tenant middleware
authenticated, which the session search attributes to the caller's
organization and user
([§ "Read budgets on a multi-tenant server"](#read-budgets-on-a-multi-tenant-server)).

**Session capability token.** The daemon signs it with the same deployment key
as SDK tokens (`SdkTokenIssuer`, HS256), under its own scope `session`, so
neither token is accepted as the other. Claims: the session id (`sid`), the
granted sources (`sources`) and `exp` (30 days, the SDK ceiling). It expires
with the session: a request is refused once the session record is missing or
in a terminal status. The REST executor injects it into every session it
launches locally, as `AH_SESSION_TOKEN`, together with
`AH_DAEMON_SESSION_URL` (the session listener, below). Since SDS7 `sources` is the
session contract's `data-sources` grant restricted to the sources the
configuration offers to agents; without a contract or grant it is empty, so
the token reaches no content ("unset grant grants nothing"). Inside the agent's
sandbox the token is carried explicitly, like `AH_SESSION_ID`.

**UI credentials are minted only over the control socket.** Loopback TCP is
reachable by every local user and by browser pages, so no HTTP route mints a
credential. A client asks the daemon's control socket (`MintUiCredential`) for
a **login code** (single use, valid 120 seconds), a **GUI token** (valid 12
hours), or a **connection-bound GUI token**: a GUI token that the daemon
revokes as soon as the control-socket connection that minted it closes,
however the client ends (exit, error, Ctrl-C, a kill). A short-lived CLI
reader of a data endpoint (`ah credentials status`) holds that connection
open while it runs and asks for this kind, so no run leaves a live token
behind; a 12-hour token per run would let a script that polls every 10
seconds reach the daemon's cap of 4096 outstanding UI secrets, after which
every mint is refused and the WebUI and GUI cannot sign in. The daemon answers only a peer that attests unsandboxed
(`ah_ipc::PeerProcess::sandbox_attestation`: the daemon's PID namespace on
Linux, no Seatbelt profile on macOS), which keeps sandboxed agents, which can
reach the control socket, from minting one. On macOS the peer must also pass
the code-signature check below. Windows cannot attest a named-pipe peer yet
(`issues/2026-10-13-windows-cannot-attest-a-recorder-control-peer.org`); there
the pipe's owner-only access is the boundary until it can. The daemon keeps
only SHA-256 digests of the secrets it issued, in memory, so a daemon restart
signs every UI out. The connection loop likewise keeps only the digests of
the connection-bound tokens it must revoke.

- **WebUI.** `ah webui --open` mints a login code and opens
  `/api/v1/auth/ui-login?code=…`. The exchange consumes the code, sets
  `ah_ui_session` with `HttpOnly; SameSite=Strict; Path=/` (no `Secure`, since
  the loopback daemon speaks plain HTTP) and redirects to `/`, with
  `Cache-Control: no-store` and `Referrer-Policy: no-referrer`. The browser
  is given the link through an owner-only HTML file that redirects to it,
  because a launcher's command line is readable by every local user, and the
  request log records the path only, never the query. `ah webui
--login-url` prints such a URL instead, for a browser on another display;
  plain `ah webui` still prints the bare URL. A WebUI that has not signed in
  gets `401 data-auth-required` from the history endpoints, and its history
  sidebar then shows a notice that names `ah webui --open` instead of an
  empty list.
- **The cookie and other loopback ports.** Browsers do not isolate cookies by
  port ([RFC 6265 § 8.5](https://www.rfc-editor.org/rfc/rfc6265#section-8.5)),
  and `SameSite` treats every port of `127.0.0.1` as one site. So a page served
  by any other listener on the same loopback host receives `ah_ui_session`
  with its own requests, and the browser would attach it to that page's
  requests to the daemon. The daemon refuses the cookie on a request whose
  `Sec-Fetch-Site` ([Fetch Metadata](https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header))
  is `same-site` or `cross-site`: the WebUI's own requests are `same-origin`,
  and a URL the user opens directly is `none`. That stops such a page from
  reading through the user's browser. It does not stop a server on another
  loopback port, run by another local user, from keeping the cookie the
  browser sent it and replaying it. That needs a cookie bound to the port,
  which plain-HTTP loopback cannot have; the session expires after 12 hours
  and with every daemon restart, and SDS6 adds an audit record of each read.
- **Electron GUI.** The main process runs `ah webui --gui-token`, reads the
  token from the child's stdout pipe (never logged), and adds
  `Authorization: AhUiToken …` to the requests its window sends to the daemon's
  data endpoints (`session.webRequest.onBeforeSendHeaders`). The token never
  enters the renderer. The listener belongs to the whole Electron session,
  which the browser-automation windows (third-party sites) can share, so it
  adds the token only to requests from the GUI window's own web contents.

**macOS peer code signature.** On an accepted control-socket connection the
daemon reads the peer's audit token (`LOCAL_PEERTOKEN`), resolves it to a
`SecCode` (`SecCodeCopyGuestWithAttributes` with `kSecGuestAttributeAudit`)
and validates it against the requirement `anchor apple generic and certificate
leaf[subject.OU] = "<team>"`, where `<team>` is the daemon's own team
identifier. An unsigned or ad-hoc-signed daemon (a developer build, or the
Nix-built app) has no team; it then accepts a peer whose signature is valid
and that either runs **the daemon's own code** or is the **same-build CLI**
recorded beside it (below). Own code means equal code-directory hashes
(cdhash, `kSecCodeInfoUnique`), each read after `SecCodeCheckValidity`
accepted that side: the peer's running code and the daemon's own. It does
not compare paths. One build often lives at several paths (a Cargo target
directory holds `debug/ah` and a byte-identical `debug/deps/ah-<hash>`,
which are two files once a copied target directory breaks their hard link;
a copied or symlinked build), and a path rule refused the daemon's own
build started from another of them
(`issues/2026-11-25-an-unsigned-daemon-refuses-its-own-build-run-from-another-path.org`).
The cdhash is the identity the kernel validates running code against, so
the rule is at least as strict as the path rule: a different build is
refused, a file rebuilt in place at the daemon's path is refused, and a
daemon whose own executable was replaced on disk after it started fails its
own validity check and admits nothing. A byte-identical copy elsewhere is
admitted; it is the same code, which the daemon's user could start from the
original anyway. Only credential-minting
requests require the check: the other control-socket requests are also made by
agents inside sandboxes, which run the same signed binary and are told apart
by the sandbox attestation instead. Since SDS8 the CLI reads history over REST
(`ah history`) with a connection-bound GUI token minted the same way.

**Same-build CLI (unsigned daemons).** A host that pins the flake by revision
runs two Agent Harbor executables of one revision: the app's bundled
`Contents/Resources/cli/ah`, which is usually the daemon, and the standalone
`ah` package on `PATH` (`<store>/bin/ah`, a wrapper that `exec`s
`<store>/bin/.ah-wrapped`). They are different files with no team identity,
so the own-code rule alone refuses every daemon-backed command the
standalone CLI runs (`ah credentials status`). Neither signing key nor
team can be made available to a sandboxed Nix build, so the trust comes from
the build instead:

- The app derivation writes `Contents/Resources/cli/same-build-cli`, a record
  of the standalone CLI of the same revision: its exact executable path
  (`packages.aarch64-darwin.ah`'s `bin/.ah-wrapped`) and its **cdhash**, the
  hash of its code directory that macOS uses as the identity of running code,
  computed at build time from that very file
  ([Packaging § Same-build CLI](Packaging.md#same-build-cli)).
- The daemon reads the record from the directory of its own executable. It
  must be a regular file (not followed through a symlink), owned by root or
  by the user that both runs the daemon and owns its executable, writable by
  neither group nor others, in the strict
  `format=1` / `executable=` / `cdhash=` form; otherwise the record is
  reported as unusable and nothing extra is trusted. No record (every
  non-Nix build) leaves the own-code rule as it was.
- A peer is admitted when its resolved executable path equals the recorded
  path as a whole (no prefix match, symlinks resolved on both sides) **and**
  the cdhash of its running code (`kSecCodeInfoUnique`, read after
  `SecCodeCheckValidity` accepted the peer) equals the recorded cdhash.

Trust is to one recorded file, never to a location: any local user can
add new paths to the Nix store, so "anything under `/nix/store`" would
admit arbitrary code, and the cdhash also refuses a different build at the
recorded path. Whoever can write an accepted record can also replace the
daemon executable beside it, so the record gives no one a new way in.
Neither binary of an ad-hoc-signed pair has the hardened runtime, so a
process of the daemon's own user can still start either one with
`DYLD_INSERT_LIBRARIES` and run its code under an accepted identity. The
own-code rule always had that limit, and the record extends it to a
second file rather than widening it; only a Developer ID build with the
hardened runtime (and the team requirement) closes it. A team-signed
daemon ignores the record; it keeps requiring
its own team. The trust is one-directional: a standalone `ah` running as the
daemon cannot know the cdhash of an app built after it, so it still accepts
only itself, and the app's bundled CLI is refused credentials by it. The rule
is implemented once, in `crates/ah-ipc/src/codesign/same_build_cli.rs`
(`attest_unsigned_peer`); `crates/ah-ipc/src/codesign.rs` supplies the
paths and both code-directory hashes from the Security framework. The own-code half is
tested against the kernel by
`crates/ah-server/tests/ui_credential_same_build_peer.rs`: the same test
binary, started through a symlink, a hard link, the
`/System/Volumes/Data` spelling of its path and a byte-identical copy, gets a UI
credential, and `/usr/bin/nc` is refused. The alternative of making
the standalone CLI hand every daemon-backed command to the app's bundled CLI
was rejected: it would make the CLI a user pinned depend on whatever app
happens to be in `/Applications`, which can be another revision.

**Session listener: the only daemon port a sandbox reaches.** The rest of the
loopback REST API still takes the tenant-zero path, so exposing the daemon's
main port to a sandbox would expose all of it (the defect the
`test_sandbox_reaches_only_the_host_loopback_ports_it_names` test records). The
daemon therefore serves the same application on a second loopback port that
accepts only `AhSessionToken` (on data endpoints, the live chat tools,
the browser handoff routes of
[Browser-Command.md § From inside a sandbox](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)
and, ☐ pending, the Manager conversation routes a session asks on for
`ah manager ask`:
[REST-Service/API.md → Manager Conversations](REST-Service/API.md#manager-conversations))
and `AhSdkToken` (on SDK routes) and refuses every other request with `401`.
Behind the gate every route takes the main port's layers, the notification
routes included, so an SDK token there is held to the SDK route allowlist. Its gate verifies each
token's signature, expiry and scope itself rather than only its scheme, so
what the port admits never depends on a later layer recognizing the header;
a scheme with no token after it is no token. `AH_DAEMON_SESSION_URL` names
it.

- **Linux.** When the sandbox has a slirp uplink, the session listener's port
  joins the launch's host loopback ports (the per-port exception), and
  `AH_DAEMON_SESSION_URL` is rewritten to the slirp host address. Without an
  uplink the session reaches the daemon only through its Unix sockets, and
  the variable is not passed.
- **macOS.** A profile with network gains
  `(deny network-outbound (remote ip "localhost:<port>"))` for the daemon's
  main REST port after `(allow network*)`, so of the daemon's ports only the
  session listener stays reachable. A profile without network keeps
  `(deny network*)` and reaches the daemon only through its Unix sockets. The
  rule is applied by the default Seatbelt launcher (approach 2); the
  chroot-based approach 1, opt-in through `AH_MACOS_SANDBOX_APPROACH=1`, does
  not carry it yet.

**What SDS5 does not stop.** A same-user process can run `ah webui
--login-url` itself (a confused deputy on every platform, and with a signed
binary on macOS). SDS6's budgets, step-up and audit bound what it gets. What
SDS5 closes is content access by any caller that can only make HTTP requests:
other local users, browser pages and DNS rebinding, and sandboxed agents. The
one gap left among them is a signed-in WebUI's cookie reaching another
loopback server the user's browser visits (above). A sandboxed agent cannot
copy the cookie from the browser's own store, because the sandbox hides the
browser profiles (the `sensitive-data` set above).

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
`human-access = "step-up"`. The same grant also lifts masking: a step-up
unmasks the conversation grant-wide for the grant's lifetime
([Display is disclosure](#display-is-disclosure)), not one value at a time, and
the lift ends when the grant does. Lifting masking is not separately budgeted;
it rides the step-up grant.

### Read budgets

The daemon tracks content reads per principal in a sliding window: session
transcripts fetched, search snippets returned, bytes served. Defaults are sized
for interactive browsing. Over budget, content requests return
`step-up-required`. The UIs turn that into a prompt. An agent session never gets
a step-up: its budget is what its grant says. Budgets are separate from the
request-rate limiter, which counts requests, not content.

### First-party navigation (proposed SDS-REQ6 amendment)

**Status: proposed, not approved.** Nothing in this section is implemented.
Approval is by the operator; the approver is named here when it is given. The
milestone is [2026-11-05-Human-Paced-History-Reads.milestones.org](../milestones/2026-11-05-Human-Paced-History-Reads.milestones.org).

**The problem.** The defaults of § "Read budgets" size the human budget to
`sessions-per-hour = 30`. A person walking the inbox at one task per second,
with the next task preloaded, reads about 7,200 transcripts an hour, so the
step-up prompt appears within a minute of ordinary navigation. The budget was
meant to stop a program that dumps the history, and it cannot tell a program
from a person by rate.

**Options considered.**

- **A. A separate navigation budget for first-party UI sessions, counted per
  page view (recommended).** A transcript fetch, a list page or a search
  results page is one page view. The first-party ceiling is large enough for
  continuous navigation. Over it, the read is paced, not prompted. Third-party
  principals keep the existing budget and the step-up.
- **B. Rate shaping only** (a sustained rate with a burst allowance, tripping on
  dump-like patterns). Rejected as the control. A person clicking one task per
  second and a script doing the same are indistinguishable by rate, and a burst
  allowance large enough for preloading also admits a fast dump. The existing
  request-rate limiter still applies to every principal.
- **C. A step-up that lasts the UI session (hours).** Rejected. The prompt
  still appears once per session, which the operator asked to stop, and a grant
  that lasts hours removes the per-read check for everything the session does.

**Principal classes.** A UI credential carries a `kind` set when it is minted:

| Kind          | Set when the credential is minted by                                                              | Budget ledger                        |
| ------------- | ------------------------------------------------------------------------------------------------- | ------------------------------------ |
| `first-party` | The Electron GUI launch (`MintUiCredential`, GUI token) and `ah webui --open`                     | First-party navigation ledger        |
| `third-party` | Every other mint path, including `ah webui --login-url`, pending the decision in § Open questions | Human ledger (as in the table above) |

The kind is part of the stored credential, and no request can set or change it.
Agent sessions and REST credentials are unchanged.

**Proposed defaults**, per data source, in the same layering as the other
read-budget keys:

```toml
[data-sources.llm-chat-history]          # and [data-sources.session-history]
first-party-read-budget = { page-views-per-hour = 10000, snippets-per-hour = 20000, bytes-per-hour = "1GiB" }
```

Sizing: one transition per second with preloading reads two transcripts per
second, which is 7,200 an hour, so 10,000 leaves headroom. A full dump of a
large history at the ceiling takes hours, and the burst alert fires at 80% of
the ceiling, long before it completes.

**What a first-party read does at the ceiling.** It is refused with `429
read-budget-exhausted` and a retry time. The UI shows that reading is paused
until then. It does not show a step-up prompt. The refusal is audited and
alerted once per window, as for every other principal.

**Layering.** The first-party budget is a relaxation of the human default. User
and organization layers may set it. A repository or workspace layer may only
lower it, as for the other read-budget keys, and `policy_floor` enforces that.

**Explicit user settings are kept.** A source whose `human-access` is `step-up`
or `locked` still requires a grant and still prompts. The user chose that
configuration (SDS-REQ8), and the operator's decision concerns the default.

**Unmasking is unchanged.** Lifting masking still needs a step-up grant
([§ Display is disclosure](#display-is-disclosure)). The operator's decision
covers the navigation screen. Whether it should cover lifting masking too is in
§ Open questions.

**Audit.** Every first-party read records the kind `first-party-ui` on the
policy decision log entry, with the same fields as other reads, so the audit
can separate them. The alert text names the principal kind.

**What this gives up, and what it keeps.** This is stated plainly, because the
step-up was the control against same-user software.

- _Gives up._ Same-user software that uses an app launch path, such as
  `ah webui --open`, is a first-party client. It no longer meets the step-up
  prompt for reads, and it reaches the first-party ceiling, not the 30 per hour
  of the third-party budget. The daemon accepts the launch path from an
  unsandboxed process, so it cannot tell that process from the app. The
  protection that remains is the ceiling, the audit and its alert, and masking.
- _Keeps._ A sandboxed agent cannot mint a UI credential, because the control
  socket attests an unsandboxed peer. A browser page cannot read the data,
  because the cookie is refused on same-site and cross-site requests. A
  REST credential and agent sessions keep their budgets and never step up. A
  third-party UI credential keeps the step-up. Masking and audit apply to
  every kind. Lifting masking keeps its step-up.
- _OCR._ Nothing here changes [SDS-REQ12](#sds-req12-whatever-the-ui-displays-is-assumed-to-be-extracted):
  anything the app displays can be read from the screen. The first-party
  ceiling is what bounds a full extraction through the app, and it is slower
  and more visible than an unbounded loop, but it is not zero.

**Open questions for the operator.**

1. The hub WebUI on the macbook-2012 host: which launch path signs it in?
   `ah webui --open` makes it first-party. `ah webui --login-url` makes it
   third-party, so it would keep the prompt.
2. Scripted REST clients with an API key: the spec says they never step up, so
   a scripted loop meets `429` at its budget and there is no step-up point.
   Should a REST credential ever step up?
3. Should lifting masking keep the step-up, as proposed, or follow the
   navigation decision?

### Masking

Before content leaves the daemon, secrets are replaced with typed placeholders
(`[masked: api-key …1a2b]`). Masking reuses the detectors of
[Outbound-Secret-Shielding.md](Outbound-Secret-Shielding.md) plus high-entropy
token heuristics. Masking is applied server-side for every principal, so the
WebUI, Electron, TUI and CLI all show the masked form. A live step-up grant
lifts masking grant-wide, for that principal only, for the grant's lifetime
([Display is disclosure](#display-is-disclosure)). Agent sessions always get
masked content.

### Display is disclosure

The UIs are a read path like any other (SDS-REQ12):

- **Display is charged like a fetch.** Showing a conversation, a message, a
  search result preview or a list row with content snippets is charged to the
  principal's read budget exactly as the API fetch of the same content would
  be. Over budget, the UI shows titles and metadata only, with the
  step-up prompt.
- **Unmasking is grant-wide and rides the step-up grant.** A step-up lifts
  masking for the whole conversation, for that principal only, and the revealed
  content is shown for the grant's lifetime and masked again when the grant
  ends. Lifting masking is not separately budgeted; it rides the step-up grant.
  Copying a revealed value to the clipboard is audited, and the clipboard is
  cleared after a timeout where the OS allows it.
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
  ([Screen-Activity-Archive.md § SAA-REQ9](Screen-Activity-Archive.md#saa-req9-the-archive-cannot-launder-agent-harbor-content-past-its-controls)).

### Audit

Every content read appends a record to the hash-chained policy decision log
(`crates/ah-local-db/src/policy_decision_log.rs`): principal, source and
partition, item ids, bytes, whether masking was lifted, and the grant used.
`ah audit data-sources` and the WebUI show recent reads. A burst near the budget
raises a notification through the notification channel.

### Step-up, budgets, masking and audit as implemented (SDS6)

The decisions below settle what the four sections above leave open. They are
implemented in `crates/ah-rest-server/src/data_access/` (the policy
enforcement, routes and audit records), `crates/ah-user-presence` (the OS
prompt), `crates/ah-credentials/src/secret_patterns.rs` (the detectors),
`crates/ah-config-types/src/data_sources.rs` (the configuration),
`crates/ah-cli/src/data_access_cmd.rs` (the CLI) and the WebUI
(`webui/app/src/lib/data-access.ts`, the step-up prompt and the audit page).

**Configuration.** The human-access keys of the two history sources the daemon
serves, and a `[step-up]` section:

```toml
[data-sources.llm-chat-history]          # and [data-sources.session-history]
human-access = "open"                    # open (default) | step-up | locked
masking = true                           # default true
read-budget = { sessions-per-hour = 30, snippets-per-hour = 1000, bytes-per-hour = "4MiB" }

[step-up]
methods = ["os-user-presence", "passkey", "history-passphrase"]   # default: all three
lifetime = "15m"                         # default 15m, from 1m to 12h
```

The values above are the defaults. Another source name, a partition key, or a
key of the full schema above that SDS7 adds (`agent-access`,
`allowed-providers`, `allowed-accounts`) is a configuration error, not a
policy silently ignored. (SDS7 accepts them; see § "as implemented (SDS7)",
which also moves the narrow-only rule onto `policy_floor` and makes the
repository and workspace layers narrow-only at every trust tier.) Byte counts are a bare integer or digits with `B`,
`KiB`, `MiB` or `GiB`. A layer of the untrusted tier (the repository's
`.agents/config.toml` and `.agents/config.user.toml`) may only narrow each key:
raise `human-access`, turn masking on, lower a budget, drop a method or shorten
the lifetime. A relaxation it attempts is ignored and logged. A configuration
that does not resolve makes the daemon fail closed: both sources become
`human-access = "step-up"`. The history endpoint serves both sources, so it
applies the stricter value of each key. Until the lockable history key exists
(SDS4), `locked` is enforced as `step-up` that only the history passphrase can
satisfy.

**Principals and budgets.** Budgets count content in a sliding hour, per
principal:

| Principal                                | Budget ledger                                                                                                     | Over budget                                                                                                       |
| ---------------------------------------- | ----------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| First-party UI session (proposed, below) | One navigation ledger shared by every first-party UI credential, counted per page view                            | `429 read-budget-exhausted` with a retry time; never `step-up-required`                                           |
| Third-party UI credential                | One ledger shared by every UI credential that is not first-party, so minting a fresh credential does not reset it | `403 step-up-required` without a grant; `429 read-budget-exhausted` with a grant (the raised budget is spent too) |
| Agent session                            | One ledger per session id                                                                                         | `429 read-budget-exhausted`; an agent never steps up                                                              |
| REST credential                          | One ledger on a single-user server; one per (organization, user) on a multi-tenant server                         | `429 read-budget-exhausted`                                                                                       |

A transcript fetch (`GET …/sessions/{id}`) is one session; a list or search
(`GET …/sessions`) is one snippet per result; bytes are the serialized
response. The session search of `session-history` is charged the same way:
`GET /api/v1/search/sessions` one snippet per hit, and
`GET /api/v1/sessions/{id}/excerpt` one session, because repeated excerpts
with different `around` text would otherwise read a whole session without
touching the transcript budget. A multi-tenant server charges, masks and
audits them too, per organization and user
([§ "Read budgets on a multi-tenant server"](#read-budgets-on-a-multi-tenant-server)). The handler builds the response, then charges it in one locked step
with the check, so concurrent reads cannot together exceed the budget, and a
response that does not fit is not sent. A cheap check before the store is
opened refuses a principal whose budget is already spent. A dimension a read
does not charge never refuses it, so spent snippets do not block a transcript.
A live step-up grant multiplies the human budget by ten. The facets and status
endpoints carry no content and are not charged. `step-up-required` lists the
methods usable now in `errors.stepUpMethods`; `read-budget-exhausted` gives
`errors.retryAfterSeconds` when the read will fit again. The ledgers are in
daemon memory: a restart resets them, as it signs every UI out. They are
bounded: at most 10,000 principals (`MAX_PRINCIPALS`) and 50,000 reads per
principal in the window. A new principal that finds the ledger full first
drops every ledger whose window is empty, then evicts the least recently used
one, which starts afresh; it is never refused for lack of room, since a
refusal would let a burst of principals deny every later one (what this
leaves open: [§ "Read budgets on a multi-tenant server"](#read-budgets-on-a-multi-tenant-server)).

**Step-up grants.** A grant is bound to the UI credential that earned it (the
SHA-256 digest of the GUI token or WebUI session), lasts `[step-up] lifetime`,
and lives in daemon memory. Another credential, including one a same-user
process mints with `ah webui --login-url`, does not share it.
`DELETE /api/v1/auth/step-up` ends it. The methods:

- **`os-user-presence`**: `LAContext evaluatePolicy` with
  `LAPolicyDeviceOwnerAuthentication` (Touch ID, an Apple Watch or the login
  password) on macOS, and `UserConsentVerifier.RequestVerificationAsync`
  (Windows Hello) on Windows, shown by the daemon. Prompts are serialized. On
  macOS an unanswered prompt is cancelled after 120 seconds; on Windows the
  daemon waits until the Windows Hello dialog is answered or dismissed, and
  other OS step-ups wait behind it. Linux has no such service, so the method
  is unavailable there. Any process holding a UI credential can ask for the
  prompt: a user who approves a prompt they did not start grants that
  process's credential.
- **`history-passphrase`**: an Argon2id verifier (`ah_auth::password`:
  19 MiB, 2 passes, 1 lane, the OWASP minimum, compared in constant time by
  the `argon2` crate). Until SDS4 the passphrase guards step-up only; it does
  not wrap the history key yet. A same-user process can read the verifier and
  guess offline, so the passphrase is only as strong as itself; sandboxes
  cannot read it.
- **`passkey`**: a WebAuthn ES256 credential registered for step-up
  (attestation `none`). The daemon checks the ceremony type, the single-use
  challenge (120 seconds, bound to the credential that asked for it), the
  origin, the RP ID hash, the user-presence flag and the signature counter (a
  counter that does not advance is refused, unless the authenticator reports
  zero every time). WebAuthn does not accept an IP address as a relying party
  ([WebAuthn § RP ID](https://www.w3.org/TR/webauthn-2/#rp-id)), so passkeys
  work in a WebUI opened at `http://localhost:<port>`, not `127.0.0.1`, which
  is what `ah webui --open` opens. The origin is taken from the request's
  `Host`, so it names the page's port as the browser reports it; another
  `localhost` page the user visits can run a ceremony for the same RP ID, but
  only with the user's own gesture on the authenticator. Registration is a
  REST route only so far; no UI registers a step-up passkey yet.
  **Deviation from the plan and from § Step-up.** Both name "the same backend
  as the vault's `passkey` unlock" (the plan: "vault PRF backend"). SDS6 does
  not use it: the vault's PRF ceremony derives key material for unwrapping,
  its evaluator lives outside the local product (`ah-vault` has only the
  derivation), and a step-up needs proof that the user is present, which a
  plain assertion gives. The method is therefore a WebAuthn assertion against
  a public key the daemon stores, checked by the same WebAuthn verifier in
  `ah_auth` that the hosted passkey login uses. What the spec asks of the method, a
  phishing-resistant confirmation another process cannot forge, holds; when
  SDS4 makes the passphrase wrap the history key, a PRF-wrapped key can be
  added as a further way to unlock, not to step up.

Five failed step-ups in ten minutes, counted across all credentials, refuse
every step-up for the rest of the window (`429 step-up-locked-out`) and raise a
notification. An attempt counts from the moment it starts until it succeeds,
so guesses sent in parallel get no more tries than sequential ones; a
malformed request, or one the daemon fails to process, does not count. The
lockout is global on purpose: a per-credential count would not limit a
process that mints credentials. Its cost is that a same-user process holding a
UI credential can keep step-up locked for the user, at five audited failures
and a notification per ten minutes. Agent sessions and sandboxed processes
cannot: they cannot obtain a UI credential, and the step-up routes refuse
every other credential. The verifier and the passkey public keys are kept in
`step-up-factors.json` beside `daemon.sqlite`, owner-only and in the
`sensitive-data` set every sandbox hides. A factor file that exists but does
not parse verifies nothing and enrolls nothing. **Enrolling or changing a
factor** (`PUT`/`DELETE …/step-up/passphrase`, `POST …/step-up/passkey`) needs
a live grant whenever a method is usable. Only the first factor on a host
without OS presence (Linux) is trust-on-first-use; it is audited and raises a
notification, and the store checks again, under the lock that writes it, that
no factor exists, so two first-factor requests cannot both land. A step-up
grant becomes live, and a factor change is written, only after its audit
record is written.

| Route                                           | Purpose                                                               |
| ----------------------------------------------- | --------------------------------------------------------------------- |
| `GET /api/v1/auth/step-up`                      | Methods and whether each is usable, the grant, budget usage           |
| `POST /api/v1/auth/step-up`                     | Step up: `{method, passphrase}` or `{method, challengeId, assertion}` |
| `DELETE /api/v1/auth/step-up`                   | End the caller's grant                                                |
| `PUT`, `DELETE /api/v1/auth/step-up/passphrase` | Set or replace, or remove, the history passphrase                     |
| `POST /api/v1/auth/step-up/passkey/challenge`   | A WebAuthn challenge, `{purpose: register \| step-up}`                |
| `POST /api/v1/auth/step-up/passkey`             | Register a step-up passkey                                            |
| `GET /api/v1/audit/data-sources`                | Recent records, `?limit=&since=&verify=`                              |

These routes are **human-UI-only** (`data_auth::is_human_ui_route`): the
data-auth layer admits a GUI token or the WebUI cookie and nothing else, and a
cookie on a state-changing request needs `Sec-Fetch-Site: same-origin`
(present, not merely not cross-site). The CLI (`ah audit data-sources`,
`ah chat-history passphrase`) reaches them with a connection-bound GUI token
minted over the control socket and holds that connection for the run, so a
step-up and the change it authorizes use the same token and nothing outlives
the command. The Electron GUI's main process adds its token to these routes as
well as to the data endpoints (`electron-app/src/main/daemon-ui-token.ts`).

**Masking.** The detectors are the Outbound Secret Shielding backstop's
signatures and entropy heuristic (shared through
`ah_credentials::secret_patterns`), plus the values of `password = …`-style
assignments. For text a person reads, an entropy hit that is a hyphenated or
slashed phrase (three or more segments, at least three quarters of them only
letters or only digits) is not masked, so slugs and URL paths stay readable.
A placeholder names the detector and keeps the last four characters of a
secret of 16 characters or more, except for a password or a private key
(`[masked: github-token …Q7r8]`, `[masked: secret]`,
`[masked: private-key]`). The masked fields are list titles, snippets and
source URLs, and in a transcript the turns, citations, title, preview, source
URL, tags and metadata values. Agent sessions always get masked content. A
human gets masked content unless the source sets `masking = false` or, as the
SDS6 milestone specifies, the UI credential holds a live step-up grant.

**Resolved by the operator (2026-10-29): masking lifts grant-wide.** The
operator decided that a step-up lifts masking for the whole grant — the entire
conversation, for the grant's lifetime — not one value at a time. This is the
SDS6 behaviour as shipped, and the Key Integration Tests line "After a step-up
it succeeds, unmasked" stands as written. The earlier per-item unmasking of
§ "Step-up" and § "Display is disclosure" (SDS-REQ12, SDS27) is not adopted;
those sections now state the grant-wide rule. `ContentRead::masks` in
`crate::data_access` remains the one place the decision is made, and SDS27
implements the grant-wide rule there.

**Audit.** Three verbs in the policy decision log: `data-source.read` (every
read, admitted or refused), `data-source.step-up` (every attempt the lockout admits; an attempt refused during a lockout is not recorded, the lockout raises a notification instead) and
`data-source.step-up-factor` (every factor change). The log gained an optional
`detail` column (a JSON object) that the event hash covers when present, under
its own domain tag; a row without a detail hashes as before, so existing
chains still verify. A read's detail names the principal (kind, the agent's
session id, or the first 8 bytes of a UI credential's digest), the sources,
the item ids (at most 200, with the exact count), the sessions, snippets and
bytes charged, the secrets masked, whether masking was lifted, the grant's
method and expiry, and whether the read was a search. It never holds content,
the query text or a secret. A read whose record cannot be written is not
served (`503`). `ah audit data-sources` (`--limit`, `--since`, `--verify`,
`--json`) and the WebUI page `/audit/data-sources` list the records newest
first and verify the chain.

**Notifications.** A principal crossing 80% of a dimension of its base budget
raises one alert per hour (not after a step-up, which is the user reading on
purpose). An exhausted budget raises its own alert, also at most once per hour
per principal, whether or not a burst alert came first; a step-up lockout
raises one per lockout window, and a first factor one each. They
reach the deployment owner's WebUI inbox through the notification router
(kind `PolicyViolationAlert`), or the daemon log when no notification store is
wired.

**The CLI's direct store reads.** `ah chat-history list`, `search`, `show` and
`export` open the history store with its key, outside the daemon. Outside a
session they still do (inside one they are the daemon-backed view of `ah
history` since SDS8, and `export` is refused); they refuse to run when either
source needs a step-up, and mask what they print when masking is on; they are not budgeted or
audited. The refusal keeps the user on the audited path; it does not stop a
same-user process, which can read the store's key the same way these commands
do until the key moves out of its reach (SDS3, SDS21–SDS23).
`ah chat-history passphrase set|clear|status` manage the history
passphrase through the daemon, stepping up with the current passphrase (or the
OS prompt) when a change needs it.

**What SDS6 does not stop.** Known gaps, each closed by a later milestone or
accepted:

- **Replacing the factor file.** On every platform a same-user process can
  replace `step-up-factors.json` (it is the user's own file) and enroll its own
  passphrase or passkey, then step up with it. Only sandboxes are kept out.
  Tier 1 key custody closes this (SDS21 on Linux, SDS22 on macOS, SDS23 on
  Windows), by keeping the factors in a service the user's processes cannot
  write. Until then the factor change is not audited either, because it
  bypasses the daemon; the step-up that follows is.
- **Its own UI credential.** A same-user process that mints a UI credential
  reads within the shared human budget and gets masked content, and can keep
  step-up locked out (above).
- **Restarts.** Budgets, grants and the lockout reset when the daemon
  restarts.
- **Other data endpoints.** Budgets, masking, `human-access` and the read
  audit cover the two history sources, including the session search's two
  `session-history` routes in both deployment modes. The `account-limits` data endpoints
  (`/api/v1/account-limits` and, since Account-Limits-Dashboard AL7, the
  reads of `/api/v1/credentials`), added alongside SDS6, are authenticated
  like every data endpoint (SDS5) but are not yet budgeted, masked or
  audited, and `[data-sources]` does not accept `account-limits` as a source.
- **Platforms.** The macOS and Windows presence prompts type-check for those
  targets but have not yet run on those platforms (pending CI and a manual
  check).

#### Read budgets on a multi-tenant server

Fleet-Session-Archive FSA11 (operator direction, 2026-11-06): the defenses
above guard against a program that mines recorded sessions through Agent
Harbor's APIs, and that risk is the same on the hosted platform. A
multi-tenant server's session-history data endpoints, the session search
(`GET /api/v1/search/sessions`) and the excerpt
(`GET /api/v1/sessions/{id}/excerpt`), therefore get the same budget, masking
and audit as on a single-user server, with these differences:

- **Principal.** The data-auth layer admits the REST caller the tenant
  middleware authenticates (it refuses the local daemon's session and UI
  tokens). The read is attributed to the request's organization and to the
  most specific stable identity the middleware establishes: the platform
  user id, which is a Bearer JWT's `sub` (its organization membership
  rechecked live on the hosted request pool) or the hosted browser session's
  user. An `AhSdkToken` names a task, not a user; every such caller of one
  organization shares one unattributed ledger, so minting another token
  does not start afresh. The multi-tenant server refuses `ApiKey`
  credentials, so no API-key identity arises.
- **Budget.** One ledger per (organization, user), with the
  `[data-sources.session-history]` budget of the server's configuration. One
  user's exhausted budget never limits another user of the organization, nor
  the same user id in another organization. Over budget is
  `429 read-budget-exhausted` with `errors.retryAfterSeconds`.
- **Where the ledger lives.** In the server process's memory, like the
  single-user daemon's: the same ledger, keyed by (organization, user),
  bounded with eviction as above, and reset on a restart. This holds per
  server process: if the hosted platform ran several replicas behind one
  endpoint, each would keep its own ledger, and a caller whose requests are
  spread across them would get that many budgets. A shared store (for
  example the database) is needed only then; until it exists, that is the
  stated limit of this defense.
- **What the bound leaves open.** Eviction is least recently used, so a
  caller that has spent its budget gets a fresh one if at least 10,000 other
  principals read after its last read within the hour. On a multi-tenant
  server a principal is an authenticated (organization, user) pair whose
  user id comes from a validated JWT or a hosted session, with membership
  rechecked live, and minting more SDK tokens adds none; a caller can
  therefore force its own eviction only by controlling about 10,000
  platform accounts or organizations that each read within the hour. The
  same flood resets other callers' budgets but never reads or charges
  another organization's data. A single-user daemon's principals are its
  human, its REST clients (one shared ledger) and its live agent sessions,
  one each; forcing an eviction there takes about 10,000 sessions that each
  read within the hour. This residual risk is accepted: the
  alternative, refusing new principals while the ledger is full, would let
  that flood deny every other tenant's reads instead.
- **Alerts.** The burst and exhaustion alerts of a tenant's caller name its
  organization and user, so they never go to the deployment's alert sink,
  which addresses tenant zero's owners: they are written to the server log
  (`ah_audit`, `data_access_alert`, with the organization). Routing them to
  the organization's own owners is not built.
- **Masking.** Always on: the caller is not a human UI, and hosted has no
  step-up that could lift it. Hits (title, snippet, working directory, native
  path, pull-request URLs) and excerpts (title, every turn) are masked as on a
  single-user server, until a hosted step-up exists.
- **Audit.** Every read, admitted or refused, appends a `data-source.read`
  record to the caller's organization's `policy_decision_log` chain, in that
  organization's signed tenant transaction (Hosted-Tenant-Isolation.md, class
  R, `SELECT, INSERT`). The actor column is the tenant-scoped pseudonym of
  the user (`hash_actor(org, "rest-credential:user:<id>")`); the detail names
  the principal's kind (`rest-credential`) but never the user id, the query
  or any content. A read that cannot be audited is not served (`503`).

The attribution is made by the session search's handlers
(`DataPrincipal::attributed_to_tenant`). The personal chat history answers
`501` on a multi-tenant server until Fleet-Session-Archive FSA12, which is
where its routes take the same attribution; the account-limits trees are not
budgeted (§ "What SDS6 does not stop").

### Data sources, grants and routing as implemented (SDS7)

The decisions below settle what § "Configuration", § "Directory sources" and
§ "Session availability" leave open. They are implemented in
`crates/ah-config-types/src/data_sources.rs` (the schema and its
resolution), `crates/ah-config-types/src/policy_floor.rs` (the
security-critical keys and the narrow-only fold),
`crates/ah-config-types/src/custom_llm_providers.rs` (custom providers),
`crates/ah-domain-types/src/session_account.rs` (the governing set),
`crates/ah-local-db` (its persistence and the row-level gates),
`crates/ah-execution-profiles` (the `data-sources` grant),
`crates/ah-rest-server/src/data_access/mod.rs` and `data_auth.rs` (the
read path and the session token), `crates/llm-api-proxy` (the runtime
switcher), `crates/ah-cli/src/agent/data_source_grant.rs` and `start.rs`
(directory exposure at launch), and `crates/sandbox-fs` / `sandbox-core`
(hiding on Linux).

**Configuration.** `[data-sources.<source>]` accepts every key of the schema
above. A source is a history kind (`llm-chat-history`, `session-history`,
`messages`, `email`), a partition of one (`<kind>:<partition>`), or
`directory:<name>` (lowercase letters, digits, `.`, `_`, `-`; no partition).
`endpoint:<name>` (accepted since SDS10; see [as implemented](#authenticated-endpoints-as-implemented-sds10)), or
`browser-profile:<name>`, an Agent Browser Profile a session may drive
through the daemon's browser host (only `agent-access` applies; see
[Browser-Command § From inside a sandbox](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)); an unknown kind or key is an error,
and so is a key that does not apply to the kind: `human-access`, `masking`
and `read-budget` on a directory (the sandbox serves it, so its reads do not
pass through the daemon), `path` and `writable` on anything else. Names are
at most 256 characters, without whitespace or control characters.

```toml
[data-sources.llm-chat-history]
agent-access = "granted"       # never (default) | granted
allowed-providers = ["anthropic", "custom:home-llm"]
allowed-accounts = ["claude:personal"]

[data-sources."directory:finance"]
path = "~/Documents/Finance"   # absolute or ~/…, no `..`
agent-access = "granted"
allowed-accounts = ["custom:home-llm"]
writable = false               # default false

[llm-providers.home-llm]
base-url = "http://inference.local:18081/v1"   # http(s), no credentials, query or fragment
api = "openai-compatible"                      # or anthropic-compatible
```

- **`agent-access` defaults to `never`.** The launch grant alone does not
  offer a source to agents: an execution profile may come from a layer the
  user does not own, so the user's own configuration must also set
  `granted`. A source never offered to agents is refused even to a token
  that lists it.
- **Only the user's and the organization's layers widen.** Every key is a
  security-critical key of `policy_floor` (`data-sources.*.agent-access`,
  `allowed-providers`, `allowed-accounts`, `human-access`, `masking`,
  `read-budget.{sessions,snippets,bytes}-per-hour`, `writable`, and
  `step-up.methods` / `step-up.lifetime`), with `classify_key` mapping every
  concrete `data-sources.<source>.<field>` onto them. The layers are folded
  in precedence order by `policy_floor::narrow_layer` (moved out of
  `DataAccessPolicy::from_layers`, which SDS6 left with its own copy of the
  rule). A layer for which `policy_floor::data_source_layer_may_widen` is
  false may only make a value stricter, and what it asks beyond that is
  ignored and logged: that is every untrusted layer **and** every repository
  or workspace layer (`repo`, `repo-user`, `db-repo`, `db-workspace`,
  `workspace-file`, enrolled or not; `REPOSITORY_AND_WORKSPACE_SCOPE_TAGS`,
  which a `config-core` test keeps equal to those scopes). This is stricter
  than SDS6, under which the trusted database repository and workspace
  layers could relax the human keys: no repository or workspace
  administrator owns the user's history, mail or files. The folding is
  sequential, not the launch floor's "winning scope against the strictest
  trusted value", so a user's later relaxation of a system default stands,
  and every narrow-only layer narrows, not only the last one.
- **Provider and account lists intersect across all layers**, trusted or not,
  in the vocabulary of `[repo.llm-policy]`: nobody widens a list an earlier
  layer set, an absent list is unrestricted, and a narrow-only layer's extra
  entries are reported.
- **`path` is set only by a layer that may widen.** A repository that could
  move a granted directory would choose what the session sees. A directory
  without such a path is not defined (reported), so it is neither offered nor
  hidden.
- **A partition inherits its source's effective policy and may only narrow
  it**, from every layer, the user's included. The daemon cannot yet tell
  which partition a history item belongs to, so a read of a source is judged
  by the source and all its configured partitions together (the strictest
  `human-access` and budgets, the intersection of the lists): sound, and
  coarser than per-item partitions. Since SDS8 every conversation carries its
  partition, but the read path still judges a source by all of them
  ([as implemented (SDS8)](#history-conversation-model-and-delivery-as-implemented-sds8)).
- A configuration that does not resolve still fails closed: history sources
  at `human-access = "step-up"`, and no source offered to agents.

**Custom providers.** A `[llm-providers.<id>]` entry is named `custom:<id>`
in `allowed-providers` of both `[repo.llm-policy]` and `[data-sources]`, and,
since a URL has no accounts of its own, also as its single account in
`allowed-accounts`. Ids are 1 to 64 lowercase letters, digits and `-`, and
cannot be a hosted provider's id. Only a layer that may widen defines one
(the rule above for `path`); a repository or workspace layer's definition
is ignored and reported. The routing resolver
treats each defined provider as a configured account (`agent = "custom"`,
`ConfiguredAccount::custom`), so a repository or a source that allows only
`custom:home-llm` permits that account and no hosted account, not even one
sharing the label. This settles the Open Question "Custom provider identity"
here rather than in the routing campaign: the closed `UpstreamLlmProvider`
enum is unchanged, and `custom:<id>` is the open extension next to it.
**Not yet:** no launch path runs an agent against a custom provider, so the
proxy's per-request provider check has no custom upstream to enforce; the
`[[llm-provider]]` launch presets remain a separate, older feature.

**The grant.** `data-sources` is an execution-profile grant field (merge rule
`Intersect`, listed in `GRANT_FIELDS`, recorded in the sealed contract's
`grants.dataSources`). Unlike `capabilities` it is **closed**: unset grants
nothing, so a child of a parent with no grant can be granted nothing, and a
contract holding a source the profile no longer grants (including a profile
that no longer sets the field) is refused at dispatch. Every entry must be a
data-source name. The executor mints the session token from the contract's
grant restricted to the sources offered to agents
(`SessionCapabilities::token_sources`), and passes the same list to the
launcher as `AH_DATA_SOURCE_GRANT` (a JSON array); `ah agent start
--data-source <source>` adds to it, and `--data-source-write
directory:<name>` asks for write access to a granted, `writable = true`
directory. An execution profile's grant cannot ask for write access yet,
so the directories of a session the daemon launches are read-only. The
launcher reads `AH_DATA_SOURCE_GRANT` and then removes it from the agent's
environment with Agent Harbor's other launch inputs, so a nested launch
never inherits the enclosing session's grant. The direct launchers
(`ah claude`, …) take the grant only from the daemon so far.

**The governing set.** A session row carries `governing_data_sources`
(migration `20261022000200_session_governing_data_sources`, SQLite and
PostgreSQL): for each source whose content entered the transcript, a
**snapshot** of its `allowed-providers` and `allowed-accounts` at that time,
so a later configuration change cannot let that content reach an account the
source excluded then. `SessionAccountAffinity::permits` checks the repository
policy and every entry; an entry restricting providers refuses an unknown
provider, and a `custom:<id>` account token is satisfied only by that
provider. A bare account token (`personal`) names that label under any
agent software; a qualified one (`claude:personal`) names only that agent's
account, as the launch resolver reads it. The row records a label and a
provider, so the token's agent is checked through the provider its agent
software reaches (`AgentSoftware::upstream_provider_id`, the table behind
`provider_for_agent` too); an agent without a fixed provider (`opencode`)
matches only an unknown provider. The set only grows:
`SessionStore::record_data_source_read`, `record_account_affinity` (which
keeps the row's entries whatever its caller read earlier) and
`record_account_switch` change it under the row's lock, a lifecycle upsert
never does, and a fork (`inherited_by_fork`,
`resolve_fork_account_affinity`), a `switch-os` handoff and the proxy
binding carry it. Once the set is not empty, a lifecycle upsert that
carries a binding no longer rebinds the row either: only the two gated
calls change the account from then on.

- **Reading a source adds it** (`ContentRead`): before anything is loaded,
  an agent session's read is refused with `403 data-source-not-granted` when
  a source of the endpoint is not offered to agents, and with `403
disjoint-data-source-policy` when the session's bound account (or its
  provider) is outside the source's allowed set, when no account is bound and
  the source restricts one, or when the source's sets do not meet what the
  session already holds. Each refusal is audited. Before the response is
  charged or served, every source joins the governing set under the row lock;
  a refusal there (the account changed in between) is audited and serves
  nothing, and so does a failure to record. If the budget charge then
  refuses, the entry stays for content never received: conservative, it only
  narrows. Human UIs are not governed (they hold no LLM account).
- **Switches, bindings and forks stay inside it.** `record_account_switch`
  refuses an account outside any entry with `ah_local_db::Error::
DataSourcePolicy` and changes nothing, for every switcher (the proxy, the
  resume fallback, `switch-os --allow-account-switch`), and
  `record_account_affinity` refuses such a binding. Because a read and a
  switch take the same row lock, they serialize: either the read lands first
  and the switch is refused, or the switch lands first and the read is judged
  against the new account. The proxy reads the row's governing set before
  each switch decision, so it only considers allowed alternates (a far-off
  limit with none left parks the session on its account); when the row
  nonetheless refuses the switch, the proxy restores the previous credential,
  marks the provider exhausted and fails the request closed. It does the same
  when the governing set cannot be read before the decision, or the switch
  cannot be written to the row: an account the row has not checked never
  receives the request. A switch to another credential of the same account
  is not a re-binding and is not affected.

**Directory sources.** At launch (`ah agent start`), every configured
directory the session is not granted is **hidden**, and a granted one is
exposed at its path, read-only unless write was asked for and the source is
`writable = true`:

| Platform                             | Hidden                                                                                                               | Read-only                                                                                           | Read-write        |
| ------------------------------------ | -------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ----------------- |
| Linux (local sandbox, both postures) | `FilesystemConfig::hidden_paths`: empty tmpfs or `/dev/null`, like Agent Harbor's state; a failure aborts the launch | a read-only self bind (`readonly_bind_mounts`), so it stays read-only inside the writable workspace | a writable bind   |
| macOS (Seatbelt)                     | `deny_read` rule                                                                                                     | outside the write carve-outs                                                                        | a write carve-out |
| Windows                              | **not yet**                                                                                                          | —                                                                                                   | —                 |

`ah sandbox run` grants nothing, so it hides every configured directory. A
granted directory joins the governing set at launch (nothing observes which
files the agent reads): its governance narrows the persisted policy the
account resolution honours, a launch on an account outside it, or on ambient
credentials while it restricts accounts or providers, fails closed with
`disjoint-data-source-policy`, and the binding written to the row carries it.
A launch that grants a directory is refused without the local sandbox
(unsandboxed: every path is visible, so there is nothing to grant; a
container or VM sees only what is shared into it) and on Windows, whose
sandbox cannot hide the other directories yet. A granted directory that does
not exist, is not configured with a path, or is not offered to agents is
refused. Budgets, masking and per-read audit do not apply to directories, as
§ "Directory sources" says; the launch and its governing set are what is
recorded.

**The narrow-only rule rests on the sandbox.** A repository or workspace
layer is safe to leave writable because it only narrows; the user's layer
and the step-up factor file are not, since a sandboxed agent that wrote them
could offer itself a source, or enroll a factor of its own, on a later
launch. The SDS7 review measured this in the real Linux sandbox: in the
dynamic posture (`ah agent start`'s) the agent could write, replace or create
the user `config.toml`, create a missing factor file, and replace an existing
one by renaming the directory around it; the static posture was sealed. Since
then every Linux sandbox keeps the user configuration directory, every other
user configuration location and the factor file of the daemon the launch
talks to read-only or hidden, and pins the ancestors it could rename
([Local-Sandboxing-on-Linux.md § 5.2](Sandboxing/Local-Sandboxing-on-Linux.md#52-secrets--sensitive-paths)).
A repository layer the agent writes is still folded as narrow-only.

**What SDS7 does not stop.** Known gaps:

- **Configuration on macOS and Windows.** Whether a sandboxed agent can
  write the user configuration or the factor file there is not measured, and
  on Linux a protected path that is a symbolic link can still be replaced,
  and in a development build another worktree's daemon directory is not
  protected by a launch of this one
  ([issue](../issues/2026-10-23-a-sandboxed-agent-may-write-agent-harbor-configuration-on-macos-and-windows.org)).
- **Windows directory hiding.** Directory sources are not hidden on Windows,
  and a directory grant is refused there.
- **Unsandboxed sessions** see every directory source, as they see Agent
  Harbor's own state; only the grant is refused.
- **Per-item partitions.** A read of a source is governed by all its
  partitions together (above).
- **Custom provider enforcement in the proxy** (above).
- **A same-user process** can still read a directory source directly, and the
  daemon's history key, as § "What SDS6 does not stop" records.

### Authenticated endpoints as implemented (SDS10)

The decisions below settle what § "Authenticated endpoints" leaves open.
They are implemented in `crates/ah-config-types/src/data_sources/endpoints.rs`
(the schema), `crates/ah-endpoint-broker` (the protocol brokers),
`crates/ah-rest-server/src/endpoint_brokers.rs` (the daemon's session gate,
credential resolver and Approval Bus bridge),
`crates/ah-rest-server/src/data_access/governance.rs` (the governance shared
with the history read path), `crates/ah-cli/src/agent/endpoint_access.rs`
(the sandbox's view) and `crates/ah-rest-api-contract/src/endpoint.rs`.

**Configuration.** `[data-sources."endpoint:<name>"]` (a name of lowercase
letters, digits, `.`, `_` and `-`, at most 64 characters, no partition):

```toml
[data-sources."endpoint:analytics-db"]
protocol = "postgres"                 # postgres | http | grpc | tls; mysql and redis are refused (not yet)
upstream = "postgres://analytics_ro@db.internal.example:5432/analytics"
credential = "vault:analytics-readonly"
upstream-tls = "verify"               # verify (default off loopback) | disable (default on loopback)
upstream-ca = "/etc/agent-harbor/internal-ca.pem"   # optional extra trust anchor
agent-access = "granted"
allowed-accounts = ["custom:home-llm"]
read-only = true                      # default true
allowed-operations = ["SELECT *", "EXPLAIN *"]      # default: none
allow-dynamic = true                  # default false
read-budget = { rows-per-hour = 50000, bytes-per-hour = "20MiB" }   # defaults 10000 rows, 4MiB
```

- **Two kinds of keys.** The _definition_ (`protocol`, `upstream`,
  `credential`, `upstream-tls`, `upstream-ca`, `auth-header`) says which
  service receives the user's credential. Like a directory's `path`, only a
  layer that may widen (the user's and the organization's) sets it; a
  repository or workspace layer's definition keys are ignored and reported,
  so a repository can neither define an endpoint nor repoint one. An endpoint
  without a protocol, an upstream and a credential from such a layer is
  reported and not offered. The _policy_ keys are security-critical keys of
  `policy_floor`: `data-sources.*.read-only` (safe value `true`),
  `allow-dynamic` (safe value `false`), `allowed-operations` (adding relaxes;
  absent is the empty list, so a narrow-only layer cannot add to it) and
  `read-budget.rows-per-hour` (at most), next to the `agent-access`,
  `allowed-providers`, `allowed-accounts` and `read-budget.bytes-per-hour`
  every source has. They fold with `narrow_layer` exactly like the SDS7 keys.
- **An allowlist arms an endpoint.** Without `allowed-operations` nothing is
  admitted unless `allow-dynamic` lets a human approve each operation (as
  `[sudo] allowed-commands` arms the sudo broker). A pattern is a glob where
  `*` matches any run of characters and `?` one; there are no character
  classes. A SQL statement is matched in its canonical form (comments
  removed, whitespace collapsed, trailing `;` dropped) without regard to
  ASCII case; an HTTP request as `METHOD /path` (without the query) and a
  gRPC call as its method path, exactly.
- **The credential is a reference.** Only `vault:<name>` is accepted: the
  vault service credential named `<name>` (`ah credentials add --service …
--credential <name>`), whose payload's `secret` is the database password,
  the API token, or (for `tls`) the PEM client certificate chain and private
  key. A value where a reference belongs, and a password in `upstream`, are
  configuration errors whose messages never repeat the value.
- **Plaintext only where nobody can listen.** A non-loopback upstream uses
  TLS unless the user sets `upstream-tls = "disable"`; an `http://` upstream
  off the host is refused without that explicit setting, since it would carry
  the credential in the clear. The PostgreSQL broker sends a cleartext or MD5
  password only to a loopback or TLS upstream; elsewhere only SCRAM-SHA-256.
- **Opaque `tls`.** `read-only`, `allowed-operations`, `allow-dynamic` and
  `read-budget` on a `tls` endpoint are rejected, whichever layer sets them,
  as § "Authenticated endpoints" requires, and so is `upstream-tls =
"disable"`. `rows-per-hour` applies only to `postgres`, `auth-header` only
  to `http` and `grpc`; `human-access`, `masking`, `path`, `writable` and the
  history budget dimensions do not apply to endpoints.
- Two endpoint names that map to the same variable (`a-b`, `a.b`) are a
  configuration error.

**Delivery.** When the executor mints a session's capability environment
(`SessionCapabilities::environment`, the call that mints `AH_SESSION_TOKEN`),
every `endpoint:` source the token lists (the contract's grant restricted to
what the configuration offers, SDS7) gets a broker:
`EndpointBrokers::start_for_session` resolves the credential in the daemon
(`VaultEndpointCredentials`: the vault beside the daemon's credential
registry, unlocked with `AH_VAULT_PASSPHRASE` when the daemon has it and the
OS keystore otherwise) and starts the broker on `127.0.0.1:<ephemeral
port>`. A credential that cannot be resolved, or a broker that cannot start,
**fails the launch**. The session gets only the secret-free URL, as
`AH_ENDPOINT_<NAME>_URL` (`postgres://127.0.0.1:<port>/<database>`,
`http://127.0.0.1:<port>`, `tcp://127.0.0.1:<port>`); the executor removes any
such variable an operator override or a plan carried, so only the daemon's
brokers are named. A relaunch replaces the session's brokers, and a reaper
stops the brokers of sessions that ended (every 15 seconds). Brokers live in
daemon memory: a daemon restart stops them with the session's other
capabilities. A session the daemon does not launch (a direct `ah agent start
--data-source endpoint:…`) gets no broker.

**The sandbox allows exactly the broker's port.** `ah agent start` carries
each loopback `AH_ENDPOINT_*_URL` into the Linux sandbox the way it carries
`AH_DAEMON_SESSION_URL` (SDS5): the broker's port joins the launch's host
loopback ports (the per-port exception through slirp) and the URL's host is
rewritten to the slirp host address. A URL that carries credentials, is not
loopback, has no port or another scheme is not carried, and without a slirp
uplink none is (the endpoint is unavailable to that session, and the launch
logs why). On macOS a profile with network reaches the broker as any loopback
port, and one without network does not; Windows has no endpoint path yet.

**The session authenticates with its own token.** Every broker connection
presents the session's capability token: as the PostgreSQL password
(`PGPASSWORD=$AH_SESSION_TOKEN`; the broker asks for a cleartext password on
its loopback hop), as `Authorization: AhSessionToken <token>` for HTTP and
gRPC (removed before the request goes upstream), and as the first line
`AhSessionToken <token>` of a `tls` stream. The daemon's gate
(`DaemonSessionGate::authenticate`) admits it only when it verifies, names
this broker's session, lists this endpoint, the session is live, the
configuration offers the endpoint to agents, and the session's LLM account
satisfies the endpoint's governance and what the session already read. Other
local processes, and other sessions (whose sandboxes do not name the port
anyway), are refused before anything reaches the upstream.

**First use joins the governing set.** Before the first operation of a
session is forwarded, the gate probes and then records the endpoint in the
session's governing set under the row lock (`governance::record`, the same
code the history read path uses since this milestone); a refusal there
(`disjoint-data-source-policy`) refuses the operation. From then on the
session's account switches, forks and sub-sessions stay within the
endpoint's `allowed-providers` and `allowed-accounts`, as for any source.

**PostgreSQL.** The broker speaks the frontend/backend protocol v3:

- _Startup._ `SSLRequest` and `GSSENCRequest` get `N`; `CancelRequest` is
  not relayed (the broker hands out its own backend key, so cancellation is
  unavailable). The upstream startup packet is the broker's: the endpoint's
  role and database, `client_encoding = UTF8`, `standard_conforming_strings
= on` and, for a read-only endpoint, `default_transaction_read_only = on`.
  Of the client's parameters only `application_name`, `DateStyle`,
  `TimeZone`, `IntervalStyle` and `extra_float_digits` pass; `options`
  (`PGOPTIONS`) and everything else are dropped, `replication` is refused,
  and another `client_encoding` is refused. After authenticating, the broker
  asks the server `SHOW default_transaction_read_only` and refuses the
  session unless it is `on`.
- _Upstream authentication._ SCRAM-SHA-256 (RFC 5802 and RFC 7677, the
  server's signature checked, at most 10 000 000 iterations), and MD5 or
  cleartext only on a loopback or TLS connection. Kerberos, GSSAPI, SSPI
  and channel-binding SCRAM are refused. A password that SASLprep would
  change is not supported.
- _Classification_ (`pg::classify`). The broker lexes every `Query` and
  `Parse` with PostgreSQL's own lexical rules (nested block comments,
  `--` inside operators, `E''` escapes, `U&''`, `B''`, `X''`, dollar quoting,
  quoted identifiers, high-bit identifier bytes, numeric constants followed by
  identifier characters refused as in PostgreSQL 15 and later). Unreadable
  text (an unterminated literal or comment, a stray character, invalid UTF-8,
  a NUL) is refused as `unparsable`; a message with more than one statement
  as `multiple-statements`. A statement is read-only only when it starts with
  `SELECT`, `WITH`, `VALUES`, `TABLE`, `SHOW` or `EXPLAIN` (whose explained
  statement must be one of the first four, so `EXPLAIN ANALYZE DELETE` is a
  write), or is transaction control without `READ WRITE` or two-phase commit,
  and contains none of the words `INSERT`, `UPDATE`, `DELETE`, `MERGE`,
  `INTO`, `SHARE` and `WRITE` outside quotes. `set_config`, `nextval`,
  `setval`, the large-object functions, `dblink*`, `postgres_fdw*`, the
  functions that run SQL text (`query_to_xml*`, `cursor_to_xml*`, `ts_stat`,
  `ts_rewrite`) and every `pg_*` function except a list of catalog and size
  helpers are refused outright, quoted or schema-qualified, and a `U&"…"`
  name after its escapes are decoded (`U&"set_confi\0067"` is
  `set_config`); a `UESCAPE` clause is refused as `unparsable`. Other
  functions are not refused by name: the server's read-only transaction
  stops their writes, and the residual risk below covers the rest. The
  settings the lexer relies on are refused on every endpoint, read-only or
  writable, whatever its allowlist (`protected-setting`): `SET [SESSION |
LOCAL]` of `standard_conforming_strings` or `client_encoding`, `SET NAMES`
  and an `UPDATE` of `pg_settings`. With either changed, the server would
  split a later statement differently from the broker (with
  `standard_conforming_strings = off`, `SELECT 'x\'' ; UPDATE …; -- '` is one
  `SELECT` to the broker and a `SELECT` and an `UPDATE` to the server). The
  relay also watches the server's `ParameterStatus` reports of those two
  settings and, on a read-only endpoint, of `default_transaction_read_only`
  (reported by PostgreSQL 14 and later), and closes the connection with a
  `FATAL` error and a `protected-setting` record when one changes anyway (a
  user-defined function that calls `set_config`). The fast-path
  `FunctionCall` and every `COPY` sub-protocol message are refused.
- _Decision_ (`policy::OperationPolicy`). An outright refusal, and a
  statement that is not read-only on a read-only endpoint, are refused with
  no approval possible: a human approving a request cannot make a read-only
  endpoint write. Otherwise the allowlist admits, then an approval for the
  session, then (with `allow-dynamic`) a human on the Approval Bus.
- _Refusals in place._ A refused message is replaced by a `Sync` upstream,
  and the broker emits its `ErrorResponse` when the `ReadyForQuery` that
  answers that `Sync` arrives, so the client sees the refusal exactly where
  the server's own error would be, after the responses to what it sent
  before; in the extended protocol the client's messages up to its `Sync`
  are discarded. One deviation from the server: a refusal inside an
  explicit transaction does not abort that transaction upstream.
- _Budget._ Every `DataRow` is charged (one row, its wire bytes) before it is
  read, and so is every `ErrorResponse`, `NoticeResponse` and
  `NotificationResponse` (its bytes, no row): server text can carry data
  (`CAST(secret AS int)` puts the value in the error), and uncharged errors
  would let a session read past its budget one error at a time. The first
  message that does not fit ends the connection with a `FATAL` error, so the
  session receives at most its budget. A statement or `Execute` with no
  budget left is refused before it is sent.

**HTTP and gRPC.** A reverse proxy (HTTP/1.1, and HTTP/2 with prior
knowledge, which gRPC clients use for `http://` URLs). The broker removes the
session's token, `proxy-authorization`, the endpoint's `auth-header` and the
hop-by-hop headers from the request, and injects the credential as
`authorization: Bearer <secret>` (or the raw secret in `auth-header`),
marked sensitive. A path the upstream might read differently from the broker
(`.`, `..` or empty segments, also with path parameters such as `..;`, which
Java servlet containers strip before they resolve dot segments, a backslash,
an encoded `.`, `/`, `\` or NUL) is refused, and so are upgrades and
`CONNECT`, which could not be inspected. A read-only HTTP endpoint admits
only `GET`, `HEAD` and `OPTIONS`, and the method-override headers
(`x-http-method-override`, `x-http-method`, `x-method-override`), which some
frameworks honour to treat a `GET` as a `DELETE`, are never forwarded. The
upstream request asks for `accept-encoding: identity`, so the response scan
below reads the body as sent and a session cannot have the upstream compress
an echoed credential past it. A gRPC call
does not say whether it writes, so on a gRPC endpoint (read-only or not) only
the allowlist or a human admits a call: `read-only` adds nothing there. The
upstream response is scanned for the injected header value and the bare
secret, in headers, body and trailers (an occurrence split across chunks
included), and each is replaced by `*` of the same length, so a debug
endpoint that echoes request headers does not hand the agent the credential;
a credential re-encoded by the upstream (base64, say) is not caught. Response
body bytes are charged as they stream; the part that fits is relayed and the
stream is then cut with an error. Refusals are `401`, `403`, `400`, `429`,
`502` or `503` with a JSON body for HTTP, and a trailers-only response with
`grpc-status` 16, 7, 3, 8 or 14 for gRPC.

**`tls`.** The broker is the TLS client: it verifies the server's
certificate and name against the platform store and `upstream-ca`, presents
the client certificate from the credential (the PEM text is dropped once
rustls holds the key), and relays the stream opaquely after the session's
preamble line. A refused connection gets one line `AH-REFUSED <code>:
<message>` and is closed. Bytes are recorded, not budgeted.

**Dynamic operations and the Approval Bus.** A request is parked on the
session's `PendingRegistry` (the generic Approval Bus of `ah-sudo-broker`,
re-exported by `ah-egress-broker`) and announced through the data-access
alerts (`EndpointApprovalRequested`). A human answers through two
**human-UI-only** routes (a GUI token or the signed-in WebUI; never a session
token, so an agent cannot approve its own request):
`GET /api/v1/sessions/{id}/endpoint-approvals` and
`POST /api/v1/sessions/{id}/endpoint-approvals/{rid}/decision` with
`{"decision": {"action": "allow" | "allow-for-session" | "deny"}}`. An
unanswered request is refused when the timeout passes (30 seconds, the
Approval Bus's default; `ServerConfig::endpoint_approval_timeout`), and so is
one whose surface cannot be reached. A session has at most one endpoint
approval pending at a time, across all its connections and sources, as the
Approval Bus asks one question at a time: a dynamic operation that arrives
while another is pending is refused at once, audited, and not announced. A
pending request waits without holding a daemon thread, so pending approvals
cannot exhaust the daemon for other sessions. An approval for the session
admits the same canonical operation again without asking.

**Audit.** Every connection, every operation decision and every exchange's
usage is a record of verb `data-source.endpoint` in the hash-chained policy
decision log, listed by `ah audit data-sources` and the WebUI audit view.
The decision record is written **before** an admitted operation is forwarded;
when it cannot be written the operation is refused. The detail names the
session, the source, the protocol, the record's kind (`connection`,
`operation`, `usage`), the reason, the approval outcome, the operation's
_shape_ (for SQL its canonical text with every string, number and parameter
replaced by `?`; for HTTP `METHOD /path`; for gRPC the method path; at most
512 characters), the SHA-256 of its canonical text, and the rows and bytes
returned. It never holds a literal value, a result, or the credential.

**What SDS10 does not stop.** Known gaps:

- **Functions the role may call.** The classifier refuses the built-in
  functions that reach outside the transaction, and the upstream refuses
  writes in a read-only transaction; a user-defined or extension function the
  database lets the role call that itself reaches outside the transaction
  (through `dblink`, an HTTP extension, a `SECURITY DEFINER` function that
  commits through a background worker) is not seen, and neither is one that
  calls `set_config` on another setting. **Requirement:** the upstream role
  of an endpoint must be a least-privilege role, holding only the privileges
  the endpoint's purpose needs (`SELECT` on the tables it reads for a
  read-only endpoint; no `CREATE`, no membership in roles that write, no
  `EXECUTE` on functions with side effects, no `pg_read_server_files` or
  superuser); the broker is the second guard, not a substitute for it.
- **Writable endpoints trust the allowlist.** On an endpoint with
  `read-only = false`, a statement that may write is admitted by any pattern
  it matches: `SELECT *` admits `SELECT … INTO`. Write the patterns of a
  writable endpoint as narrowly as its writes.
- **A pipelined change to a guarded setting.** The relay's
  `ParameterStatus` check closes the connection after the server reports the
  change; a client that pipelines a statement behind the change (sends it
  before the report arrives) has it sent first. Only a function the
  classifier cannot see makes the change, which the requirement above rules
  out.
- **Re-encoded echoes.** An HTTP upstream that returns the credential
  re-encoded (base64, JSON-escaped, or compressed although the broker asked
  for an identity body) defeats the response scan. An HTTP query parameter
  that some frameworks read as a method override (`_method`) is forwarded,
  as the query is; such frameworks honour it on `POST` only, which a
  read-only endpoint refuses.
- **The digest names the literals.** An audit record's digest is the
  SHA-256 of the statement's canonical text, literals included, so a reader
  of the audit log who guesses a low-entropy literal can confirm the guess.
  The audit view is human-UI-only.
- **Same-user processes.** The broker refuses connections without the
  session's token, but a same-user process can read the token from the
  agent's environment, as it can read the vault's files and guess its
  passphrase; Tier 1 key custody (SDS21–SDS23) is what moves those out of
  reach.
- **Platforms.** The sandbox path is implemented and verified on Linux; macOS
  is type-checked only, and Windows has no sandbox endpoint path.
- **No WebUI card** answers endpoint approvals yet; the REST routes are the
  surface.
- **MySQL and Redis** brokers do not exist; their protocols are refused at
  configuration time.

### History conversation model and delivery as implemented (SDS8)

The decisions below settle what § "History adapters on the conversation
model" and § "Delivery to agents" leave open. They are implemented in
`crates/ah-domain-types/src/conversation.rs` (the model),
`crates/ah-local-db/src/history.rs` and `history/query.rs` (the store seam,
search and sync cursors), `crates/ah-rest-server/src/handlers/history.rs`
(the REST endpoints), `crates/ah-rest-server/src/handlers/chat_tools.rs`
(the live chat tools), `crates/ah-rest-server/src/data_auth.rs` (the
token rules) and `crates/ah-cli/src/history_cmd.rs` with `history_cmd/`
(`ah history`, `ah mcp history`, the `ah chat-history` view).

**The model extends the live one.** `InboundMessage`, `BoundedThread` and
`ConversationUnit` moved from `ah-bot-manager` to
`ah_domain_types::conversation` (re-exported unchanged), so the history store,
which `ah-bot-manager` depends on, can build on them. A `HistoryMessage` is an
`InboundMessage` (its `platform_message_id` is the message's id within the
conversation) plus `role` (`self`, `other-human`, `bot`, `llm`),
`platformTime`, `editedAt`, `replyTo`, `reactions` and `attachments` (name,
media type, URL, extracted text). A `Conversation` carries its id, `source`,
`partition`, `platform`, `platformConversationId`, `unit`, `title`,
`participants`, first and last activity, `messageCount` and `url`. A
transcript maps onto a `BoundedThread` (the first message is the body, the
rest the comments). These are also the JSON of `/api/v1/history/*`, of `ah
history --format json` and of the MCP tools' structured content, so their
field names are a stable contract (a test pins them).

**The store seam, and what SDS3 replaces.** `ah_local_db::history::HistoryStore`
is the only interface readers use: sources, conversations, search, transcript,
thread, sync cursors. `EncryptedHistoryStore` implements it over today's
row-encrypted `chat_sessions` in `daemon.sqlite`, since SDS3 has not landed:

- a chat session is an `llm-chat-history` conversation partitioned by
  `<provider>:<account>` (the account e-mail, else the browser profile),
  exactly the partition names `[data-sources."llm-chat-history:<p>"]` uses; a
  coding session is a `session-history` conversation without a partition; each
  turn is a message, and a turn's citations are its attachments;
- the message fields a turn has no column for (reply parent, reactions,
  edits, another author, attachments without a URL) are kept inside the
  encrypted payload's metadata, so the model round-trips through the store;
- **search narrows with the blind index and verifies with FTS5 in memory.**
  The lowercased 3-grams of the query's indexable words are looked up as keyed
  HMACs in `chat_blind_index`, the candidates (at most 1 000, most recently
  active first; without an indexable word, the 2 000 most recent) are
  decrypted (the caps count only conversations of the sources the reader may
  read, classified by their plaintext columns first, so another source can
  neither crowd them out nor be measured through them), passed through the reader's content filter, and indexed in a
  private in-memory SQLite database with two FTS5 tables: `unicode61
remove_diacritics 2` for words, phrases and prefixes, and `trigram` for
  substrings. A conversation matches when every term matches in it (by word,
  or as a substring when every term has at least three characters); it is
  ranked by `bm25()` with the title weighted 3:1 (a substring-only match counts
  half), multiplied by a recency factor from 1.5 (active now) down towards
  1.0 over a few months. No FTS5 table is ever written to `daemon.sqlite`: its
  shadow tables would hold every word in the clear
  ([Encrypted-Chat-History-Database.md § 2.1](Encrypted-Chat-History-Database.md#21-threat-model)).
  SDS3's page-encrypted `history.sqlite` replaces the blind index and the
  per-query index with the on-disk FTS5 indexes it already plans; the query
  language, the model and every caller stay as they are. `Fts5HistoryStore`
  implements the whole seam with these semantics (built and tested on Linux,
  2026-11-17). What a chat or coding session keeps beside its transcript
  (origin, surface, profile, account key and label, source capture, summary)
  has no place in the model; the `ah chat-history` and
  `/api/v1/chat-history/*` readers reach it through a second seam,
  `ChatSessionStore`, which both stores implement alike (SDS3 cutover step
  2, 2026-11-18), and which `history.sqlite` keeps page-encrypted. The
  daemon does not use either SDS3 store yet (see
  [Encrypted-Chat-History-Database.md § Page-level encryption](Encrypted-Chat-History-Database.md#-page-level-encryption-of-the-history-database-sds2-sds3),
  "What the live cutover still needs");
- **content is filtered before it is indexed.** The REST layer passes the
  daemon's masking as the filter whenever the read is masked (always for an
  agent), so a masked secret can be neither matched (by a query or by the
  `participant` and `partition` filters) nor quoted in a snippet, and the
  masked count reaches the audit record. The filter covers every text
  field of the model, not only bodies and titles: ids (a message's, its
  author's, its reply parent and thread), reaction labels, attachment kinds,
  the partition, the platform and its conversation id; only the
  conversation's own id (the handle a reader passes back), the fixed
  vocabulary and the times are left as they are;
- **a read that finds nothing is a read.** A `404` by id and a
  `chat_recent_history` room lookup that finds nothing are audited as
  `not-found` records with no content and charged one snippet, so guessing
  ids or rooms costs budget and leaves a trail like any other read;
- **sync cursors** are rows of `history_sync_cursors` (source, partition, a
  position sealed under the history key, completion, a count), one per source
  partition. `sync_adapter` drives a `HistoryAdapter` a page at a time and
  writes each page's conversations, then its cursor; a page written twice is
  harmless because a conversation written again replaces itself, so an
  interrupted sync resumes after the last page whose cursor was written. The
  store refuses a page of a source it does not know and a conversation that
  does not belong to the page's partition (since SDS9 it holds the adapter
  sources too: [as implemented (SDS9)](#history-adapters-as-implemented-sds9)).

**The query language** is small on purpose: whitespace-separated terms that
must all match, `"quoted phrases"` (an unterminated quote runs to the end),
and `word*` prefixes of at least three characters. Everything else is literal
text: `OR`, `NOT`, `NEAR(…)`, `title:x`, `^x`, parentheses and SQL are
words. Each term is emitted as an FTS5 string literal (quotes doubled), the
one construct that cannot carry an operator, and the expression is a bound
parameter. A query is at most 512 bytes and 16 terms; an empty one, or one of
punctuation only, is `400`.

**REST: one source at a time.** `/api/v1/history` is a data endpoint of both
history sources, but unlike `/api/v1/chat-history` (which still needs a token
listing both, because it serves both at once) a session token needs to list
only **one** of them (`data_auth::requires_every_source`), and the handlers
then read exactly the sources the token lists:

| Route                                                                   | Reads                                                                 | Charged                           |
| ----------------------------------------------------------------------- | --------------------------------------------------------------------- | --------------------------------- |
| `GET /api/v1/history/sources`                                           | sources, counts per partition (no content)                            | bytes (partitions are accounts)   |
| `GET /api/v1/history/conversations`                                     | conversations, newest first (at most 200)                             | a snippet per conversation, bytes |
| `GET /api/v1/history/search?q=`                                         | conversation-level hits with a snippet                                | a snippet per hit, bytes          |
| `GET /api/v1/history/conversations/{id}`                                | one transcript                                                        | one transcript, bytes             |
| `GET /api/v1/history/conversations/{id}/thread?message=&before=&after=` | the messages around one (at most 50 on each side, plus replies to it) | one transcript, bytes             |

The filters are `source` (comma-separated), `partition`, `participant`,
`platform`, `after` and `before` (RFC 3339). For an agent session the read
covers the sources its token lists that the configuration still offers to
agents; asking for another source is `403 data-source-not-granted`, a
conversation of another source is `404` even by its id (its existence is not
disclosed), and when none of the token's sources is offered any more the read
is judged against them so the governance refuses it (`403`, audited). A human
reads every source by default. Every route goes through `ContentRead` like
the chat-history routes: the governance probe before anything is loaded, the
governing set recorded before anything is served (**first access joins the
session's governing set**, also for the sources listing), the budget, masking
and the hash-chained audit (resources `history/sources`, `history/search`,
`history/conversations/<id>[/thread]`, `history/recent/<room>`). The routes
are not in the published OpenAPI document, like the chat-history routes.

**`ah history`** (`sources`, `list`, `search`, `show`, `thread`; Markdown by
default, the model's JSON with `--format json` or `--json`;
[CLI/history.md](CLI/history.md)) never opens the store. Inside a session
(`AH_SESSION_TOKEN` set) it presents the token on the session listener
(`AH_DAEMON_SESSION_URL`), the only daemon port a sandbox reaches; a token
without the listener is an error, never a fallback to another credential or to
the store. Outside a session it uses a connection-bound GUI token minted over
the control socket, like `ah audit data-sources`, so the human's budget,
step-up and masking apply.

**`ah chat-history` as a view.** Inside a session, `ah chat-history list`,
`search` and `show` run as `ah history list|search|show` (`--kind chat` is
`--source llm-chat-history`, `coding` is `session-history`, `all` every source
the token lists; `--service` is the platform and `--browser-profile` a
participant; `--origin` has no counterpart and is ignored) and print `ah
history`'s output; `export` is refused. **Deviation:** outside a session they
keep reading the store directly (SDS6's step-up refusal and masking, no
budget or audit), because the plan requires their existing behaviour and
tests to keep working; moving the human path onto the daemon is left open.

**`ah mcp history`** serves `history_list_sources`, `history_search`,
`history_get_conversation` and `history_get_thread` over stdio (MCP
`2024-11-05`), each calling the same endpoint as the matching `ah history`
subcommand. The text content is the Markdown rendering and the structured
content the model's JSON. A refusal is a tool result with `isError: true` and
the status and problem type in its structured content (`403`,
`data-source-not-granted`), so the agent can reason about it. **Decision:**
the server runs only inside a session, with its token. An MCP client outside
Agent Harbor is an agent the daemon cannot govern, and serving it a human's
credential would give it the human's view without the session governance every
agent read is held to.

**The live chat tools.** `POST /api/v1/chat/tools/search-messages` and
`/recent-history` accept a session capability token on a single-user daemon
and on the session listener (`data_auth::is_session_tool_route`); every other
non-data route still refuses one. With a token that lists a history source,
search-messages adds the history hits of the token's offered sources in a
`history` field and recent-history adds the last `n` messages of the history
conversation the `room_id` names (its id or its platform id), both through the
same governed read path. The "corresponding source" of § "Delivery to agents"
is read as the conversation-model sources the token lists: today the two
history sources, and `messages` when SDS9 brings it. A refused history read
serves no history and says why in `historyError`, without failing the call.
**A session token is served the history only.** The live buffer
(`channel_messages`, the team chats a bot relays) is not a source a token can
list, so for a session `messages` stays empty and the Slack fallback is not
called; a token that lists no history source is refused with `403
data-source-not-granted`, as every session token was on these routes before
SDS8: admitting one would serve a sandboxed session the live buffer, unmasked,
unbudgeted and unaudited. (SDS9's `messages` source holds the adapters'
history, which a token listing it now reads here; the live buffer is still
not served to a session: an open item of SDS9.) Without a token the tools answer exactly
as before.

**What SDS8 does not do.** Known gaps:

- **Per-item partition governance** is still coarse: a read of a source is
  judged by the source and all its configured partitions together (SDS7),
  although every conversation now carries its partition. A grant that names
  only a partition (`llm-chat-history:<p>`) reads nothing on the history
  routes: the token must list the source itself (fail closed).
- **Attachment text is not searched** today: the blind index covers titles and
  message bodies only, so the candidates never include a conversation that
  matches only in an attachment. SDS3's FTS indexes can cover it. (Since
  SDS9 the adapter sources' blind index covers attachment text, and every
  search matches and quotes it.)
- **The blind index caps what it indexes** (4 096 words and 3-grams per
  conversation, secrets and stop words excluded), so a word far into a long
  conversation may not make it a candidate; the old ranker had the same limit.
- **No production adapter writes sync pages yet**: the cursors and the driver
  exist and are tested with a deterministic adapter; SDS9's adapters and
  SDS11's background backfill are their first writers. The existing
  `chat_backfill_cursors` of the web LLM backfill stay where they are.
  A page carries a partition label, not the provider account id a backfill
  provider's chat must be keyed by
  ([Chat-History-Sync-State.md](Chat-History-Sync-State.md) §4.4 invariant 1),
  so the store refuses a page of `chatgpt`, `claude`, `gemini` or `grok`
  until those adapters carry the key. (Since SDS9 a page carries its
  provider account, `SyncPage::account`, and such a page is keyed
  `id:<account id>`.)
- **The WebUI and the GUI** still read `/api/v1/chat-history`.
- **Platforms.** The CLI, MCP and REST parts are platform-neutral and verified
  on Linux, the sandbox path through the real Linux sandbox; macOS and Windows
  have not run them.

### History adapters as implemented (SDS9)

The decisions below settle what § "History adapters on the conversation
model" leaves open. They are implemented in `crates/ah-history-adapters`
(the adapters, their HTTP edge, the extraction, the deterministic doubles),
`crates/ah-config-types/src/data_sources/history_accounts.rs` (the account
configuration), `crates/ah-local-db/src/history.rs` and
`history/adapter_store.rs` (the store), `crates/ah-rest-server/src/history_sync.rs`
and `handlers/history.rs` (the daemon's runner and `POST
/api/v1/history/sync`), `crates/ah-domain-types/src/client_stores.rs` (the
client stores the sandbox hides), and `crates/ah-cli/src/history_cmd.rs`
(`ah history sync`, the Apple Messages reader). The user guide is
[docs/guides/connecting-communication-history.md](../docs/guides/connecting-communication-history.md).

**One source per family.** Team chat and personal messaging write
`messages` (the data-source table above lists both kinds of platform under
it), e-mail writes `email`, and forums and issue trackers write a new kind,
`forums`, because the table has no kind for them and an issue tracker's
reviews are not the user's chats: a grant for Slack must not also be one for
GitHub. `forums` is a history kind like the others (it can be partitioned, it is in the
schema, offered to agents only by the user's configuration).

**One partition per account, keyed by the provider's id.** An account's
partition is `<platform>:<provider account id>` (☐ with the host on a
self-hosted server, below), the id the platform's own
identity call names (`auth.test`'s `<team id>.<user id>`, Gmail's profile
address, Graph's user id, GitHub's and GitLab's numeric user ids, the IMAP
login or `<login>@<host>`), never
a label the user chose, so two labels of one account cannot split it and a
renamed account keeps its history (the HBR8 lesson,
[Chat-History-Sync-State.md](Chat-History-Sync-State.md) §4.4 invariant 1).
Every sync page carries its account (`ah_local_db::history::SyncAccount`),
and the store refuses an adapter page without one, written to another
partition, or holding another platform's conversation. A configured
`account` pins the id: a credential that signs in as another account fails
the sync rather than fill another partition. An export or a local store has
no identity call, so its configuration must name its `account`. The same
page shape now carries an `llm-chat-history` page's provider account, which
the store keys `id:<account id>` (closing the SDS8 gap).

☐ **Partitions on other servers.** For an account whose `api-base` isn't the
platform's public one (a GitHub Enterprise or a self-managed GitLab server), the
partition is `<platform>:<host>:<provider account id>`, the form that
[`forge-accounts`](Configuration.md) already uses for GitLab. The host is the lower-case ASCII (IDNA) host of `api-base` without a trailing dot, with its port
when that isn't 443. Partitions on the public servers keep their names. An account
whose host changes starts a new partition.

An existing partition of such an account is renamed at the first sync after the
update, when exactly one configured account maps to it. Otherwise it keeps its old
name and gets no new pages, and `ah history sync` says so. A grant isn't carried
over to the new name: the user is asked again. _Design choice, 2026-12-23._

**Accounts.** `[history-accounts.<name>]` (`platform`, `credential`,
`account`, `api-base`, the IMAP `host`/`port`/`security`/`username`/`mailboxes`,
GitHub `repositories`, an export's `path` and `self-names`, `max-pages`) is
defined only by a layer that may widen, like an endpoint's or a directory's
definition: a repository that could define an account could make the daemon
send a vault credential to an API base of its choosing, or read a file of its
choosing into the history. A definition from another layer is ignored and
reported. The credential is only a `vault:<name>` reference to a vault service
credential, resolved in the daemon by the endpoint brokers' resolver; a
value is a configuration error whose message never repeats it. An API base
is https, or http only to a loopback host; IMAP is TLS from the first byte
(RFC 8314), plaintext only to a loopback server.

**The daemon runs the adapters; a human starts them.** `POST
/api/v1/history/sync` (`ah history sync [--account <name>]`) is served to a
human UI only: an agent session (whatever it is granted, on either listener)
and a REST credential get `403`, because a sync makes the daemon sign in to
the user's accounts. `ah history sync` refuses inside a session before it
asks. One sync of an account runs at a time (a second is reported `busy`).
Each account's outcome is reported without content or credential (the
partition, the conversations written, whether it is complete, or the failure's
kind: `auth`, `rate-limited`, `malformed`, `status`, `transport`,
`account-mismatch`, `credential`, `config`, `io`), and audited as a
`data-source.sync` record naming the account by its configured name, never
by the provider id its partition holds. A complete cursor is reopened before
a sync (`HistoryStore::reopen_sync_cursor`), and every adapter's final
position is a valid start for an incremental pass (Slack's newest `ts`,
Gmail's `after:`, IMAP's highest UID per mailbox and `UIDVALIDITY`, GitHub's
`since`, an export's fingerprint, Apple Messages' highest `ROWID`).
Scheduling syncs in the background is SDS11's.

**The store keeps the adapter sources apart and sealed.** They are written to
`history_conversations` and `history_blind_index` in the history database,
never to `chat_sessions`: every legacy reader of `chat_sessions` (the
`/api/v1/chat-history` tree, the WebUI's sidebar, `ah chat-history`) serves
that table to any reader of `llm-chat-history` and `session-history`. A
conversation's id is minted by the store as a keyed HMAC (`msg-…`, `mail-…`,
`forum-…`), so no account or address is part of the handle a reader gets;
its partition is on disk only as a keyed tag (for filtering and counting) and
sealed (opened only to name it in the sources listing); its cursor row is
keyed by the same tag; the transcript is sealed whole under its own
conversation key with its id and source as associated data. A test reads
the database file and its write-ahead log and finds neither the account id,
the partition, a content word nor an attachment's text. Writing a
conversation again **merges** it (messages united by id, the newer copy
winning; the activity range widened; at most 5 000 messages kept, the
newest), so an incremental page writes only what is new and a page written
twice stays harmless. One search spans both tables, in one order of
recency, with the decrypt caps still counting only readable sources.

**Conversations.** A sliding window (a channel, a chat) is cut into one
conversation per channel and UTC day, `<channel>/<YYYY-MM-DD>`, with a
thread's replies kept in the day of the message they reply to; a mail
thread, an issue, a pull request and a discussion are bounded threads,
whole. Replies carry `replyTo` (and `thread_ref` within a thread): Slack's
`thread_ts`, e-mail's `In-Reply-To` (threads by the first `References` id,
RFC 5322 § 3.6.4, or Gmail's thread id), GitHub's review comments'
`in_reply_to_id` (or their review), discussions' replies, Telegram's
`reply_to_message_id`, Apple Messages' `thread_originator_guid`. Roles: the
account's own id or address is `self`, bots, integrations, `Auto-Submitted`
mail (RFC 3834) and system lines are `bot`.

**Extraction quality.** Slack `mrkdwn` (emphasis, links, `<@U…>` and `<#C…>`
mentions resolved to names through `users.info`, cached, special mentions,
the three entities; code verbatim), e-mail HTML (structure, emphasis, links
with `http`, `https` or `mailto` targets only, lists, quotes, code; scripts,
styles and the head dropped; entities decoded) and Telegram's text entities
become Markdown; GitHub's and Discord's bodies are Markdown already.
Attachment text is read from text attachments (any `text/*`, JSON, XML, YAML,
CSV, source files; HTML as Markdown), at most 1 MiB read and 64 KiB kept,
and is indexed and searched with the body; binary formats keep their name
and type only.

**Bounds on hostile input.** Every platform's content is someone else's to
write (an e-mail's sender, any member of a Slack channel, whoever made an
export), so the extraction is bounded in time and size: the Markdown
converters run in time linear in their input, with list indentation and
quote nesting capped at eight levels and a link inside a link (which HTML
forbids) not nested again; one message keeps at most 256 KiB of body and 100
attachments; a thread follows at most 50 pages of comments, reviews or
discussions (a server answering with a next page forever is cut there). An
e-mail that cannot be read (larger than 25 MiB or the response bound, or not
a message) is skipped with a warning naming its provider id rather than
failing its page, since a message anyone can send must not stop the
account's sync; and Gmail's incremental mark is its own receive time
(`internalDate`), never the `Date` header a sender writes, which a date in
the future would otherwise turn into "only mail after it" for every later
pass.

**The HTTP edge** (`ah_history_adapters::http`): `429`, and a `403` that says
it is a rate limit, wait the `Retry-After` (seconds or HTTP date, bounded at
five minutes) or `x-ratelimit-reset`, else back off exponentially; server
errors and transport failures back off; six attempts in all. `401` (or a
non-rate-limit `403`) ends the sync as `auth`. The credential is sent only to
the API's host, with the base's scheme and port, and to Slack's file host
over https only (a plain-http base, accepted only on loopback, never carries
it off the host): a `Link` URL or file URL elsewhere is not followed,
redirects are never followed, and responses are bounded (32 MiB). Platform error text is scrubbed of token shapes before it is kept.
Slack calls are paced to its Tier 3 rate.

**Platform choices.** Slack: the Web API with a user token (the member's
conversations through `users.conversations`), and the workspace export.
Discord: the data package, not the API, because reading a user's history
with the user's own token automates a user account, which Discord's terms
forbid.
Telegram: the Telegram Desktop JSON export; the user-account (MTProto) API is
not implemented. WhatsApp: the chat export (its times carry no zone and are
read as UTC). GitHub: issues, pull requests, reviews and review comments
through REST with the user's token, discussions through GraphQL for
configured repositories. Outlook: Microsoft Graph (the messages oldest first,
each read as MIME, threaded by Graph's `conversationId`), partitioned by the
Graph user id. GitLab: the configured projects' issues and merge requests
with their discussions (a discussion's notes reply to its first note;
system notes are `bot`), since its API lists no cross-project
"involved" issues. Gmail and Outlook take an access token or a refresh
token exchanged at each sync (`ah_history_adapters::oauth`). This deviates
from "the existing
`ConversationalChannel` adapters' `fetch_thread`": the bot manager's GitHub
client authenticates as a GitHub App installation, not as the user, so the
history adapter fetches the same thread shape (`GithubAdapter::fetch_thread`,
mapping onto `BoundedThread`) with the user's token. Apple Messages: the
`chat.db` store, read by a helper process (`ah history read-apple-messages`,
spawned by the daemon with bounded output and time) with the hardened
read-only open that leaves no side file, because the history key must never
share a process with the parse of a foreign database (the SDS2 isolation
condition); an attachment is read only from inside the store's own
`Attachments` directory. An export's files are read only when they are
regular files that resolve inside the export: a linked file is refused, and
so is a path through a directory link that leads out of the export (an
unzipped archive can carry links); a file above 512 MiB is refused.

**The sandbox hides the client stores.** The `sensitive-data` set gains the
local stores of the mail and chat clients (`client_stores.rs`: the Slack,
Discord, Element, Teams and Zulip desktop apps, Telegram Desktop, Signal
Desktop, WhatsApp, Apple Messages, Apple Mail, Outlook, Thunderbird,
Evolution, Geary, KMail, Mailspring and `~/Maildir`, with their Flatpak and
Snap locations, Ubuntu's default Thunderbird among them),
resolved from the launch's `HOME`, `APPDATA` and `LOCALAPPDATA` on each
platform, and hidden wherever Agent Harbor's own state is (the Linux mount
backend, the Seatbelt deny rules, every resolved `SandboxSpec`; no profile
can un-hide them). The `path` of every history account is hidden like a
directory source a session is not granted, whatever the session is granted.

**What SDS9 does not do.** Known gaps:

- **No live account was used**: every adapter is verified against its
  platform's documented API through loopback doubles; a live run per
  platform is open.
- **Platforms outstanding**: Discourse, Microsoft Teams, Zulip, Matrix,
  Signal, and a Telegram user-account client.
- **An incremental Slack pass** does not see a new reply to a thread whose
  root is older than the last pass.
- **The live channel buffer** (`channel_messages`) is still not served to a
  session; the `messages` source holds the adapters' history only.
- **Per-item partition governance** stays as coarse as SDS7 and SDS8 left it.
- **Binary attachments** (PDF, office documents, images) are not read.
- **Windows** does not hide history account paths (it hides no directory
  source yet); macOS and Windows have not run the adapters' suites.
- **A deleted message stays**: the merge only adds and replaces, no adapter
  reports a deletion, and the store has no way to forget a conversation, so
  a message withdrawn on its platform is still served (masked like the rest)
  ([issue](../issues/2026-10-26-a-message-deleted-on-its-platform-stays-in-the-history-for-good.org)).
- **An e-mail's `self` role trusts its `From` header**, which a sender can
  set to the user's address
  ([issue](../issues/2026-10-26-an-e-mail-whose-from-header-names-the-user-is-marked-as-the-user-s-own.org)).
- **An export is parsed whole on a daemon runtime worker**, with a bound per
  file but none per export
  ([issue](../issues/2026-10-26-an-export-sync-parses-the-whole-export-on-a-daemon-runtime-worker.org)),
  and **IMAP buffers a message whole** before its size is checked
  ([issue](../issues/2026-10-26-the-imap-adapter-reads-a-message-whole-before-it-checks-its-size.org)).
- **Platform terms**: the Slack user-token and Gmail/Graph reads use the
  platforms' documented APIs under the user's own credential; Discord is
  read only from the data package because its terms forbid automating a user
  account. A live run should confirm each platform's rate limits and scopes.

## Planned Changes

- ✓ Fix the key-handling defects and hide Agent Harbor's state in all sandbox
  profiles (SDS1).
- ☐ Page-level encryption of the history and daemon databases
  ([Encrypted-Chat-History-Database.md § Planned Changes](Encrypted-Chat-History-Database.md#planned-changes))
  (SDS2–SDS4).
- ✓ Daemon authentication for data endpoints; session capability tokens for every
  session (SDS5). Verified on Linux and on macOS CI.
- ⚠ Step-up, read budgets, masking and audit (SDS6). Verified on Linux; the macOS
  and Windows user-presence prompts are pending CI.
- ⚠ Data-source configuration, the `data-sources` grant, and composition with
  repository routing, including custom providers (SDS7). Verified on Linux;
  Windows does not hide directory sources yet.
- ⚠ The history conversation model, `ah history` CLI and `ah mcp history`
  server for agents, over the LLM-chat and session-history sources (SDS8).
  Verified on Linux, through the real sandbox; macOS and Windows have not run
  it ([as implemented](#history-conversation-model-and-delivery-as-implemented-sds8)).
- ⚠ History adapters for team chat, personal messaging, e-mail, and forums and
  issue trackers (SDS9): Slack (API and export), Gmail, Outlook, IMAP, GitHub,
  GitLab, the Telegram, Discord and WhatsApp exports and Apple Messages,
  verified on Linux against platform doubles; Signal, Teams, Zulip, Matrix,
  Discourse and a Telegram user-account client are outstanding
  ([as implemented](#history-adapters-as-implemented-sds9)).
- ⚠ Authenticated endpoints: protocol-aware brokers for databases and RPC
  services, with allowlists, dynamic approval, budgets and audit (SDS10).
  Verified on Linux; macOS is type-checked only and Windows has no sandbox
  endpoint path yet ([as implemented](#authenticated-endpoints-as-implemented-sds10)).
- ☐ A governed source confines the session's egress to its allowed LLMs, with
  an audited `accept-open-egress` opt-out per grant (SDS29;
  [§ Session availability](#session-availability-three-conditions-all-required)).

Milestones: [milestones/2026-10-16-Sensitive-Data-Sources.milestones.org](../milestones/2026-10-16-Sensitive-Data-Sources.milestones.org).

## Open Questions

- **Custom provider identity.** The routing model's provider vocabulary is a
  closed enum without self-hosted endpoints. SDS-REQ3 needs `custom:<id>`
  providers there too. The routing campaign (RAR4–RAR6) must decide whether to
  add it there or here. Settled by SDS7: here, as `[llm-providers.<id>]` named
  `custom:<id>` next to the closed enum
  ([as implemented](#data-sources-grants-and-routing-as-implemented-sds7)).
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
- A step-up lifts masking grant-wide: the whole conversation is unmasked for
  the grant's lifetime and masked again when the grant ends; each reveal and
  each clipboard copy appears in the audit log.
