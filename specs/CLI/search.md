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
  --sessions                 Search across agent sessions (federated across local, servers, executors; works offline)
  --agent <AGENT>            Filter sessions by agent type (e.g. claude-code, codex, opencode)
  --server <NAME|all|none>   Target specific upstream server, all, or none for local-only (default: all)
  --executor <NAME|all>      Target specific executor or all (default: all)
  --include-native <BOOL>    Include external agent-native sessions (default: true)
  --mode <hybrid|keyword|grep>  Search mode (default: hybrid)
  --limit <N>                Maximum results (default: 10)
  --format <text|json>       Output format (default: text)
```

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

# Federated search across all agent sessions (AH and native)
ah search --sessions "database migration retry"

# Search sessions locally only (discovers local Agent Harbor and local Claude/Codex sessions offline)
ah search --sessions --server none "database migration retry"

# Search sessions filtered to Claude Code on a specific server
ah search --sessions --agent claude-code --server work "refactor auth middleware"

# Search sessions output as JSON
ah search --sessions --format json "sqlite foreign keys"

# Combine scopes
ah search --specs --memory "sandbox filesystem isolation"

# JSON output for scripting
ah search --limit 5 --format json "workspace detection"
```

For full details on federated session search across remote servers and enrolled executors, see [Federated Session Search](../Federated-Session-Search.md).

### ah search reindex

```text
ah search reindex [OPTIONS]

DESCRIPTION
  Rebuild the semantic index from scratch.

OPTIONS
  --stats                    Show index statistics after reindex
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
