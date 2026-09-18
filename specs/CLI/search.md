# AH CLI: Codebase and Semantic Search

[← Back to CLI Overview](README.md)

---

### 14) Search (`ah search`)

Unified access to the [Semantic Index](../Semantic-Index.md). Searches across specs, documentation, memory files, and dependency docs using hybrid BM25 + vector search.

#### ah search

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

# Combine scopes
ah search --specs --memory "sandbox filesystem isolation"

# JSON output for scripting
ah search --limit 5 --format json "workspace detection"
```

#### ah search reindex

```text
ah search reindex [OPTIONS]

DESCRIPTION
  Rebuild the semantic index from scratch.

OPTIONS
  --stats                    Show index statistics after reindex
```

#### ah search refs

```text
ah search refs <FILE>

DESCRIPTION
  Show the cross-reference graph for a document.
```

#### ah search orphans

```text
ah search orphans

DESCRIPTION
  Find indexed documents with no incoming cross-references.
```



---
[← Back to CLI Overview](README.md)
