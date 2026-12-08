---
name: session-search
description: Find earlier agent sessions and chats on the Agent Harbor hub with `ah search --sessions`, read the passage that matched with `ah session show --around`, and continue a found session with the printed resume command. Use when asked to find "the session where …", to recall how an earlier agent solved something, or to pick up work another session started.
---

## Session search

Every recorded and imported session is indexed on the hub and searchable from
any device. One query language serves the WebUI box and the CLI. Run
`ah search --help-query` for the full key list: it is generated from the same
catalogue the parser reads, so it is always current. This page is how to use it
well.

### The loop

```sh
# 1. Find. JSONL: one hit per line, then a summary line. Exit 3 = no hits.
ah search --sessions --format jsonl 'lease conflict retry @claude-code'

# 2. Read the passage that matched (plain words only), with its turns around it.
ah session show <session_id> --around 'lease conflict' --context 2

# 3. Continue it: every hit carries `resume_command`; the excerpt prints it last.
ah session resume <session_id> --agent claude-code
```

Add `--server <hub>` to every command when the hub is not this machine's
daemon. The printed resume command already includes it.

### Queries

- Words: every word must match. Prefer two or three distinctive words (an
  error message fragment, an identifier, a PR number) over a sentence.
- `agent:codex` or `@codex` restricts to one agent. `--agent codex` means the
  same thing.
- `?key:` is `key:`. Keys and enumerated values ignore case.
- `-word` excludes: it drops every session holding the word anywhere
  (`-"a phrase"`, `-prefix*` too). It needs a word, scope or filter beside
  it; `-draft` alone is the error `exclusion_only`. `-key:value` is a
  different thing: it excludes a filter's values (`-host:home-pc`).
- There are no regular expressions. `.*`, `\d`, `[a-z]`, `a|b`, `^x`, `x$` and
  `re:` are errors. `OR`, `AND`, `NOT` and parentheses are plain words.
- A URL (`https://github.com/o/r/pull/12`) is literal text: no quotes
  needed, and it is a good query on its own. Any other word with a colon
  (`foo:bar`) reads as a key.

### What the hub serves today

The language has more operators than the hub runs yet: scopes (`title:`),
`host:`, `repo:`, `since:7d`, `-key:`, `-word`, `"phrases"`, `prefix*` and the
rest.
Until the hub reads them, the CLI **refuses** them with the code `not_served`
and exit 2, and asks nothing. It never drops them, and it never filters the
hits itself. Do not work around a refusal by guessing: drop the operator and
search with words (and `agent:`), then narrow down by reading the hits'
`agent_type`, `node_hostname`, `working_directory` and `updated_at` yourself.
`--help-query` says what is served.

### Output for agents

- `--format json`: one document with `schema_version` (1), `query`, `request`
  (what was sent: `q`, `agent`, `limit`, `server`), `total_hits`,
  `truncated`, `unserved`, `suggestions`, and `hits`. Each hit has
  `session_kind`, `session_id`, `title`, `agent_type` (`source_agent` for a
  native session found in place), `matched_snippet`, `matched_in`,
  `updated_at`, `working_directory`, `origin_node` and `resume_command`.
- `--format jsonl`: `{"record":"hit",…}` per hit, then `{"record":"summary",…}`.
- `--ids-only` (one id per line) and `--count` (a number) for shell
  pipelines; with `--format json` each prints one object instead.
- Hits come in the hub's order (the shared ranking of the index). `score`
  is not comparable across hubs, backends or queries: never compare it.
- `truncated: true` means more sessions were candidates than one search
  checks: add a distinctive word.
- `suggestions` are did-you-mean words: retry with one if you get no hits.

### Exit status and errors

| Exit | Meaning                                                            | Do                                    |
| ---- | ------------------------------------------------------------------ | ------------------------------------- |
| 0    | Hits                                                               | Read them                             |
| 3    | No hits (or nothing matched in `--around`)                         | Fewer or other words; `suggestions`   |
| 2    | Query refused (language error, `not_served`) or misuse             | Read `errors`, fix the operator named |
| 1    | The request failed (hub unreachable, auth); JSON: `request_failed` | Check `--server` and credentials      |

A refused query under `--format json` prints
`{"schema_version":1,"query":…,"errors":[{"code","operator","position","start","end","message"}]}`.
`position` counts characters from 0 and points at `operator`. For people,
the same appears on stderr with a caret under the operator.
