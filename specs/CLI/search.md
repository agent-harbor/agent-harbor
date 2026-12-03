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
  --sessions                 Search sessions instead of documentation
  --agent <AGENT>            Filter sessions by agent type (e.g. claude-code, codex, opencode)
  --server <NAME|URL|all|none>  Upstream servers a --sessions search reaches besides this machine (default: all)
  --executor <NAME|all>      Enrolled executors the servers fan out to (default: all)
  --include-native <BOOL>    Include external agent-native sessions (default: true)
  --timeout <SECS>           Time each executor has to answer (default: 3)
  --mode <hybrid|keyword|grep>  Search mode (default: hybrid)
  --limit <N>                Maximum results (default: [semantic-index] max-results, else 10)
  --format <text|table|json> Output format (default: text; for --sessions, text and table print one row per hit)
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

# Search sessions filtered to Claude Code on a specific server
ah search --sessions --agent claude-code --server work "refactor auth middleware"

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
