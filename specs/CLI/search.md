# AH CLI: Codebase and Semantic Search

[← Back to CLI Overview](README.md)

---

## 14) Search (`ah search`)

Unified access to the [Semantic Index](../Semantic-Index.md). Searches across specs, documentation, memory files, and dependency docs using hybrid BM25 + vector search.

### ah search

```text
ah search [OPTIONS] <QUERY>

DESCRIPTION
  Search across all indexed content using hybrid keyword + semantic search.
  Returns ranked results with relevance scores and text snippets.

OPTIONS
  --specs                    Limit search to specification files
  --docs                     Limit search to dependency documentation
  --code                     Limit search to code documentation
  --memory                   Limit search to agent memory files
  --sessions                 Search sessions instead of documentation; <QUERY> is
                             in the session-search language (--help-query)
  --agent <AGENT>            Shorthand for the operator agent:<AGENT>
  --count                    With --sessions: print the number of hits
  --ids-only                 With --sessions: print the session id of each hit
  --help-query               Print the session-search language and what the hub
                             serves of it
  --server <NAME|URL|all|none>  Upstream servers a --sessions search reaches besides this machine (default: all)
  --executor <NAME|all>      Enrolled executors the servers fan out to (default: all)
  --include-native <BOOL>    Include external agent-native sessions (default: true)
  --timeout <SECS>           Time each executor has to answer (default: 3)
  --mode <hybrid|keyword|grep>  Search mode (default: hybrid)
  --limit <N>                Maximum results (default: [semantic-index] max-results, else 10)
  --format <text|table|json|jsonl>
                             Output format (default: text; for --sessions, text and
                             table print one row per hit, json and jsonl are the
                             versioned forms below)
```

`--sessions` is the federated session search of
[Federated-Session-Search.md](../Federated-Session-Search.md) §3: this
machine's daemon searches its own sessions and native session stores and asks
the upstream servers `--server` names, each of which searches every session it
recorded or imported ([Fleet-Session-Archive.md](../Fleet-Session-Archive.md)
§4), in full, and fans out to its enrolled executors. A session that created a
pull request ranks ahead of sessions that only listed it. The output states
the search's scope: how many servers and executors answered, and which ones did
not answer within `--timeout`. The table has one row per hit
(score, session, agent, kind, origin, update time, title), then where the match was
and the snippet, the working directory, and the session's provenance where it
has one (`native: <host>:<path> (native id <id>)`, an imported session's). The
kind is `harbor` for a session the server holds and `native` for one found in
place; it does not tell imported from recorded sessions (FSA10). `--format json` prints the hits, each with the
`origin_server` and `origin_node` it came from. A `--sessions` search takes the
authentication flags every REST command takes (`--api-key`,
`--bearer-token`, `--team`, `--remote-server`). On this machine's daemon the
search is a data endpoint of the `session-history` source
([Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) § "Daemon
authentication as implemented (SDS5)"), so without those flags the command
presents a data credential the way `ah history` does: inside a session the
session's capability token, otherwise a GUI token minted over the daemon's
control socket for the run. The daemon charges the read to the caller's read
budget, masks credentials in titles and snippets and audits it.

### Session search query (HSS3)

`<QUERY>` of a `--sessions` search is read in the session-search language
([Hub-Synced-Session-Search.md → "The session-search query language (HSS2)"](../Hub-Synced-Session-Search.md#the-session-search-query-language-hss2))
by the language's one parser, before the hub is asked
([→ "The CLI (HSS3)"](../Hub-Synced-Session-Search.md#the-cli-hss3)). The
words of the command line are joined by spaces into one query; quote a
query that holds `"` or `?` for the shell.

- A query with an error is refused with every error and the hub is not
  asked (exit 2). For people, each error's code and message, and the query
  with the term underlined (`~`) and a caret (`^`) under the operator, on
  stderr. Under `--format json`, one document on stdout:
  `{"schema_version": 1, "query": "...", "errors": [{"code", "operator", "position", "start", "end", "message"}]}`,
  positions in characters from 0, `end` exclusive; under `--format jsonl`
  the same object on one line with `"record": "error"`.
- `?key:` is `key:`. `--agent <a>` appends `agent:<a>` to the query.
  `--server` names the hub; it is not an operator.
- Today's hub serves plain words and URLs (sent as `q`) and one `agent:`
  value (sent as `agent`). A URL (`scheme://…`) is literal text and needs no
  quotes. Every other operator parses but is refused with the code
  `not_served` naming it: scopes, the other filters, `-agent:`, several agents,
  time keys, `sort:`, `"phrases"`, `prefix*` and exclusions (`-draft`, the
  operator `-`; the hub would read it as the word it excludes). They are
  never dropped, sent as words or applied to the hits on this side. A pending `?` term is
  `incomplete_key`; a query with no term is `missing_query`.
- `ah search --help-query` prints the grammar, the keys (generated from the
  key catalogue), examples, and what the hub serves. The agents' guide is
  `ah-lib/skills/Session-Search.md`.

### Session search output

`--format table` (and `text`): one row per hit (below), then a `resume:` line
with the command that continues the session, when its agent has one.

`--format json`: one document. The fields are stable; `schema_version` is
raised only when a field is removed or changes meaning.

| Field            | Meaning                                                                                                                        |
| ---------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `schema_version` | `1`                                                                                                                            |
| `query`          | The query the command parsed: the words and the flags' operators                                                               |
| `request`        | What was sent: `q`, `agent` (or `null`), `limit`, and `server` (the `--server` value, `local` for this machine's daemon)       |
| `total_hits`     | The number of hits                                                                                                             |
| `truncated`      | More sessions were candidates than one search verifies                                                                         |
| `index_pending`  | Sessions of the tenant not yet indexed when the hub answered; above 0, the search may miss them                                |
| `elapsed_ms`     | The hub's time                                                                                                                 |
| `index_features` | The index features of the store that answered                                                                                  |
| `unserved`       | Parts of the query the store could not serve fully (`part`, `needs`, `reason`)                                                 |
| `suggestions`    | Did-you-mean words                                                                                                             |
| `hits`           | Best first: each the hit of [Federated-Session-Search.md](../Federated-Session-Search.md) §5, and `resume_command` (or `null`) |

A hit's fields: `session_kind` (`agent_harbor` or `agent_native`),
`session_id`, `title`, `origin_server`, `origin_node`, `created_at`,
`updated_at`, `matched_snippet`, `score`, `has_filesystem_snapshots`; for
`agent_harbor` also `task_id`, `agent_type` and, where the session has them,
`native_session_id`, `native_file_path`, `node_hostname`,
`working_directory`, `matched_in`, `pull_requests`; for `agent_native`
`source_agent`, `node_hostname`, `native_file_path`, `working_directory`,
`resumable`, `forkable`.

The hits are in the hub's order, which the CLI never changes: by default the
shared ranking of the FTS5 store, specified by SDS30 (TODO: cite the SDS30
ranking section once it lands; section pending); `sort:` asks for another
order where the hub serves it. `score` is the hub's, and it is **not
comparable across hubs or backends** (SQLite and PostgreSQL rank over
different candidate sets and score the same hits differently;
`issues/2026-12-01-history-search-scores-differ-between-sqlite-and-postgresql-because-bm25-ranks-over-different-candidate-sets.org`)
nor across queries.

`--format jsonl`: one object per line. Each hit is a line with
`"record": "hit"`, `"schema_version": 1`, the hit's fields and
`resume_command`; the last line is `"record": "summary"` with every field of
the JSON document but `hits`.

`--count` prints the number of hits; `--ids-only` prints each hit's session
id on its own line. Under `--format json|jsonl` they print one object:
`{"schema_version": 1, "count": N, "truncated": false}` or
`{"schema_version": 1, "ids": [...], "truncated": false}`. A count counts one
response: without `--limit` it asks for the hub's maximum, 100.

`resume_command` is `ah session resume [--server <s>] <id> --agent <agent>`
for a Claude Code or Codex session the hub holds
([Fleet-Session-Archive.md](../Fleet-Session-Archive.md) §5), `ah session
resume [--server <s>] --native <agent>:<id> --executor <node>
--non-interactive --message '<next turn>'` for a resumable native one found
in place, else `null`. It never carries a credential.

`ah session show <ID> --around <QUERY>` reads `<QUERY>` the same way and
takes plain words only. It prints the excerpt and, last, `Continue this
session: <command>` (or why there is none); with `--json`, the excerpt with
`resume_command`.

### Exit status

For `ah search --sessions` and `ah session show --around`:

| Status | Meaning                                                                                                                     |
| ------ | --------------------------------------------------------------------------------------------------------------------------- |
| 0      | The search found sessions (the excerpt found a match)                                                                       |
| 1      | The request failed (transport or server); under `--format json` or `jsonl` also reported as a `request_failed` error object |
| 2      | The query was refused (a language error, `not_served`, `incomplete_key`, `missing_query`) or the flags were misused         |
| 3      | The search ran and found no session (the excerpt found no match)                                                            |

`ah search --help-query` exits 0.

EXAMPLES:

```bash
# Search across all indexed content
ah search "how does session forking work"

# Search only specs
ah search --specs "ACP bridge configuration"

# Search dependency docs
ah search --docs "tokio spawn task"

# Search agent memory
ah search --memory "authentication decisions"

# Search all sessions (AH and native) on this machine, the connected servers and their executors
ah search --sessions "database migration retry"

# Search this machine's sessions only
ah search --sessions --server none "lease conflict"

# Search this machine and the server `work`, as a table
ah search --sessions --server work --format table "jittered backoff after a lease conflict"

# Search sessions filtered to Claude Code on a specific server (--agent is agent:)
ah search --sessions --agent claude-code --server work "refactor auth middleware"
ah search --sessions --server work "@claude-code refactor auth middleware"

# Find the session that saw a pull request, by its URL (no quotes needed)
ah search --sessions https://github.com/example-org/ledger/pull/4242
ah search --sessions --format json https://github.com/example-org/ledger/pull/4242

# The query language, and what the hub serves of it
ah search --help-query

# For scripts and agents: one hit per line, then a summary; or only the ids
ah search --sessions --format jsonl "lease conflict"
ah search --sessions --ids-only "lease conflict"
ah search --sessions --count "lease conflict"; echo "exit $?"   # 3 when none

# Search sessions output as JSON
ah search --sessions --format json "sqlite foreign keys"

# Combine scopes
ah search --specs --memory "sandbox filesystem isolation"

# JSON output for scripting
ah search --limit 5 --format json "workspace detection"
```

Documentation search ranks with the embedding provider of the
`[semantic-index]` configuration
([Semantic-Index.md § Embedding Providers](../Semantic-Index.md#embedding-providers)):
the local model unless configured otherwise, and an endpoint only when a
trusted scope names it. When it ranks by keywords alone although `hybrid` was
asked for, it prints `keyword-only: <reason>` on stderr (no provider, the
provider failed, or no vectors of the model yet), and when only part of the
index has vectors, how many. A repository value of a trusted-only key is
reported as a `warning:` line and ignored. Each result is printed as
`path#anchor` of its section. The JSON output is the results array.

Inside a Reprobuild workspace, documentation search covers every repository
the workspace has enabled, with one query
([Semantic-Index.md § Workspace Search](../Semantic-Index.md#workspace-search)).
Each result is printed as `<repository>: path#anchor`, and in the JSON output
each result carries a `repository` field. When the repositories cannot be
listed, it prints `note: searching this repository only: <why>` on stderr and
searches the repository it runs in.

For full details on federated session search across remote servers and enrolled executors, see [Federated Session Search](../Federated-Session-Search.md).

### ah search reindex

```text
ah search reindex [OPTIONS]

DESCRIPTION
  Bring the semantic index up to date: re-index documents whose content or
  chunking changed, remove documents whose files are gone, and embed every
  chunk that has no vector of the configured model (all of them after a
  change of model). Inside a Reprobuild workspace it does this for the index
  of every repository of the workspace.

OPTIONS
  --stats                    Show index statistics after reindex, with vector coverage
  --rebuild                  Start from an empty index
```

### ah search refs

```text
ah search refs <FILE>

DESCRIPTION
  Show the cross-reference graph for a document.
```

### ah search orphans

```text
ah search orphans

DESCRIPTION
  Find indexed documents with no incoming cross-references.
```

---

[← Back to CLI Overview](README.md)
