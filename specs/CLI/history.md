# AH CLI: History

[← Back to CLI Overview](README.md)

---

## History (`ah history ...`, `ah mcp history`)

Search and read the history sources (`llm-chat-history`, `session-history`,
and since SDS9 the adapter sources `messages`, `email` and `forums`) through
the daemon, with one search across every source the caller may read
and normalized transcripts. Agents use these commands inside their sessions;
a user can use them at a terminal too.

Under the **CLI Specifications vs. Domain Specifications Principle**, this
document defines terminal syntax, options, output and error codes. For the
conversation model, the per-source access rules, budgets, masking, audit and
governance, see the domain specifications:

- [Sensitive-Data-Sources.md § History conversation model and delivery as implemented (SDS8)](../Sensitive-Data-Sources.md#history-conversation-model-and-delivery-as-implemented-sds8)
- [Encrypted-Chat-History-Database.md](../Encrypted-Chat-History-Database.md)

```text
ah history [--json] <SUBCOMMAND>

SUBCOMMANDS
  sources    The history sources you may read, with conversation counts
  list       Conversations, most recently active first
  search     Search every readable source at once
  show       Print one conversation as a normalized transcript
  thread     Print the messages around one message of a conversation
  sync       Sync the configured history accounts (outside a session only)

FILTERS (sources, list, search)
  --source <SOURCE>          Only this source; repeatable
  --partition <PARTITION>    Only this account partition (<platform>:<account>;
                             planned for a self-hosted server:
                             <platform>:<host>:<account>)
  --participant <NAME>       Only conversations with a participant containing NAME
  --platform <PLATFORM>      Only this platform (chatgpt, claude, an agent's name)
  --after <INSTANT>          Only conversations active at or after it (RFC 3339)
  --before <INSTANT>         Only conversations begun at or before it (RFC 3339)

OUTPUT (every subcommand)
  --format markdown|json     Markdown (default) or the model's JSON
  --json                     Shorthand for --format json
```

### `ah history search <QUERY> [FILTERS] [--limit N]`

`QUERY` is whitespace-separated terms that must all match, `"quoted phrases"`
and `word*` prefixes (at least three characters). Everything else is literal
text, so `OR`, `NOT`, `NEAR(…)`, `title:x` and parentheses are words. A term
of three characters or more also matches as a substring. `--limit` is 1 to 100
(default 20). Hits are conversations, best first (relevance, then recency),
each with a snippet and the id of the matched message.

### `ah history show <CONVERSATION> [--source S]`

Prints the conversation: a `#` title, its facts (id, source, partition,
platform, participants, activity, URL), then one `##` section per message
(`You`, `Participant`, `Bot` or `Assistant`, the message id and time) with the
message body, its attachments and reactions.

### `ah history thread <CONVERSATION> --message <ID> [--before N] [--after N]`

The messages around message `ID`: `N` before and after it (default 5, at most
50 each), plus the messages that reply to it. The output says when earlier or
later messages are not shown.

### `ah history list [FILTERS] [--limit N]` and `ah history sources`

`list` prints conversations newest first (`--limit` 1 to 200, default 50).
`sources` prints each readable source with its conversation count, last
activity and partitions.

### `ah history sync [--account NAME]... [--format markdown|json]`

Asks the daemon to run the history adapters of the configured accounts
(`[history-accounts.<name>]`, every account by default; `--account` is
repeatable) and prints one line per account: its adapter, source and
partition, and the conversations written and whether it is up to date, or why
it failed (`auth`, `rate-limited`, `malformed`, `status`, `transport`,
`account-mismatch`, `credential`, `busy`, `config`, `io`). It runs outside a
session only (inside one it exits with an error before asking the daemon),
and the daemon refuses it to anything but a human UI (`403`). An account that
is not configured is `404`. See
[Sensitive-Data-Sources.md § History adapters as implemented (SDS9)](../Sensitive-Data-Sources.md#history-adapters-as-implemented-sds9)
and the guide
[connecting-communication-history.md](../../docs/guides/connecting-communication-history.md).

### Credentials

The commands never open the history store.

- **Inside a session** (`AH_SESSION_TOKEN` is set) they present the session's
  capability token on the daemon's session listener (`AH_DAEMON_SESSION_URL`)
  and read only the sources the session is granted. Without the listener they
  fail; they never fall back to another credential.
- **Outside a session** they use a connection-bound GUI token minted over the
  daemon's control socket, like `ah audit data-sources`.

### Errors

A refusal exits non-zero with `Error: <status> <problem>: <detail>` on stderr,
for example `403 data-source-not-granted` (the session is not granted the
source), `403 disjoint-data-source-policy` (the session's LLM account is
outside the source's allowed set), `429 read-budget-exhausted`, `403
step-up-required` (a human whose budget is spent, or a `human-access =
"step-up"` source; step up in the WebUI), `404` (no such conversation in the
readable sources) and `400` (an invalid query or filter).

### `ah chat-history` inside a session

Inside a session `ah chat-history list`, `search` and `show` run as `ah
history list|search|show` and print `ah history`'s output: `--kind chat` is
`--source llm-chat-history`, `coding` is `--source session-history`, `all`
every granted source; `--service` is `--platform`, `--browser-profile` is
`--participant`; `--origin` is ignored. `ah chat-history export` is refused
inside a session. Outside a session these commands are unchanged
([chat-history.md](chat-history.md)).

### `ah mcp history [--stdio]`

A Model Context Protocol server over stdio (one JSON-RPC 2.0 message per line,
protocol `2024-11-05`) with the tools:

| Tool                       | Arguments                                                                                         |
| -------------------------- | ------------------------------------------------------------------------------------------------- |
| `history_list_sources`     | none                                                                                              |
| `history_search`           | `query` (required), `sources`, `partition`, `participant`, `platform`, `after`, `before`, `limit` |
| `history_get_conversation` | `conversation_id` (required)                                                                      |
| `history_get_thread`       | `conversation_id`, `message_id` (both required), `before`, `after`                                |

Each result's text is the Markdown of the matching `ah history` subcommand and
its `structuredContent` the JSON. A refusal is a result with `isError: true`
and `structuredContent` `{error, status, problem}`. The server runs only
inside a session and exits with an error outside one.
